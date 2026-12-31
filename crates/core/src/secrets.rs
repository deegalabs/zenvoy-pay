//! Secrets enter the process as files readable only by the service user, and in no other way:
//! never from an environment variable, never from a command-line argument.
//!
//! Secret files are text. The code that uses one decodes it and checks its exact length.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::{Mode, OFlags};
use zeroize::Zeroizing;

use crate::datadir::{open_private, PrivateError};

/// Larger than any key this service holds.
const MAX_SECRET_BYTES: u64 = 4096;

/// Bytes that must not be printed. `Debug` and `Display` show a fixed text, and the memory is
/// cleared on drop.
pub struct Secret(Zeroizing<Vec<u8>>);

impl Secret {
    /// The value. Name the reason at the call site; never log or format the result.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Why a secret file was refused. It names neither the content nor the path: a key pasted where
/// the path belongs would be printed. The caller says which file it was loading.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("cannot read the secret file: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Directory(#[from] PrivateError),
    #[error("the secret file is not a regular file")]
    NotAFile,
    #[error("the secret file belongs to user {0}, not to the user of this process")]
    Owner(u32),
    #[error("the secret file has mode {0:04o}; it must be 0600 or stricter")]
    Mode(u32),
    #[error("the secret file is empty")]
    Empty,
    #[error("the secret file is larger than {MAX_SECRET_BYTES} bytes")]
    TooLarge,
    #[error("a file is already there; it is not overwritten")]
    Exists,
    #[error("cannot write the secret file: {0}")]
    Write(io::Error),
    #[error(transparent)]
    Folder(#[from] crate::folders::FolderError),
}

/// Reads a secret file. One trailing line feed is dropped; everything else is kept as it is.
pub fn load(path: &Path) -> Result<Secret, SecretError> {
    load_owned_by(path, rustix::process::geteuid().as_raw())
}

fn load_owned_by(path: &Path, uid: u32) -> Result<Secret, SecretError> {
    read(open(path)?, uid)
}

fn open(path: &Path) -> io::Result<File> {
    // Without NONBLOCK, opening a named pipe waits for a writer.
    OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits() as i32)
        .open(path)
}

/// Reads a small file that may belong to any user and have any mode, such as a viewing key that is
/// published. Not for a secret of the service: nothing here asks who else can read or change it.
/// Everything else is as in [`load`], the result included.
pub fn load_shared(path: &Path) -> Result<Secret, SecretError> {
    let file = open(path)?;
    if !file.metadata()?.is_file() {
        return Err(SecretError::NotAFile);
    }
    content(file)
}

/// A directory of secret files that only the user of this process can read or change. A name in it is
/// the file that lies there: a link is not followed.
pub struct Folder {
    held: File,
    uid: u32,
}

impl Folder {
    pub fn open(path: &Path) -> Result<Self, SecretError> {
        let uid = rustix::process::geteuid().as_raw();
        let (_, held) = open_private(path, uid)?;
        Ok(Self { held, uid })
    }

    /// The name of everything in this directory, in no order.
    pub fn names(&self) -> Result<Vec<OsString>, SecretError> {
        let mut names = Vec::new();
        // Read through the open directory, so it is the one that was checked.
        for entry in rustix::fs::Dir::read_from(&self.held).map_err(io::Error::from)? {
            let entry = entry.map_err(io::Error::from)?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
        }
        Ok(names)
    }

    /// [`load`] for the file `name` of this directory. `name` is one file name, not a path.
    pub fn load(&self, name: &str) -> Result<Secret, SecretError> {
        if name.contains('/') {
            return Err(SecretError::NotAFile);
        }
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        // Looked up in the open directory, so it is the one that was checked.
        let file = rustix::fs::openat(&self.held, name, flags, Mode::empty());
        read(File::from(file.map_err(io::Error::from)?), self.uid)
    }
}

fn read(file: File, uid: u32) -> Result<Secret, SecretError> {
    // Checked on the open file, so what was checked is what is read.
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(SecretError::NotAFile);
    }
    if meta.uid() != uid {
        return Err(SecretError::Owner(meta.uid()));
    }
    let mode = meta.mode() & 0o7777;
    if mode & !0o600 != 0 {
        return Err(SecretError::Mode(mode));
    }
    content(file)
}

fn content(file: File) -> Result<Secret, SecretError> {
    // Sized up front, so the buffer never moves and leaves a copy behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_SECRET_BYTES as usize + 1));
    file.take(MAX_SECRET_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SECRET_BYTES {
        return Err(SecretError::TooLarge);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Err(SecretError::Empty);
    }
    Ok(Secret(bytes))
}

/// Writes a new secret file that `load` reads back: mode 0600 from the moment it exists, never
/// over a file or through a link at its name. The folders above it must pass
/// [`folders::checked`](crate::folders::checked): a failed write removes the entry at the path,
/// which is the file this call made only while no one else can rename those folders or repoint a
/// link among them. The file is made and removed through the path that was checked.
pub fn create(path: &Path, value: &[u8]) -> Result<(), SecretError> {
    if value.is_empty() {
        return Err(SecretError::Empty);
    }
    if value.len() as u64 > MAX_SECRET_BYTES {
        return Err(SecretError::TooLarge);
    }
    let path = &crate::folders::checked(path).map_err(|e| match e {
        crate::folders::FolderError::Io(e) => SecretError::Write(e),
        refused => refused.into(),
    })?;
    // `create_new` refuses any entry at the path, a link to nothing included; `NOFOLLOW` repeats
    // that for the name. No umask can widen the mode given here.
    let opened = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(SecretError::Exists),
        Err(e) => return Err(SecretError::Write(e)),
    };
    let written = file.write_all(value).and_then(|()| file.sync_all());
    let in_directory = written.and_then(|()| sync_directory_of(path));
    in_directory.map_err(|e| {
        // The file this call made; its content is not to be left half written.
        let _ = std::fs::remove_file(path);
        SecretError::Write(e)
    })
}

/// Puts a secret file at `path` in the place of the one that is there, if any. Whoever opens the path
/// finds the old file or the new one, whole. The new one is written by [`create`] beside it, at the
/// same name with `.new` after it; what a stopped run left there is removed first.
pub fn replace(path: &Path, value: &[u8]) -> Result<(), SecretError> {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    let beside = Path::new(&beside);
    match create(beside, value) {
        Err(SecretError::Exists) => {
            std::fs::remove_file(beside).map_err(SecretError::Write)?;
            create(beside, value)?;
        }
        done => done?,
    }
    std::fs::rename(beside, path).map_err(|e| {
        let _ = std::fs::remove_file(beside);
        SecretError::Write(e)
    })?;
    sync_directory_of(path).map_err(SecretError::Write)
}

/// So the new name survives a crash as well as the bytes.
fn sync_directory_of(path: &Path) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    std::fs::File::open(parent.unwrap_or(Path::new(".")))?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn file(content: &[u8], mode: u32) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        (dir, path)
    }

    #[test]
    fn a_folder_names_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Folder::open(dir.path())
            .unwrap()
            .names()
            .unwrap()
            .is_empty());
        fs::write(dir.path().join(".hidden"), b"a").unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        std::os::unix::fs::symlink("absent", dir.path().join("link")).unwrap();
        let mut names = Folder::open(dir.path()).unwrap().names().unwrap();
        names.sort();
        assert_eq!(names, [".hidden", "folder", "link"]);
    }

    #[test]
    fn create_refuses_a_link_in_a_folder_others_may_change() {
        let top = tempfile::tempdir().unwrap();
        let (private, shared) = (top.path().join("private"), top.path().join("shared"));
        fs::create_dir(&private).unwrap();
        fs::create_dir(&shared).unwrap();
        std::os::unix::fs::symlink(&private, shared.join("link")).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let path = shared.join("link").join("key");
        let refused = create(&path, b"value");
        assert!(
            matches!(refused, Err(SecretError::Folder(_))),
            "{refused:?}"
        );
        assert!(!private.join("key").exists());
    }

    #[test]
    fn a_private_file_is_read_without_its_last_line_feed() {
        for mode in [0o600, 0o400] {
            let (_dir, path) = file(b"value\n\n", mode);
            assert_eq!(load(&path).unwrap().expose(), b"value\n");
        }
    }

    #[test]
    fn a_mode_wider_than_0600_is_refused() {
        for mode in [
            0o640, 0o604, 0o620, 0o602, 0o610, 0o601, 0o700, 0o644, 0o4600, 0o1600,
        ] {
            let (_dir, path) = file(b"value", mode);
            match load(&path) {
                Err(SecretError::Mode(got)) => assert_eq!(got, mode),
                other => panic!("{mode:o}: {other:?}"),
            }
        }
    }

    /// Only the owner and the mode are not looked at.
    #[test]
    fn a_shared_file_is_read_at_any_mode_and_refused_for_all_else() {
        for mode in [0o400, 0o600, 0o644, 0o666, 0o755] {
            let (_dir, path) = file(b"abc\n", mode);
            assert_eq!(load_shared(&path).unwrap().expose(), b"abc", "{mode:o}");
        }
        let most = vec![b'a'; MAX_SECRET_BYTES as usize];
        let (_dir, path) = file(&most, 0o644);
        assert_eq!(load_shared(&path).unwrap().expose(), most);
        let more = [&most[..], b"a"].concat();
        for (content, refused) in [
            (&b""[..], "the secret file is empty"),
            (b"\n", "the secret file is empty"),
            (&more, "the secret file is larger than 4096 bytes"),
        ] {
            let (_dir, path) = file(content, 0o644);
            assert_eq!(load_shared(&path).unwrap_err().to_string(), refused);
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = load_shared(dir.path());
        assert!(matches!(folder, Err(SecretError::NotAFile)));
        let missing = load_shared(&dir.path().join("missing"));
        assert!(matches!(missing, Err(SecretError::Io(_))));
        // Opening it must not wait for a writer.
        let pipe = dir.path().join("pipe");
        rustix::fs::mkfifoat(rustix::fs::CWD, &pipe, Mode::from_raw_mode(0o644)).unwrap();
        assert!(matches!(load_shared(&pipe), Err(SecretError::NotAFile)));
    }

    #[test]
    fn a_missing_empty_large_or_special_file_is_refused() {
        let (dir, path) = file(b"\n", 0o600);
        assert!(matches!(load(&path), Err(SecretError::Empty)));
        assert!(matches!(load(dir.path()), Err(SecretError::NotAFile)));
        let missing = dir.path().join("missing");
        assert!(matches!(load(&missing), Err(SecretError::Io(_))));
        let (_dir, path) = file(&[b'x'; 4097], 0o600);
        assert!(matches!(load(&path), Err(SecretError::TooLarge)));
        let (_dir, path) = file(&[b'x'; 4096], 0o600);
        assert!(load(&path).is_ok());
    }

    #[test]
    fn a_named_pipe_is_refused_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(load(&path)));
        let result = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert!(matches!(result, Ok(Err(SecretError::NotAFile))));
    }

    #[test]
    fn a_file_of_another_user_is_refused() {
        let (_dir, path) = file(b"value", 0o600);
        let owner = fs::metadata(&path).unwrap().uid();
        assert!(load_owned_by(&path, owner).is_ok());
        let other = load_owned_by(&path, owner + 1);
        assert!(matches!(other, Err(SecretError::Owner(uid)) if uid == owner));
    }

    /// `load` itself compares with the user of this process, not with the file's own owner.
    #[test]
    fn load_refuses_a_file_this_process_does_not_own() {
        let (_dir, own) = file(b"value", 0o600);
        // Root can give a file away; anyone else finds one that belongs to root.
        let (path, owner) = if rustix::process::geteuid().is_root() {
            std::os::unix::fs::chown(&own, Some(1), None).unwrap();
            (own, 1)
        } else {
            let path = PathBuf::from("/etc/passwd");
            let owner = fs::metadata(&path).unwrap().uid();
            (path, owner)
        };
        assert_ne!(owner, rustix::process::geteuid().as_raw());
        assert!(matches!(load(&path), Err(SecretError::Owner(uid)) if uid == owner));
    }

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn a_created_file_is_0600_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        create(&path, b"value\n").unwrap();
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(load(&path).unwrap().expose(), b"value");
    }

    #[test]
    fn create_overwrites_no_file_and_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let (_dir, there) = file(b"old", 0o600);
        assert!(matches!(create(&there, b"new"), Err(SecretError::Exists)));
        assert_eq!(fs::read(&there).unwrap(), b"old");
        // A link to a file that is not there yet would make the file at its target.
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(create(&link, b"new"), Err(SecretError::Exists)));
        assert!(!target.exists());
    }

    #[test]
    fn create_refuses_a_folder_others_may_change() {
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        let below = open.join("below");
        fs::create_dir(&below).unwrap();
        for path in [open.join("key"), below.join("key")] {
            assert!(create(&path, b"value").is_err(), "{path:?}");
            assert!(!path.exists(), "{path:?}");
        }
        // Sticky, as a shared temporary folder is: others cannot rename what is ours in it.
        fs::set_permissions(&open, fs::Permissions::from_mode(0o1777)).unwrap();
        create(&below.join("key"), b"value").unwrap();
    }

    #[test]
    fn a_directory_of_secrets_below_a_folder_others_may_change_is_refused() {
        let top = tempfile::tempdir().unwrap();
        let shared = top.path().join("shared");
        let keys = shared.join("keys");
        fs::create_dir_all(&keys).unwrap();
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Folder::open(&keys).is_ok());
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let refused = Folder::open(&keys).err();
        assert!(
            matches!(
                refused,
                Some(SecretError::Directory(PrivateError::Folder(_)))
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn replace_leaves_one_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let beside = dir.path().join("key.new");
        let only_the_key = || fs::read_dir(dir.path()).unwrap().count() == 1;
        replace(&path, b"first").unwrap();
        // What a stopped run leaves.
        fs::write(&beside, b"half").unwrap();
        replace(&path, b"second").unwrap();
        assert_eq!(load(&path).unwrap().expose(), b"second");
        assert_eq!(mode_of(&path), 0o600);
        assert!(only_the_key());
        // A link at the path is replaced, and what it names is left as it is.
        let (_dir, other) = file(b"other", 0o600);
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        replace(&path, b"third").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"other");
        assert_eq!(load(&path).unwrap().expose(), b"third");
        // A failure at either step keeps what was there.
        assert!(replace(&path, b"").is_err());
        assert_eq!(load(&path).unwrap().expose(), b"third");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(
            replace(&path, b"fourth"),
            Err(SecretError::Write(_))
        ));
        assert!(only_the_key());
    }

    #[test]
    fn create_writes_no_empty_or_large_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        assert!(matches!(create(&path, b""), Err(SecretError::Empty)));
        let large = [b'x'; MAX_SECRET_BYTES as usize + 1];
        assert!(matches!(create(&path, &large), Err(SecretError::TooLarge)));
        assert!(!path.exists());
        let missing = dir.path().join("missing").join("key");
        assert!(matches!(
            create(&missing, b"value"),
            Err(SecretError::Write(_))
        ));
    }

    #[test]
    fn formatting_a_secret_prints_a_fixed_text() {
        let (_dir, path) = file(b"value", 0o600);
        let secret = load(&path).unwrap();
        for text in [
            format!("{secret}"),
            format!("{secret:?}"),
            format!("{secret:#?}"),
        ] {
            assert_eq!(text, "[redacted]");
        }
    }
}
