//! The seed: 32 random bytes, kept as 64 hexadecimal characters in a file of the operator alone.
//!
//! The seed can spend. No error or debug output of this module shows it.

use std::path::Path;

use anyhow::{anyhow, bail, Context};
use pay_core::{folders, secrets};
use rand::TryRng;
use zeroize::Zeroizing;

use crate::keys::{holds_viewing_keys, remove};

/// The length of a seed.
const BYTES: usize = 32;

/// The seed. It has no `Debug`, so no output can show it by accident.
///
/// On the heap: it is cleared when it is dropped, and moving it leaves no copy behind.
pub struct Seed(Box<Zeroizing<[u8; BYTES]>>);

impl Seed {
    /// Room for a seed, all zero.
    fn empty() -> Self {
        Self(Box::new(Zeroizing::new([0; BYTES])))
    }

    /// The seed itself. It goes to the derivation and nowhere else.
    pub fn expose(&self) -> &[u8; BYTES] {
        &self.0
    }

    /// The seed in `text`: 64 lower-case hexadecimal characters and nothing else.
    fn from_text(text: &[u8]) -> Option<Self> {
        // The decoder takes capital letters too; one seed has one text.
        if text.iter().any(u8::is_ascii_uppercase) {
            return None;
        }
        let mut seed = Self::empty();
        hex::decode_to_slice(text, &mut seed.0[..]).ok()?;
        // What a source that gave nothing would leave.
        (*seed.expose() != [0; BYTES]).then_some(seed)
    }
}

/// Whether the last part of `path` could be a seed, pasted in the place of a path. A file or a folder
/// would get it as its name.
pub fn is_pasted(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().as_encoded_bytes();
    name.len() == 2 * BYTES && name.iter().all(u8::is_ascii_hexdigit)
}

/// Makes a new seed from `source` and writes it to a new file at `path`.
pub fn create(path: &Path, source: &mut impl TryRng) -> anyhow::Result<()> {
    let mut seed = Seed::empty();
    // Its error says nothing of use, and could come from any source.
    let filled = source.try_fill_bytes(&mut seed.0[..]);
    if filled.is_err() || *seed.expose() == [0; BYTES] {
        bail!("the system gave no random bytes; nothing was written");
    }
    let mut text = Zeroizing::new([b'\n'; 2 * BYTES + 1]);
    hex::encode_to_slice(&seed.0[..], &mut text[..2 * BYTES]).context("the seed as text")?;
    // The path as it was checked, so that what is read back and removed is what was made.
    let path = folders::checked(path).context("the seed file")?;
    // That folder goes to the machine of the service, and the seed would go with it.
    let beside = path.parent().context("the seed file")?;
    if holds_viewing_keys(beside) {
        bail!("this folder holds viewing keys for the service; give the seed another folder");
    }
    // The text of this error, and of the one in `load`, ends with that of its cause.
    secrets::create(&path, &text[..]).map_err(|e| anyhow!("the seed file: {e}"))?;
    let same = load(&path).is_ok_and(|read| read.expose() == seed.expose());
    if !same {
        let left = remove(&path);
        bail!("the seed file did not read back as it was written; {left}");
    }
    Ok(())
}

/// Reads the seed from the file at `path`, which nobody but this user may read.
pub fn load(path: &Path) -> anyhow::Result<Seed> {
    let file = secrets::load(path).map_err(|e| anyhow!("the seed file: {e}"))?;
    Seed::from_text(file.expose()).context(
        "the seed file must hold 64 lower-case hexadecimal characters, not all zero, and nothing else",
    )
}

#[cfg(test)]
pub mod tests {
    use std::convert::Infallible;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    use pay_core::key_folder;

    use super::*;

    /// A source that always gives the same byte.
    struct Same(u8);

    impl TryRng for Same {
        type Error = Infallible;
        fn try_next_u32(&mut self) -> Result<u32, Infallible> {
            Ok(u32::from_ne_bytes([self.0; 4]))
        }
        fn try_next_u64(&mut self) -> Result<u64, Infallible> {
            Ok(u64::from_ne_bytes([self.0; 8]))
        }
        fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Infallible> {
            out.fill(self.0);
            Ok(())
        }
    }

    /// A source that fails after it wrote a part.
    struct Broken;

    impl TryRng for Broken {
        type Error = std::fmt::Error;
        fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
            Err(std::fmt::Error)
        }
        fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
            Err(std::fmt::Error)
        }
        fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Self::Error> {
            out[0] = 1;
            Err(std::fmt::Error)
        }
    }

    pub fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700)).unwrap();
        dir
    }

    /// The seed 00 01 .. 1f, the one of the published ZIP 32 vectors.
    pub fn counted() -> Seed {
        Seed(Box::new(Zeroizing::new(std::array::from_fn(|i| i as u8))))
    }

    pub fn put(path: &Path, text: &[u8], mode: u32) {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    }

    fn refused(path: &Path) -> String {
        let error = load(path).err().expect("refused");
        format!("{error:#} {error:?}")
    }

    #[test]
    fn a_new_seed_is_written_as_text_for_its_owner_alone_and_reads_back() {
        let dir = folder();
        let path = dir.path().join("seed");
        create(&path, &mut Same(0xab)).unwrap();
        let text = std::fs::read(&path).unwrap();
        assert_eq!(text, format!("{}\n", "ab".repeat(32)).as_bytes());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        assert_eq!(load(&path).unwrap().expose(), &[0xab; 32]);
    }

    #[test]
    fn two_seeds_differ() {
        let dir = folder();
        let paths: Vec<PathBuf> = ["a", "b"].iter().map(|n| dir.path().join(n)).collect();
        for path in &paths {
            create(path, &mut rand::rngs::SysRng).unwrap();
        }
        let [a, b] = [&paths[0], &paths[1]].map(|p| load(p).unwrap());
        assert_ne!(a.expose(), b.expose());
    }

    #[test]
    fn a_failed_or_empty_random_source_makes_no_file() {
        let dir = folder();
        let path = dir.path().join("seed");
        assert!(create(&path, &mut Broken).is_err());
        assert!(create(&path, &mut Same(0)).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn nothing_at_the_path_is_overwritten() {
        let dir = folder();
        let (file, link, nowhere) = (
            dir.path().join("file"),
            dir.path().join("link"),
            dir.path().join("nowhere"),
        );
        put(&file, b"mine", 0o600);
        symlink(&file, &link).unwrap();
        symlink(dir.path().join("absent"), &nowhere).unwrap();
        for path in [&file, &link, &nowhere] {
            assert!(create(path, &mut Same(1)).is_err(), "{path:?}");
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"mine");
        assert!(!dir.path().join("absent").exists());
        // Others may change the folder.
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, PermissionsExt::from_mode(0o777)).unwrap();
        assert!(create(&open.join("seed"), &mut Same(1)).is_err());
        assert_eq!(std::fs::read_dir(&open).unwrap().count(), 0);
    }

    #[test]
    fn no_seed_is_put_beside_the_keys_that_leave() {
        for name in key_folder::FILES {
            let dir = folder();
            put(&dir.path().join(name), b"x", 0o600);
            assert!(create(&dir.path().join("seed"), &mut Same(1)).is_err());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "{name}");
        }
    }

    #[test]
    fn only_the_exact_text_is_a_seed() {
        let dir = folder();
        let path = dir.path().join("seed");
        let good = "0123456789abcdef".repeat(4);
        for yes in [good.clone(), format!("{good}\n")] {
            put(&path, yes.as_bytes(), 0o600);
            assert_eq!(hex::encode(load(&path).unwrap().expose()), good);
        }
        let shorter = &good[1..];
        for no in [
            String::new(),
            "\n".to_owned(),
            shorter.to_owned(),
            format!("{good}0"),
            format!("{good}00"),
            good.to_uppercase(),
            format!("0x{}", &good[2..]),
            format!("0x{good}"),
            format!("{good}\r\n"),
            format!("{good}\n\n"),
            format!("{good} "),
            format!(" {good}"),
            format!(" {shorter}"),
            format!("g{shorter}"),
            "0".repeat(64),
            "abandon ".repeat(8),
        ] {
            put(&path, no.as_bytes(), 0o600);
            let shown = refused(&path);
            for part in [&good[8..24], &good.to_uppercase()[8..24], "abandon"] {
                assert!(!shown.contains(part), "{shown}");
            }
        }
        put(&path, &[0xff; 64], 0o600);
        refused(&path);
    }

    #[test]
    fn a_seed_file_others_can_read_is_refused() {
        let dir = folder();
        let path = dir.path().join("seed");
        for mode in [0o640, 0o604, 0o644, 0o700] {
            put(&path, "ab".repeat(32).as_bytes(), mode);
            assert!(!refused(&path).contains("abab"), "{mode:o}");
        }
        refused(&dir.path().join("absent"));
        refused(dir.path());
    }
}
