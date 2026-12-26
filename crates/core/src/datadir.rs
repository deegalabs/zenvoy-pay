//! The directory that holds the database files of this service.
//!
//! A SQLite library reads a database file and the `-wal` file beside it as they are, so a file that
//! another user can write is input from that user. Every database of this workspace is therefore opened
//! through a [`DataDir`]: a directory of the user of this process, mode 0700, that holds regular files of
//! that user only. Holding one is also the lock: a second process, or a command run beside the service,
//! does not get the same directory.
//!
//! The path is made absolute and the links in its parents are followed once, when the directory is
//! opened; the directory itself may not be a link. The folders passed through must pass
//! [`folders::checked`](crate::folders::checked): no one but root and the service user may rename
//! what is in them.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, OFlags};

/// Why a data directory was refused. It does not name the path: the caller says which one it opened.
#[derive(Debug, thiserror::Error)]
pub enum DataDirError {
    #[error("cannot read the data directory: {0}")]
    Io(#[from] io::Error),
    #[error("the data directory is not a directory")]
    NotADirectory,
    #[error("the data directory belongs to user {0}, not to the user of this process")]
    Owner(u32),
    #[error("the data directory has mode {0:04o}; it must be 0700")]
    Mode(u32),
    #[error("the data directory is in use by another process or command")]
    InUse,
    #[error("`{0}` in the data directory is not a regular file")]
    NotAFile(String),
    #[error("`{0}` in the data directory belongs to user {1}, not to the user of this process")]
    FileOwner(String, u32),
    #[error("`{0}` in the data directory has mode {1:04o}; only its owner may write it")]
    FileMode(String, u32),
    #[error("`{0}` in the data directory has a second name: a hard link")]
    Linked(String),
    #[error("the path of the data directory no longer leads to the directory this process holds")]
    Moved,
    #[error("`{0}` is not the name of a file in the data directory")]
    Name(String),
    #[error("`{0}` in the data directory is not a database file")]
    NotADatabase(String),
    #[error(transparent)]
    Folder(#[from] crate::folders::FolderError),
}

/// The first bytes of every SQLite database file, how long its header is, and where the header keeps
/// the three values that an unused database has at zero.
const DATABASE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const DATABASE_HEADER: usize = 100;
const DATABASE_SCHEMA_COOKIE: std::ops::Range<usize> = 40..44;
const DATABASE_USER_VERSION: std::ops::Range<usize> = 60..64;
const DATABASE_APPLICATION_ID: std::ops::Range<usize> = 68..72;

/// What a database file says about itself in its header, read as plain bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseHead {
    application_id: i32,
    blank: bool,
}

impl DatabaseHead {
    fn of(head: &[u8]) -> Option<Self> {
        if head.len() < DATABASE_HEADER || !head.starts_with(DATABASE_MAGIC) {
            return None;
        }
        let id: [u8; 4] = head[DATABASE_APPLICATION_ID].try_into().ok()?;
        let blank = [
            DATABASE_APPLICATION_ID,
            DATABASE_USER_VERSION,
            DATABASE_SCHEMA_COOKIE,
        ]
        .into_iter()
        .all(|field| head[field] == [0; 4]);
        Some(Self {
            application_id: i32::from_be_bytes(id),
            blank,
        })
    }

    /// The `PRAGMA application_id` of the file: whose database it is.
    pub fn application_id(&self) -> i32 {
        self.application_id
    }

    /// Whether the file is as the library makes it before anything is written: no id, no version
    /// and no schema. A first start that was cut short leaves it.
    pub fn is_blank(&self) -> bool {
        self.blank
    }
}

/// A checked directory, held by this process alone until the value is dropped.
#[derive(Debug)]
pub struct DataDir {
    path: PathBuf,
    uid: u32,
    /// The open directory. The lock is on it, so it ends with the process.
    held: File,
}

impl DataDir {
    /// Checks the directory and what is in it, and takes it for this process. It is not created here.
    pub fn open(path: &Path) -> Result<Self, DataDirError> {
        Self::open_owned_by(path, rustix::process::geteuid().as_raw())
    }

    fn open_owned_by(path: &Path, uid: u32) -> Result<Self, DataDirError> {
        let (path, held) = open_private(path, uid)?;
        match rustix::fs::flock(&held, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(DataDirError::InUse),
            Err(e) => return Err(io::Error::from(e).into()),
        }
        let dir = Self { path, uid, held };
        dir.check_files()?;
        Ok(dir)
    }

    /// Checks again what is in the directory. Call it after files were put there by anything other
    /// than a database library, a restored backup for one, and before they are opened.
    pub fn check_files(&self) -> Result<(), DataDirError> {
        // The files are opened by path, and the lock is on the open directory: they must be the same.
        let (held, named) = (self.held.metadata()?, std::fs::symlink_metadata(&self.path));
        let same =
            |named: std::fs::Metadata| (named.dev(), named.ino()) == (held.dev(), held.ino());
        if !named.is_ok_and(same) {
            return Err(DataDirError::Moved);
        }
        for entry in std::fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // Of the entry itself: a link is refused, wherever it points.
            let meta = match std::fs::symlink_metadata(entry.path()) {
                Ok(meta) => meta,
                // A database library removes its own journal while this reads the list.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if !meta.is_file() {
                return Err(DataDirError::NotAFile(name));
            }
            // A file with a second name can be written through a directory nobody checked or holds.
            // A file with no name is one that its owner is removing.
            if has_second_name(meta.nlink()) {
                return Err(DataDirError::Linked(name));
            }
            if meta.uid() != self.uid {
                return Err(DataDirError::FileOwner(name, meta.uid()));
            }
            let mode = meta.mode() & 0o7777;
            if mode & 0o7022 != 0 {
                return Err(DataDirError::FileMode(name, mode));
            }
        }
        Ok(())
    }

    /// The path of a file of this directory. `name` is one file name, not a path.
    pub fn file(&self, name: &str) -> Result<PathBuf, DataDirError> {
        let plain = !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if !plain {
            return Err(DataDirError::Name(name.to_owned()));
        }
        Ok(self.path.join(name))
    }

    /// The header of the database file `name`, before a database library reads any of the file.
    /// `None` when there is no file or it is empty. The file is opened and closed as plain bytes, and
    /// closing a file drops the locks a library of this process holds on it: call this only while
    /// this process has no connection to that database.
    pub fn database_head(&self, name: &str) -> Result<Option<DatabaseHead>, DataDirError> {
        let mut head = Vec::with_capacity(DATABASE_HEADER);
        match File::open(self.file(name)?) {
            Ok(file) => {
                file.take(DATABASE_HEADER as u64).read_to_end(&mut head)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if head.is_empty() {
            return Ok(None);
        }
        match DatabaseHead::of(&head) {
            Some(head) => Ok(Some(head)),
            None => Err(DataDirError::NotADatabase(name.to_owned())),
        }
    }

    /// Whether a log of the database `name` lies there without its database. A library would take
    /// the log of a database that has no pages for a stale one and remove it, and it may be the only
    /// copy of what was written. No file is opened for this, so it may be asked at every open.
    pub fn log_without_database(&self, name: &str) -> Result<bool, DataDirError> {
        let pages = match self.file(name)?.symlink_metadata() {
            Ok(file) => file.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        // A database is never shorter than its header.
        if pages >= DATABASE_HEADER as u64 {
            return Ok(false);
        }
        for log in ["-wal", "-shm"] {
            if self
                .file(&format!("{name}{log}"))?
                .symlink_metadata()
                .is_ok()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Makes a file that was created, renamed or removed in the directory last through a power cut.
    pub fn sync(&self) -> io::Result<()> {
        self.held.sync_all()
    }
}

/// Why a directory is not one of this user alone.
#[derive(Debug, thiserror::Error)]
pub enum PrivateError {
    #[error("cannot read the directory: {0}")]
    Io(#[from] io::Error),
    #[error("it is not a directory")]
    NotADirectory,
    #[error("the directory belongs to user {0}, not to the user of this process")]
    Owner(u32),
    #[error("the directory has mode {0:04o}; it must be 0700")]
    Mode(u32),
    #[error(transparent)]
    Folder(crate::folders::FolderError),
}

impl From<crate::folders::FolderError> for PrivateError {
    fn from(error: crate::folders::FolderError) -> Self {
        match error {
            crate::folders::FolderError::Io(error) => Self::Io(error),
            refused => Self::Folder(refused),
        }
    }
}

impl From<PrivateError> for DataDirError {
    fn from(error: PrivateError) -> Self {
        match error {
            PrivateError::Io(error) => Self::Io(error),
            PrivateError::NotADirectory => Self::NotADirectory,
            PrivateError::Owner(uid) => Self::Owner(uid),
            PrivateError::Mode(mode) => Self::Mode(mode),
            PrivateError::Folder(refused) => Self::Folder(refused),
        }
    }
}

/// Opens a directory that nobody but the user `uid` can read or change: of that user, mode 0700 and
/// not a link, under folders that pass [`folders::checked`](crate::folders::checked). Gives the path
/// that was checked too.
pub(crate) fn open_private(path: &Path, uid: u32) -> Result<(PathBuf, File), PrivateError> {
    let path = crate::folders::checked(path)?;
    // NOFOLLOW: a link in place of the directory is refused, whoever made it.
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let held = match OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(&path)
    {
        Ok(held) => held,
        Err(e) if is_not_a_directory(&e) => return Err(PrivateError::NotADirectory),
        Err(e) => return Err(e.into()),
    };
    // Checked on the open directory, so what was checked is what is held.
    let meta = held.metadata()?;
    if !meta.is_dir() {
        return Err(PrivateError::NotADirectory);
    }
    if meta.uid() != uid {
        return Err(PrivateError::Owner(meta.uid()));
    }
    let mode = meta.mode() & 0o7777;
    if mode != 0o700 {
        return Err(PrivateError::Mode(mode));
    }
    Ok((path, held))
}

fn is_not_a_directory(error: &io::Error) -> bool {
    let errno = error
        .raw_os_error()
        .map(rustix::io::Errno::from_raw_os_error);
    // LOOP: the last part of the path is a link.
    matches!(
        errno,
        Some(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP)
    )
}

/// Whether a file with this many names has one more than its own.
fn has_second_name(names: u64) -> bool {
    names > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_a_second_name_from_two_names_on() {
        assert!(!has_second_name(0));
        assert!(!has_second_name(1));
        assert!(has_second_name(2));
    }
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    /// The first bytes of a file say whose database it is, or that it is none.
    #[test]
    fn a_header_is_read_as_a_database_of_someone_or_as_an_unused_one() {
        let mut unused = vec![0u8; DATABASE_HEADER];
        unused[..DATABASE_MAGIC.len()].copy_from_slice(DATABASE_MAGIC);
        let head = DatabaseHead::of(&unused).unwrap();
        assert!(head.is_blank());
        assert_eq!(head.application_id(), 0);

        let mut marked = unused.clone();
        marked[DATABASE_APPLICATION_ID].copy_from_slice(&0x0102_0304i32.to_be_bytes());
        marked[DATABASE_USER_VERSION].copy_from_slice(&1u32.to_be_bytes());
        marked[DATABASE_SCHEMA_COOKIE].copy_from_slice(&2u32.to_be_bytes());
        let head = DatabaseHead::of(&marked).unwrap();
        assert!(!head.is_blank());
        assert_eq!(head.application_id(), 0x0102_0304);

        assert_eq!(DatabaseHead::of(&marked[..DATABASE_HEADER - 1]), None);
        let mut other_start = marked.clone();
        other_start[0] = b'x';
        assert_eq!(DatabaseHead::of(&other_start), None);
        for field in [
            DATABASE_APPLICATION_ID,
            DATABASE_USER_VERSION,
            DATABASE_SCHEMA_COOKIE,
        ] {
            let mut written = unused.clone();
            written[field.clone()].copy_from_slice(&1u32.to_be_bytes());
            assert!(!DatabaseHead::of(&written).unwrap().is_blank(), "{field:?}");
        }
    }

    #[test]
    fn the_head_of_a_database_file_is_read_without_a_library() {
        let tmp = dir(0o700);
        let held = DataDir::open(tmp.path()).unwrap();
        assert_eq!(held.database_head("a.sqlite").unwrap(), None);
        put(&tmp.path().join("a.sqlite"));
        fs::write(tmp.path().join("a.sqlite"), b"").unwrap();
        assert_eq!(held.database_head("a.sqlite").unwrap(), None);
        fs::write(tmp.path().join("a.sqlite"), b"not a database").unwrap();
        assert!(matches!(
            held.database_head("a.sqlite"),
            Err(DataDirError::NotADatabase(name)) if name == "a.sqlite"
        ));
        let mut unused = vec![0u8; DATABASE_HEADER + 1];
        unused[..DATABASE_MAGIC.len()].copy_from_slice(DATABASE_MAGIC);
        fs::write(tmp.path().join("a.sqlite"), &unused).unwrap();
        assert!(held.database_head("a.sqlite").unwrap().unwrap().is_blank());
    }

    #[test]
    fn a_log_beside_a_database_without_pages_is_seen() {
        let tmp = dir(0o700);
        let held = DataDir::open(tmp.path()).unwrap();
        assert!(!held.log_without_database("a.sqlite").unwrap());
        for log in ["a.sqlite-wal", "a.sqlite-shm"] {
            put(&tmp.path().join(log));
            assert!(held.log_without_database("a.sqlite").unwrap(), "{log}");
            fs::write(tmp.path().join("a.sqlite"), [0u8; DATABASE_HEADER - 1]).unwrap();
            assert!(held.log_without_database("a.sqlite").unwrap(), "{log}");
            fs::write(tmp.path().join("a.sqlite"), [0u8; DATABASE_HEADER]).unwrap();
            assert!(!held.log_without_database("a.sqlite").unwrap(), "{log}");
            fs::remove_file(tmp.path().join("a.sqlite")).unwrap();
            fs::remove_file(tmp.path().join(log)).unwrap();
        }
    }

    fn dir(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    fn own() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    /// A file as a database library makes it under the usual umask, whatever the umask of the test.
    fn put(path: &Path) {
        fs::write(path, b"").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn a_directory_under_a_folder_others_may_change_is_refused() {
        let top = tempfile::tempdir().unwrap();
        let open = top.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o770)).unwrap();
        let data = open.join("data");
        fs::create_dir(&data).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(DataDir::open(&data).is_err());
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        DataDir::open(&data).unwrap();
    }

    #[test]
    fn a_private_directory_with_own_files_is_opened() {
        let tmp = dir(0o700);
        for name in [
            "invoices.sqlite",
            "invoices.sqlite-wal",
            "invoices.sqlite-shm",
        ] {
            put(&tmp.path().join(name));
        }
        let opened = DataDir::open(tmp.path()).unwrap();
        let path = opened.file("invoices.sqlite").unwrap();
        let real = tmp.path().canonicalize().unwrap();
        assert_eq!(path, real.join("invoices.sqlite"));
    }

    #[test]
    fn a_mode_other_than_0700_is_refused() {
        for mode in [
            0o750, 0o705, 0o770, 0o707, 0o755, 0o777, 0o1700, 0o2700, 0o500,
        ] {
            let tmp = dir(mode);
            match DataDir::open(tmp.path()) {
                Err(DataDirError::Mode(got)) => assert_eq!(got, mode),
                other => panic!("{mode:o}: {other:?}"),
            }
            // So that the directory can be removed.
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[test]
    fn a_directory_of_another_user_is_refused() {
        let tmp = dir(0o700);
        assert!(DataDir::open_owned_by(tmp.path(), own()).is_ok());
        let other = DataDir::open_owned_by(tmp.path(), own() + 1);
        assert!(matches!(other, Err(DataDirError::Owner(uid)) if uid == own()));
    }

    /// `open` itself compares with the user of this process, not with the directory's own owner.
    #[test]
    fn open_refuses_a_directory_this_process_does_not_own() {
        let tmp = dir(0o700);
        let (path, owner) = if rustix::process::geteuid().is_root() {
            std::os::unix::fs::chown(tmp.path(), Some(1), None).unwrap();
            (tmp.path().to_owned(), 1)
        } else {
            // A directory of root that every user may open, so that the owner is what refuses.
            let path = PathBuf::from("/");
            let owner = fs::metadata(&path).unwrap().uid();
            (path, owner)
        };
        assert_ne!(owner, own());
        match DataDir::open(&path) {
            Err(DataDirError::Owner(uid)) => assert_eq!(uid, owner),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_file_or_a_link_in_place_of_the_directory_is_refused() {
        let tmp = dir(0o700);
        let file = tmp.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(matches!(
            DataDir::open(&file),
            Err(DataDirError::NotADirectory)
        ));
        let real = dir(0o700);
        let link = tmp.path().join("link");
        symlink(real.path(), &link).unwrap();
        assert!(matches!(
            DataDir::open(&link),
            Err(DataDirError::NotADirectory)
        ));
        let missing = tmp.path().join("missing");
        assert!(matches!(DataDir::open(&missing), Err(DataDirError::Io(_))));

        // The link is refused however its name is written.
        for written in ["link/", "link/.", "link//", "./link/./"] {
            let path = format!("{}/{written}", tmp.path().display());
            assert!(
                matches!(
                    DataDir::open(Path::new(&path)),
                    Err(DataDirError::NotADirectory)
                ),
                "{written}"
            );
        }
        // The directory itself is opened under the same spellings.
        for written in ["", "/", "/.", "/./"] {
            let path = format!("{}{written}", real.path().display());
            let opened = DataDir::open(Path::new(&path)).unwrap();
            let file = opened.file("invoices.sqlite").unwrap();
            let real = real.path().canonicalize().unwrap();
            assert_eq!(file, real.join("invoices.sqlite"), "{written}");
        }
    }

    /// A link in a parent is followed once, at the open: every later path goes through the real
    /// directory.
    #[test]
    fn a_link_in_a_parent_is_followed_once() {
        let tmp = dir(0o700);
        let real = dir(0o700);
        fs::create_dir(real.path().join("data")).unwrap();
        fs::set_permissions(real.path().join("data"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(real.path(), tmp.path().join("parent")).unwrap();
        let opened = DataDir::open(&tmp.path().join("parent/data")).unwrap();
        let file = opened.file("invoices.sqlite").unwrap();
        let real = real.path().canonicalize().unwrap();
        assert_eq!(file, real.join("data/invoices.sqlite"));
    }

    /// A relative path is fixed when the directory is opened, and a name that a database library
    /// would read as an address of another kind is a directory like any other.
    #[test]
    fn a_relative_path_is_made_absolute_once() {
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        let made = tempfile::Builder::new()
            .prefix("file:")
            .tempdir_in(".")
            .unwrap();
        fs::set_permissions(made.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let name = made.path().file_name().unwrap().to_owned();
        assert!(name.to_str().unwrap().starts_with("file:"));
        let opened = DataDir::open(Path::new(&name)).unwrap();
        let file = opened.file("invoices.sqlite").unwrap();
        assert!(file.is_absolute());
        assert_eq!(file, here.join(&name).join("invoices.sqlite"));
    }

    #[test]
    fn a_database_file_that_is_a_link_a_directory_or_a_pipe_is_refused() {
        for name in [
            "invoices.sqlite",
            "invoices.sqlite-wal",
            "invoices.sqlite-shm",
        ] {
            let elsewhere = dir(0o700);
            let target = elsewhere.path().join("target");
            fs::write(&target, b"").unwrap();

            let tmp = dir(0o700);
            symlink(&target, tmp.path().join(name)).unwrap();
            let refused = DataDir::open(tmp.path());
            assert!(matches!(refused, Err(DataDirError::NotAFile(n)) if n == name));

            let tmp = dir(0o700);
            fs::create_dir(tmp.path().join(name)).unwrap();
            let refused = DataDir::open(tmp.path());
            assert!(matches!(refused, Err(DataDirError::NotAFile(n)) if n == name));

            let tmp = dir(0o700);
            let pipe = tmp.path().join(name);
            let mode = rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR;
            rustix::fs::mknodat(rustix::fs::CWD, &pipe, rustix::fs::FileType::Fifo, mode, 0)
                .unwrap();
            let refused = DataDir::open(tmp.path());
            assert!(matches!(refused, Err(DataDirError::NotAFile(n)) if n == name));
        }
    }

    #[test]
    fn a_database_file_of_another_user_is_refused() {
        for name in [
            "invoices.sqlite",
            "invoices.sqlite-wal",
            "invoices.sqlite-shm",
        ] {
            let tmp = dir(0o700);
            put(&tmp.path().join(name));
            // The directory passes for a user who owns it, and its file does not: asked through the
            // function that takes the user, as for a secret file.
            let held = DataDir {
                path: tmp.path().to_owned(),
                uid: own() + 1,
                held: File::open(tmp.path()).unwrap(),
            };
            let refused = held.check_files();
            assert!(
                matches!(refused, Err(DataDirError::FileOwner(n, uid)) if n == name && uid == own())
            );
        }
    }

    #[test]
    fn a_file_that_others_may_write_is_refused() {
        for mode in [0o660, 0o606, 0o666, 0o4600, 0o2600] {
            let tmp = dir(0o700);
            let path = tmp.path().join("invoices.sqlite-wal");
            fs::write(&path, b"").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            match DataDir::open(tmp.path()) {
                Err(DataDirError::FileMode(_, got)) => assert_eq!(got, mode),
                other => panic!("{mode:o}: {other:?}"),
            }
        }
    }

    #[test]
    fn files_put_there_later_are_checked_when_asked() {
        let tmp = dir(0o700);
        let opened = DataDir::open(tmp.path()).unwrap();
        assert!(opened.check_files().is_ok());
        symlink("/etc/passwd", tmp.path().join("invoices.sqlite")).unwrap();
        assert!(matches!(
            opened.check_files(),
            Err(DataDirError::NotAFile(_))
        ));
    }

    /// A database file with a second name, as `cp -al` makes for a quick copy, would be written from
    /// two directories under two locks.
    #[test]
    fn a_file_with_a_second_name_is_refused() {
        let tmp = dir(0o700);
        let other = dir(0o700);
        let file = tmp.path().join("invoices.sqlite");
        put(&file);
        fs::hard_link(&file, other.path().join("invoices.sqlite")).unwrap();
        for at in [tmp.path(), other.path()] {
            let refused = DataDir::open(at);
            assert!(
                matches!(refused, Err(DataDirError::Linked(n)) if n == "invoices.sqlite"),
                "{at:?}"
            );
        }
        fs::remove_file(other.path().join("invoices.sqlite")).unwrap();
        assert!(DataDir::open(tmp.path()).is_ok());
    }

    /// The lock is on the directory that was opened. When its path leads elsewhere, the files of the
    /// path are not the files that are held.
    #[test]
    fn a_directory_moved_away_under_its_holder_is_noticed() {
        let tmp = dir(0o700);
        let at = tmp.path().join("data");
        let make = || {
            fs::create_dir(&at).unwrap();
            fs::set_permissions(&at, fs::Permissions::from_mode(0o700)).unwrap();
        };
        make();
        let opened = DataDir::open(&at).unwrap();
        assert!(opened.check_files().is_ok());
        fs::rename(&at, tmp.path().join("moved")).unwrap();
        assert!(matches!(opened.check_files(), Err(DataDirError::Moved)));
        make();
        assert!(matches!(opened.check_files(), Err(DataDirError::Moved)));
        // Back in its place it is the held directory again.
        fs::remove_dir(&at).unwrap();
        fs::rename(tmp.path().join("moved"), &at).unwrap();
        assert!(opened.check_files().is_ok());
    }

    #[test]
    fn a_directory_is_held_by_one_opener_at_a_time() {
        let tmp = dir(0o700);
        let first = DataDir::open(tmp.path()).unwrap();
        assert!(matches!(
            DataDir::open(tmp.path()),
            Err(DataDirError::InUse)
        ));
        drop(first);
        assert!(DataDir::open(tmp.path()).is_ok());
    }

    #[test]
    fn only_a_plain_file_name_gives_a_path() {
        let tmp = dir(0o700);
        let opened = DataDir::open(tmp.path()).unwrap();
        for name in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "/etc/passwd",
            ".hidden",
            "a b",
            "a\0b",
        ] {
            assert!(
                matches!(opened.file(name), Err(DataDirError::Name(_))),
                "{name:?}"
            );
        }
    }
}
