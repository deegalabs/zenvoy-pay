//! The folder of viewing keys, made from the seed. The files in it cannot spend; they show every
//! payment of their account, so they are handled like secrets. The incoming viewing key of the evidence
//! account, the only one that is meant to be published, goes to a file apart from that folder.
//!
//! The seed and the text of a key are cleared from memory after use. The library's own form of the
//! viewing keys is not, so this belongs on a machine that nobody else uses.

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, ensure, Context};
use pay_core::{folders, key_folder, secrets};
use zcash_keys::keys::{
    UnifiedAddressRequest, UnifiedFullViewingKey, UnifiedIncomingViewingKey, UnifiedSpendingKey,
};
use zcash_protocol::consensus::TEST_NETWORK;
use zeroize::Zeroizing;
use zip32::AccountId;

use crate::seed::Seed;

/// The accounts, by their file.
const ACCOUNTS: [(&str, u32); 2] = [
    (key_folder::HOSTED, key_folder::HOSTED_ACCOUNT),
    (key_folder::EVIDENCE, key_folder::EVIDENCE_ACCOUNT),
];

/// The address of each account that proves which keys these are, at [`key_folder::CHECK_POSITION`].
#[derive(Debug, PartialEq, Eq)]
pub struct Checks {
    pub hosted: String,
    pub evidence: String,
}

/// Makes the folder at `path` and its files, and gives the check addresses. With `incoming`, the
/// incoming viewing key of the evidence account goes to a new file there, apart from the folder.
/// A run that fails tries to remove what it made. When the key file was written before the failure, the
/// error ends with whether it is gone.
pub fn create(
    path: &Path,
    seed: &Seed,
    birthday: u32,
    incoming: Option<&Path>,
) -> anyhow::Result<Checks> {
    create_with(path, seed, birthday, incoming, &mut |_| {})
}

/// [`create`], calling `before` with the path of each file before it is made.
fn create_with(
    path: &Path,
    seed: &Seed,
    birthday: u32,
    incoming: Option<&Path>,
    before: &mut dyn FnMut(&Path),
) -> anyhow::Result<Checks> {
    // Derived before anything is written: a seed that gives no key leaves no folder.
    let [hosted, evidence] = ACCOUNTS.map(|(name, account)| derive(seed, name, account));
    let (hosted, evidence) = (hosted?, evidence?);
    let height = format!("{birthday}\n");
    let files: [(&str, &[u8]); 3] = [
        (hosted.file, hosted.text.as_bytes()),
        (evidence.file, evidence.text.as_bytes()),
        (key_folder::BIRTHDAY, height.as_bytes()),
    ];

    let checks = Checks {
        hosted: hosted.check,
        evidence: evidence.check,
    };

    // The path as it was checked, so that what is removed after a failure is what was made.
    let path = folders::checked(path).context("the folder of viewing keys")?;
    // Before the folder, which is not there yet: so this file is never in it.
    let incoming = match incoming {
        Some(file) => Some(write_incoming(file, &evidence.text, &checks, before)?),
        None => None,
    };
    match (make_folder(&path, &files, before), incoming) {
        (Ok(()), _) => Ok(checks),
        (Err(e), Some(file)) => {
            let left = remove(&file);
            Err(anyhow!(
                "{e:#}; the file of the incoming viewing key: {left}"
            ))
        }
        (Err(e), None) => Err(e),
    }
}

/// Removes a file that this run made, and says what is left to do.
pub fn remove(file: &Path) -> &'static str {
    match std::fs::remove_file(file) {
        Ok(()) => "it was removed",
        Err(_) => "remove it",
    }
}

/// Makes the folder at `path` with `files` in it, or nothing.
fn make_folder(
    path: &Path,
    files: &[(&str, &[u8])],
    before: &mut dyn FnMut(&Path),
) -> anyhow::Result<()> {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .context("the folder of viewing keys, which must not exist yet")?;
    let mut made = Vec::new();
    let whole = fill(path, files, &mut made, before);
    if whole.is_err() {
        // By name, and only what this run made. The folder goes only when it is empty.
        for file in &made {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_dir(path);
    }
    whole
}

/// Writes the incoming viewing key of the full one in `full` to a new file at `path`, and gives the
/// path of the file as it was checked.
fn write_incoming(
    path: &Path,
    full: &str,
    checks: &Checks,
    before: &mut dyn FnMut(&Path),
) -> anyhow::Result<PathBuf> {
    let text = incoming_text(full, &checks.evidence)?;
    let path = folders::checked(path).context(
        "the file of the incoming viewing key; its folder must exist, and is not --out-dir",
    )?;
    let beside = path
        .parent()
        .context("the file of the incoming viewing key")?;
    if holds_viewing_keys(beside) {
        bail!("this folder holds viewing keys for the service; give the incoming viewing key another folder");
    }
    before(&path);
    secrets::create(&path, text.as_bytes())
        .map_err(|e| anyhow!("the file of the incoming viewing key: {e}"))?;
    let same = secrets::load(&path)
        .is_ok_and(|read| text.as_bytes().strip_suffix(b"\n") == Some(read.expose()));
    if !same {
        let left = remove(&path);
        bail!("the file of the incoming viewing key did not read back as it was written; {left}");
    }
    Ok(path)
}

/// Whether the folder at `path` has a file of the folder that goes to the service.
pub fn holds_viewing_keys(path: &Path) -> bool {
    let there = |name| path.join(name).symlink_metadata().is_ok();
    key_folder::FILES.into_iter().any(there)
}

/// Writes `files` into the folder at `path`, reads them back, and lists in `made` what it wrote.
fn fill(
    path: &Path,
    files: &[(&str, &[u8])],
    made: &mut Vec<PathBuf>,
    before: &mut dyn FnMut(&Path),
) -> anyhow::Result<()> {
    for (name, text) in files {
        let file = path.join(name);
        before(&file);
        // The text of this error ends with that of its cause.
        secrets::create(&file, text).map_err(|e| anyhow!("the file {name}: {e}"))?;
        made.push(file);
    }
    let folder = secrets::Folder::open(path).context("the folder of viewing keys")?;
    for (name, text) in files {
        let read = folder
            .load(name)
            .with_context(|| format!("the file {name}"))?;
        if text.strip_suffix(b"\n") != Some(read.expose()) {
            bail!("the file {name} did not read back as it was written");
        }
    }
    // The folder's own entry, so that a power cut does not lose it.
    let above = path.parent().context("the folder of viewing keys")?;
    let above = std::fs::File::open(above).and_then(|above| above.sync_all());
    above.context("the folder above the viewing keys")
}

/// The viewing key of one account.
struct Derived {
    file: &'static str,
    /// The text of the key and a line feed.
    text: Zeroizing<String>,
    check: String,
}

/// The incoming viewing key of the full one in `full`, and a line feed. It shows what the addresses of
/// the account receive, and nothing that the account sends. `check` is the evidence check address: the
/// key of another account is refused.
fn incoming_text(full: &str, check: &str) -> anyhow::Result<Zeroizing<String>> {
    let key = UnifiedFullViewingKey::decode(&TEST_NETWORK, full.trim_end())
        .ok()
        .context("the viewing key does not read back")?;
    let encoded = key.to_unified_incoming_viewing_key().encode(&TEST_NETWORK);
    let encoded = encoded.ok().map(Zeroizing::new);
    let encoded = encoded.context("the incoming viewing key has no text")?;
    check_incoming(&encoded, check)?;
    let mut text = Zeroizing::new(String::with_capacity(encoded.len() + 1));
    text.push_str(&encoded);
    text.push('\n');
    Ok(text)
}

/// This key is made to be published one day. So `text` must be an incoming viewing key, no full one,
/// and of the account with the address `check`.
fn check_incoming(text: &str, check: &str) -> anyhow::Result<()> {
    ensure!(
        UnifiedFullViewingKey::decode(&TEST_NETWORK, text).is_err(),
        "this is a full viewing key, not an incoming one"
    );
    let key = UnifiedIncomingViewingKey::decode(&TEST_NETWORK, text)
        .ok()
        .context("this is not an incoming viewing key")?;
    let address = key.address(
        key_folder::CHECK_POSITION.into(),
        UnifiedAddressRequest::ORCHARD,
    );
    let address = address
        .ok()
        .context("the incoming viewing key has no check address")?;
    ensure!(
        address.encode(&TEST_NETWORK) == check,
        "this incoming viewing key is not of the evidence account"
    );
    Ok(())
}

/// The errors of the library are left out: they can repeat what they were given.
fn derive(seed: &Seed, file: &'static str, account: u32) -> anyhow::Result<Derived> {
    let account = AccountId::try_from(account)
        .ok()
        .context("the account number")?;
    let spending = UnifiedSpendingKey::from_seed(&TEST_NETWORK, seed.expose(), account)
        .ok()
        .context("this seed gives no key; make another")?;
    let viewing = spending.to_unified_full_viewing_key();
    let encoded = viewing.encode(&TEST_NETWORK).ok().map(Zeroizing::new);
    let encoded = encoded.context("the viewing key has no text")?;
    // With room for the line feed: a text that grows leaves a copy that nothing clears.
    let mut text = Zeroizing::new(String::with_capacity(encoded.len() + 1));
    text.push_str(&encoded);
    text.push('\n');
    let check = viewing
        .address(
            key_folder::CHECK_POSITION.into(),
            UnifiedAddressRequest::ORCHARD,
        )
        .ok()
        .context("the account has no check address")?;
    Ok(Derived {
        file,
        text,
        check: check.encode(&TEST_NETWORK),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use pay_core::key_folder::{BIRTHDAY, EVIDENCE, FILES, HOSTED};

    use super::*;
    use crate::seed::tests::{counted, folder, put};

    /// The Orchard full viewing keys (`ak`, `nk`, `rivk`) of the seed 00 01 .. 1f at m/32'/1'/0' and
    /// m/32'/1'/1'. They come from a separate program written from ZIP 32 and the protocol
    /// specification, which first gave the published vectors of both.
    const KNOWN: [(&str, &str); 2] = [
        (
            HOSTED,
            "86b936e607cbf53170f8b3afe29c86be07f8f5c8e7276e0bfd43d77ba8933303\
             abce194004da467d49ccd2b38e247c364cfd866b7a43869bbca885e81e62fd0f\
             bf118f14c6d56e9a986cc51e6cd7f395e5bc03afeb8ba5bcec9a239af1cb462a",
        ),
        (
            EVIDENCE,
            "7bf6fcea2a7385680f52def306ea153da2db9a5f3d677d89a65c13325136051a\
             848e938ec0c0e78a3264d95903c9b209cf1f7050c371034999d784887489d832\
             de7b28b80e9fe3b84aa2698ea757fb32e75826589921cf5677cf10c46137d515",
        ),
    ];

    /// The Orchard incoming viewing key (`dk`, `ivk`) of the evidence key above. A separate program
    /// computed it from that key, with the steps of the protocol specification and the curve constants of
    /// `pasta_curves`. It first gave the published vectors.
    const KNOWN_INCOMING: &str = "6c9ab345c9d033a5c285a34f64142ae7fb7a568932495f5e9d89bf04995b36a7\
         b8db7f3abb5e5caef81329bf1959c667f454ceff39c5f6701e1b8fb62d6ef10e";

    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_known_seed_gives_the_known_keys() {
        let dir = folder();
        let out = dir.path().join("keys");
        create(&out, &counted(), 4_200_000, None).unwrap();
        for (name, known) in KNOWN {
            let text = std::fs::read_to_string(out.join(name)).unwrap();
            let key = UnifiedFullViewingKey::decode(&TEST_NETWORK, text.trim_end()).unwrap();
            let bytes = key.orchard().unwrap().to_bytes();
            assert_eq!(hex::encode(bytes), known, "{name}");
        }
        assert_eq!(std::fs::read(out.join(BIRTHDAY)).unwrap(), b"4200000\n");
    }

    #[test]
    fn the_service_reads_the_files_and_finds_the_same_check_addresses() {
        let dir = folder();
        let out = dir.path().join("keys");
        let checks = create(&out, &counted(), 1, None).unwrap();
        let of = |name| {
            let key = zcash_watch::load_viewing_key(&out.join(name)).unwrap();
            key.address(0).unwrap().text
        };
        assert_eq!(checks.hosted, of(HOSTED));
        assert_eq!(checks.evidence, of(EVIDENCE));
        assert_ne!(checks.hosted, checks.evidence);
        // The same seed proves itself again, whatever the birthday.
        let again = create(&dir.path().join("again"), &counted(), 9, None).unwrap();
        assert_eq!(again, checks);
    }

    #[test]
    fn the_folder_holds_the_three_files_for_their_owner_alone() {
        let dir = folder();
        let out = dir.path().join("keys");
        let mut order = Vec::new();
        create_with(&out, &counted(), 1, None, &mut |path| {
            order.push(path.file_name().unwrap().to_str().unwrap().to_owned())
        })
        .unwrap();
        assert_eq!(order, FILES, "the birthday is last");
        let mut expected = FILES.map(str::to_owned).to_vec();
        expected.sort();
        assert_eq!(names(&out), expected);
        assert_eq!(mode(&out), 0o700);
        for name in FILES {
            assert_eq!(mode(&out.join(name)), 0o600, "{name}");
        }
    }

    #[test]
    fn whatever_is_at_the_path_is_left_as_it_was() {
        let dir = folder();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("empty")).unwrap();
        put(&at("file"), b"mine", 0o600);
        symlink(at("empty"), at("link")).unwrap();
        symlink(at("absent"), at("nowhere")).unwrap();
        for name in ["empty", "file", "link", "nowhere"] {
            assert!(create(&at(name), &counted(), 1, None).is_err(), "{name}");
        }
        assert!(names(&at("empty")).is_empty());
        assert_eq!(std::fs::read(at("file")).unwrap(), b"mine");
        assert!(!at("absent").exists());
        // Others may change the folder above.
        std::fs::set_permissions(at("empty"), PermissionsExt::from_mode(0o777)).unwrap();
        assert!(create(&at("empty/keys"), &counted(), 1, None).is_err());
        assert!(names(&at("empty")).is_empty());
    }

    #[test]
    fn a_folder_that_holds_the_seed_file_is_never_the_one_that_is_made() {
        let dir = folder();
        let holds = dir.path().join("holds");
        std::fs::create_dir_all(holds.join("sub")).unwrap();
        put(&holds.join("seed"), b"seed", 0o600);
        symlink(&holds, dir.path().join("linked")).unwrap();
        let paths = [
            holds.clone(),
            holds.join("sub/.."),
            holds.join("."),
            dir.path().join("linked"),
            dir.path().join("linked/sub/.."),
        ];
        for path in paths {
            assert!(create(&path, &counted(), 1, None).is_err(), "{path:?}");
            assert_eq!(names(&holds), ["seed", "sub"]);
        }
    }

    #[test]
    fn a_failure_removes_what_this_run_made_and_nothing_else() {
        for blocked in FILES {
            let dir = folder();
            let out = dir.path().join("keys");
            // Something else puts a file at the name just before it is made.
            let failed = create_with(&out, &counted(), 1, None, &mut |path| {
                if path.ends_with(blocked) {
                    put(path, b"foreign", 0o600);
                }
            });
            assert!(failed.is_err(), "{blocked}");
            assert_eq!(names(&out), [blocked]);
            assert_eq!(std::fs::read(out.join(blocked)).unwrap(), b"foreign");
        }
    }

    #[test]
    fn an_empty_folder_is_removed_after_a_failure() {
        let dir = folder();
        let out = dir.path().join("keys");
        let failed = create_with(&out, &counted(), 1, None, &mut |path| {
            // The first file gets a folder that others may change, which is refused.
            if path.ends_with(HOSTED) {
                std::fs::set_permissions(&out, PermissionsExt::from_mode(0o777)).unwrap();
            }
        });
        assert!(failed.is_err());
        assert!(!out.exists());
    }

    #[test]
    fn a_file_changed_after_it_was_written_is_noticed() {
        let dir = folder();
        let out = dir.path().join("keys");
        let failed = create_with(&out, &counted(), 1, None, &mut |path| {
            if path.ends_with(BIRTHDAY) {
                put(&out.join(HOSTED), b"other", 0o600);
            }
        });
        assert!(failed.is_err());
        assert!(!out.exists());
    }

    #[test]
    fn no_error_shows_a_key_or_a_file_of_the_folder_made() {
        let dir = folder();
        let out: PathBuf = dir.path().join("keys");
        std::fs::create_dir(&out).unwrap();
        let error = create(&out, &counted(), 1, None).unwrap_err();
        let shown = format!("{error:#} {error:?}");
        assert!(
            !shown.contains("uview") && !shown.contains("0001020304"),
            "{shown}"
        );
    }

    #[test]
    fn the_evidence_account_gives_its_incoming_key_and_not_the_full_one() {
        let dir = folder();
        let (out, file) = (dir.path().join("keys"), dir.path().join("incoming"));
        let checks = create(&out, &counted(), 1, Some(&file)).unwrap();
        assert_eq!(names(dir.path()), ["incoming", "keys"]);
        assert_eq!(names(&out).len(), FILES.len());
        assert_eq!(mode(&file), 0o600);
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.strip_suffix('\n').unwrap();
        assert!(UnifiedFullViewingKey::decode(&TEST_NETWORK, text).is_err());
        let key = UnifiedIncomingViewingKey::decode(&TEST_NETWORK, text).unwrap();
        let bytes = key.orchard().as_ref().unwrap().to_bytes();
        assert_eq!(hex::encode(bytes), KNOWN_INCOMING);
        // The Sapling part, as the full key gives it for the addresses that it hands out.
        let full = std::fs::read_to_string(out.join(EVIDENCE)).unwrap();
        let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, full.trim_end()).unwrap();
        let external = full.sapling().unwrap().to_external_ivk().to_bytes();
        assert_eq!(key.sapling().as_ref().unwrap().to_bytes(), external);
        assert!(!key.has_transparent());

        // It is the key of every address of the account that the service gives.
        let full = zcash_watch::load_viewing_key(&out.join(EVIDENCE)).unwrap();
        let at = |position: u32| {
            let address = key.address(position.into(), UnifiedAddressRequest::ORCHARD);
            address.unwrap().encode(&TEST_NETWORK)
        };
        for position in [0, 1, 2, 1_000_000, u32::MAX] {
            assert_eq!(at(position), full.address(position).unwrap().text);
        }
        assert_eq!(at(0), checks.evidence);
    }

    #[test]
    fn only_the_incoming_key_of_the_evidence_account_passes() {
        let [hosted, evidence] =
            ACCOUNTS.map(|(name, account)| derive(&counted(), name, account).unwrap());
        assert!(incoming_text(&evidence.text, &evidence.check).is_ok());
        assert!(incoming_text(&hosted.text, &evidence.check).is_err());
        let hosted_incoming = incoming_text(&hosted.text, &hosted.check).unwrap();
        for (text, why) in [
            (evidence.text.as_str(), "a full viewing key"),
            (&hosted.text, "a full viewing key"),
            (&hosted_incoming, "not of the evidence account"),
            ("0001020304", "not an incoming viewing key"),
        ] {
            let error = check_incoming(text.trim_end(), &evidence.check).unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains(why) && !error.contains("uivk"), "{error}");
        }
    }

    #[test]
    fn a_place_that_is_not_free_or_not_apart_gets_no_incoming_key() {
        let dir = folder();
        let at = |name: &str| dir.path().join(name);
        put(&at("file"), b"mine", 0o600);
        symlink(at("absent"), at("nowhere")).unwrap();
        for name in ["old", "open"] {
            std::fs::create_dir(at(name)).unwrap();
        }
        put(&at("old").join(HOSTED), b"key", 0o600);
        std::fs::set_permissions(at("open"), PermissionsExt::from_mode(0o777)).unwrap();
        let before = names(dir.path());
        let taken = ["file", "nowhere", "old", "old/new", "open/new"];
        for name in taken.into_iter().chain(["keys/new", "keys", "none/new"]) {
            let made = create(&at("keys"), &counted(), 1, Some(&at(name)));
            assert!(made.is_err(), "{name}");
            assert_eq!(names(dir.path()), before, "{name}");
        }
        assert_eq!(std::fs::read(at("file")).unwrap(), b"mine");
        assert_eq!(names(&at("old")), [HOSTED]);
        assert!(names(&at("open")).is_empty());
    }

    #[test]
    fn a_failure_leaves_neither_the_folder_nor_the_incoming_key() {
        let dir = folder();
        let (out, file) = (dir.path().join("keys"), dir.path().join("incoming"));
        let mut order = Vec::new();
        let failed = create_with(&out, &counted(), 1, Some(&file), &mut |path| {
            order.push(path.to_owned());
            if path.ends_with(BIRTHDAY) {
                put(&out.join(HOSTED), b"other", 0o600);
            }
        });
        assert!(failed.is_err());
        assert_eq!(order[0], file, "before the folder is made");
        assert!(names(dir.path()).is_empty());
        // What cannot be removed is told.
        let failed = create_with(&out, &counted(), 1, Some(&file), &mut |path| {
            if path.ends_with(BIRTHDAY) {
                std::fs::remove_file(&file).unwrap();
                std::fs::create_dir(&file).unwrap();
                put(&out.join(HOSTED), b"other", 0o600);
            }
        });
        let error = format!("{:#}", failed.unwrap_err());
        assert!(
            error.contains("the incoming viewing key: remove it"),
            "{error}"
        );
        assert_eq!(names(dir.path()), ["incoming"]);
        std::fs::remove_dir(&file).unwrap();
        // The folder was there before: it stays, and there is no key file.
        std::fs::create_dir(&out).unwrap();
        assert!(create(&out, &counted(), 1, Some(&file)).is_err());
        assert_eq!(names(dir.path()), ["keys"]);
    }
}
