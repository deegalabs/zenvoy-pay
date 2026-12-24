//! The folders above a path that a service writes, checked once, with one rule for every crate.
//!
//! A file is named by its path. Whoever can rename a folder above it can put another entry at that
//! path between two uses, so a removal or a second read may reach something this process did not
//! make. A folder is accepted when it belongs to root or to the user of this process and no one
//! else may change its entries: not writable by group or others, or sticky, as a shared temporary
//! folder is, where others cannot rename what is not theirs.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Why the folders above a path were refused. It names the folder, never what is in it.
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("cannot read a folder above the path: {0}")]
    Io(#[from] io::Error),
    #[error("the folder {path} belongs to user {uid}; it must belong to root or to the user of this process", path = .0.display(), uid = .1)]
    Owner(PathBuf, u32),
    #[error("the folder {path} has mode {mode:04o}; others may rename what is in it", path = .0.display(), mode = .1)]
    Writable(PathBuf, u32),
}

/// The path as it is used from here on: absolute, without `.` and without a `/` at its end, and with
/// the links of its parents followed. The last part is left as it is, for an open to refuse a link.
pub fn settled(path: &Path) -> io::Result<PathBuf> {
    let path: PathBuf = std::path::absolute(path)?.components().collect();
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(parent.canonicalize()?.join(name)),
        _ => path.canonicalize(),
    }
}

/// Checks every folder above a settled path, from its parent to `/`.
pub fn check_above(path: &Path) -> Result<(), FolderError> {
    check_above_for(path, rustix::process::geteuid().as_raw())
}

fn check_above_for(path: &Path, uid: u32) -> Result<(), FolderError> {
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            continue;
        }
        let meta = std::fs::metadata(folder)?;
        if meta.uid() != 0 && meta.uid() != uid {
            return Err(FolderError::Owner(folder.to_owned(), meta.uid()));
        }
        let mode = meta.mode() & 0o7777;
        if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            return Err(FolderError::Writable(folder.to_owned(), mode));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn own() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    fn folder(top: &Path, name: &str, mode: u32) -> PathBuf {
        let path = top.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn folders_of_root_and_of_this_user_that_only_they_change_are_accepted() {
        let top = tempfile::tempdir().unwrap();
        let top = settled(top.path()).unwrap();
        let inner = folder(&folder(&top, "a", 0o755), "b", 0o700);
        check_above(&inner.join("file")).unwrap();
        // Sticky and open to all, as /tmp is.
        let shared = folder(&top, "shared", 0o1777);
        check_above(&shared.join("file")).unwrap();
    }

    #[test]
    fn a_folder_group_or_others_may_write_is_refused_wherever_it_is() {
        let top = tempfile::tempdir().unwrap();
        let top = settled(top.path()).unwrap();
        for mode in [0o775, 0o757, 0o777, 0o2775] {
            let open = folder(&top, &format!("open{mode:o}"), mode);
            let below = folder(&open, "below", 0o700);
            for path in [open.join("file"), below.join("file")] {
                match check_above(&path) {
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
        let top = settled(top.path()).unwrap();
        let path = folder(&top, "a", 0o700).join("file");
        // As seen by a process of another user: the test folders are then someone else's.
        match check_above_for(&path, own() + 1) {
            Err(FolderError::Owner(_, uid)) => assert_eq!(uid, own()),
            other => panic!("{other:?}"),
        }
        check_above_for(&path, own()).unwrap();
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
