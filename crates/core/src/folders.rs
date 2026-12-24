//! The folders above a path that a service writes, checked once, with one rule for every crate.
//!
//! A file is named by its path. Whoever can rename a folder above it can put another entry at that
//! path between two uses, so a removal or a second read may reach something this process did not
//! make. A folder is accepted when it belongs to root or to the user of this process and no one
//! else may change its entries: not writable by group or others, or sticky, as a shared temporary
//! folder is, where others cannot rename what is not theirs.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// Why the folders above a path were refused. It names the folder, never what is in it.
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the folder {path} belongs to user {uid}; it must belong to root or to the user of this process", path = .0.display(), uid = .1)]
    Owner(PathBuf, u32),
    #[error("the folder {path} has mode {mode:04o}; others may rename what is in it", path = .0.display(), mode = .1)]
    Writable(PathBuf, u32),
    #[error("the link {path} belongs to user {uid}; it must belong to root or to the user of this process", path = .0.display(), uid = .1)]
    Link(PathBuf, u32),
}

/// The path as it is used from here on: absolute, without `.`, `..` and links in its parents. Every
/// folder passed through to reach it is checked, the ones that hold a followed link included, and a
/// link must itself belong to root or to the user of this process. The last part is left as it is,
/// for an open to refuse a link.
pub fn checked(path: &Path) -> Result<PathBuf, FolderError> {
    walk(path, false, own())
}

/// As [`checked`], with a link at the last part followed too: what to open for reading.
pub fn followed(path: &Path) -> Result<PathBuf, FolderError> {
    walk(path, true, own())
}

fn own() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// More links than this in one path are taken for a loop.
const MAX_LINKS: u32 = 40;

fn walk(path: &Path, follow_last: bool, uid: u32) -> Result<PathBuf, FolderError> {
    fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> + '_ {
        let named = |c: &Component| !matches!(c, Component::RootDir | Component::CurDir);
        let parts = path.components().filter(named);
        parts.map(|c| c.as_os_str().to_owned())
    }

    let path = std::path::absolute(path)?;
    let mut rest: VecDeque<OsString> = parts(&path).collect();
    let mut at = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = rest.pop_front() {
        check_folder(&at, uid)?;
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        if rest.is_empty() && !follow_last {
            return Ok(next);
        }
        let meta = std::fs::symlink_metadata(&next)?;
        if !meta.file_type().is_symlink() {
            at = next;
            continue;
        }
        // Its owner decides where it leads, in a sticky folder too.
        if meta.uid() != 0 && meta.uid() != uid {
            return Err(FolderError::Link(next, meta.uid()));
        }
        links += 1;
        if links > MAX_LINKS {
            return Err(io::Error::other("too many links").into());
        }
        let target = std::fs::read_link(&next)?;
        if target.is_absolute() {
            at = PathBuf::from("/");
        }
        for part in parts(&target).rev() {
            rest.push_front(part);
        }
    }
    Ok(at)
}

/// Whether no one but root and this user can change the entries of a folder.
fn check_folder(folder: &Path, uid: u32) -> Result<(), FolderError> {
    let meta = std::fs::metadata(folder)?;
    if meta.uid() != 0 && meta.uid() != uid {
        return Err(FolderError::Owner(folder.to_owned(), meta.uid()));
    }
    let mode = meta.mode() & 0o7777;
    if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        return Err(FolderError::Writable(folder.to_owned(), mode));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn folder(top: &Path, name: &str, mode: u32) -> PathBuf {
        let path = top.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn folders_of_root_and_of_this_user_that_only_they_change_are_accepted() {
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        let inner = folder(&folder(&top, "a", 0o755), "b", 0o700);
        checked(&inner.join("file")).unwrap();
        // Sticky and open to all, as /tmp is.
        let shared = folder(&top, "shared", 0o1777);
        checked(&shared.join("file")).unwrap();
    }

    #[test]
    fn a_folder_group_or_others_may_write_is_refused_wherever_it_is() {
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        for mode in [0o775, 0o757, 0o777, 0o2775] {
            let open = folder(&top, &format!("open{mode:o}"), mode);
            let below = folder(&open, "below", 0o700);
            for path in [open.join("file"), below.join("file")] {
                match checked(&path) {
                    Err(FolderError::Writable(at, m)) => {
                        assert_eq!((at, m), (open.clone(), mode));
                    }
                    other => panic!("{mode:o} {path:?}: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn a_folder_of_another_user_is_refused() {
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        let path = folder(&top, "a", 0o700).join("file");
        // As seen by a process of another user: the test folders are then someone else's.
        match walk(&path, false, own() + 1) {
            Err(FolderError::Owner(_, uid)) => assert_eq!(uid, own()),
            other => panic!("{other:?}"),
        }
        walk(&path, false, own()).unwrap();
    }

    #[test]
    fn a_link_is_followed_and_every_folder_on_the_way_is_checked() {
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        let private = folder(&top, "private", 0o700);
        let shared = folder(&top, "shared", 0o700);
        fs::write(private.join("file"), b"x").unwrap();
        std::os::unix::fs::symlink("../private", shared.join("folder")).unwrap();
        std::os::unix::fs::symlink(private.join("file"), shared.join("file")).unwrap();
        let through = shared.join("folder").join("file");
        assert_eq!(checked(&through).unwrap(), private.join("file"));
        assert_eq!(checked(&shared.join("file")).unwrap(), shared.join("file"));
        assert_eq!(
            followed(&shared.join("file")).unwrap(),
            private.join("file")
        );
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        for path in [through, shared.join("file")] {
            match followed(&path) {
                Err(FolderError::Writable(at, _)) => assert_eq!(at, shared),
                other => panic!("{path:?}: {other:?}"),
            }
        }
        // Two links that name each other end, with an error.
        std::os::unix::fs::symlink("b", top.join("a")).unwrap();
        std::os::unix::fs::symlink("a", top.join("b")).unwrap();
        assert!(matches!(followed(&top.join("a")), Err(FolderError::Io(_))));
    }

    #[test]
    fn a_folder_reached_through_a_link_is_checked_as_any_other() {
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        let private = folder(&top, "private", 0o700);
        let open = folder(&top, "open", 0o777);
        std::os::unix::fs::symlink(&open, private.join("keys")).unwrap();
        let through = private.join("keys").join("file");
        let created = crate::secrets::create(&through, b"x");
        for found in [checked(&through), followed(&through)] {
            match found {
                Err(FolderError::Writable(at, _)) => assert_eq!(at, open),
                other => panic!("{other:?}"),
            }
        }
        match created {
            Err(crate::secrets::SecretError::Folder(FolderError::Writable(at, _))) => {
                assert_eq!(at, open);
            }
            other => panic!("{other:?}"),
        }
        assert!(!open.join("file").exists());
    }

    #[test]
    fn a_link_of_another_user_is_refused_even_where_only_its_owner_can_move_it() {
        // Directly in /tmp, which root owns and is sticky.
        let at = tempfile::Builder::new()
            .make_in("/tmp", |path| std::os::unix::fs::symlink("/", path))
            .unwrap();
        walk(at.path(), true, own()).unwrap();
        // Root's own links are followed by anyone.
        if own() != 0 {
            match walk(at.path(), true, own() + 1) {
                Err(FolderError::Link(link, uid)) => assert_eq!((&*link, uid), (at.path(), own())),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn the_message_names_the_folder_and_its_mode() {
        let err = FolderError::Writable(PathBuf::from("/srv/shop"), 0o777);
        assert_eq!(
            err.to_string(),
            "the folder /srv/shop has mode 0777; others may rename what is in it"
        );
    }
}
