//! `merchant init`: the configuration and the key file. On any failure after the first file is
//! made, the files this run made are removed; a process stopped half way can still leave one, and
//! the next run then refuses to write over it.
//!
//! The folders of both paths are checked by `pay_core::folders` before anything is written, so no
//! one else can rename what is in them: the key file is read back, and either file removed on a
//! failure, through its checked path.

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{bail, Context};
use merchant_client::mac::{Key, KEY_BYTES};
use pay_core::{folders, secrets};
use serde::Serialize;
use zeroize::Zeroizing;

/// What `serve` reads. No secret: the key stays in its own file.
#[derive(Serialize)]
struct Config<'a> {
    facilitator: &'a str,
    key_id: &'a str,
    upstream: &'a str,
    key_file: &'a Path,
}

/// The values of the configuration besides the key file. `serve` checks what the addresses
/// mean when it starts; here they only have to be one line of plain text with no user name,
/// query or fragment, where a password or a token could hide.
pub struct Values {
    pub facilitator: String,
    pub key_id: String,
    pub upstream: String,
}

const MAX_VALUE: usize = 256;
/// The key as text, and one line feed.
const MAX_INPUT: usize = 2 * KEY_BYTES + 1;

pub fn run(config: &Path, key_file: &Path, values: &Values) -> anyhow::Result<()> {
    // No message quotes a value: a key pasted there would be printed.
    merchant_client::key_id(&values.key_id).context("key-id")?;
    for (name, value) in [
        ("facilitator", &values.facilitator),
        ("upstream", &values.upstream),
    ] {
        if !plain(value) {
            bail!(
                "{name} must be 1 to {MAX_VALUE} visible ASCII characters, without a space, a quote, '@', '?' or '#'"
            );
        }
    }
    // Read without the buffer of `std::io::Stdin`, which would keep a copy of the key.
    let stdin = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    if stdin.is_terminal() {
        bail!("standard input is a terminal; the key is read from a pipe or a file, never typed");
    }
    let text = read_key(stdin)?;
    if Key::from_hex(&text).is_err() {
        bail!(
            "the key on standard input is not 64 lower-case hexadecimal characters, or all of them are 0"
        );
    }
    // A key pasted whole into an argument would be written or printed. A part of it, or another
    // key, is not seen.
    let arguments = [
        config.as_os_str().as_bytes(),
        key_file.as_os_str().as_bytes(),
        values.facilitator.as_bytes(),
        values.key_id.as_bytes(),
        values.upstream.as_bytes(),
    ];
    if arguments.iter().any(|a| holds(a, &text)) {
        bail!("an argument holds the key given on standard input; nothing was written");
    }
    let key_file = std::path::absolute(key_file).context("key file")?;
    let given = std::path::absolute(config).context("configuration")?;
    if given == key_file {
        bail!("the configuration and the key file must be two files");
    }
    absent(config, "the configuration")?;
    absent(&key_file, "the key file")?;
    // Each file is used through the path that was checked; the key file's is checked again where
    // it is made.
    let config = &folders::checked(&given).context("configuration")?;
    let key_file = folders::checked(&key_file).context("key file")?;
    // Before any file is made, so nothing that needs no disk can fail after.
    let written = toml::to_string(&Config {
        facilitator: &values.facilitator,
        key_id: &values.key_id,
        upstream: &values.upstream,
        key_file: &key_file,
    })
    .context("configuration")?;

    let mut line = Zeroizing::new(Vec::with_capacity(MAX_INPUT));
    line.extend_from_slice(&text);
    line.push(b'\n');
    secrets::create(&key_file, &line).context("key file")?;
    if let Err(e) = read_back(&key_file).and_then(|()| write_config(config, &written)) {
        let removed = match std::fs::remove_file(&key_file) {
            Ok(()) => "the key file was removed".to_owned(),
            Err(r) => format!("the key file could not be removed: {r}"),
        };
        bail!("{e:#}; {removed}");
    }
    Ok(())
}

/// Whether `argument` holds the key text in any case.
fn holds(argument: &[u8], key: &[u8]) -> bool {
    let lower = argument.to_ascii_lowercase();
    lower.windows(key.len()).any(|w| w == key)
}

/// One line of text that needs no quoting and carries no user name, query or fragment.
fn plain(value: &str) -> bool {
    let visible = |b: u8| b.is_ascii_graphic() && !b"\"'@?#".contains(&b);
    (1..=MAX_VALUE).contains(&value.len()) && value.bytes().all(visible)
}

/// Nothing at the path, not even a link. The message names the file, never its path: a key
/// pasted where the path belongs would be printed.
fn absent(path: &Path, what: &str) -> anyhow::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context(what.to_owned()),
        Ok(_) => bail!("{what} is already there; init overwrites nothing"),
    }
}

/// The key as it came, without one last line feed. Errors say nothing of what was read.
fn read_key(stdin: File) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    let mut text = Zeroizing::new(Vec::with_capacity(MAX_INPUT + 1));
    stdin
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut text)
        .context("standard input")?;
    if text.last() == Some(&b'\n') {
        text.pop();
    }
    Ok(text)
}

/// The file as `serve` will read it.
fn read_back(key_file: &Path) -> anyhow::Result<()> {
    let secret = secrets::load(key_file).context("key file")?;
    Key::from_hex(secret.expose()).context("key file")?;
    Ok(())
}

/// Mode 0600 like the key file: what it names decides where the key goes. Removed if it was made
/// and could not be written whole.
fn write_config(config: &Path, text: &str) -> anyhow::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(config)
        .context("configuration")?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| sync_directory_of(config));
    written.map_err(|e| {
        let _ = std::fs::remove_file(config);
        anyhow::Error::new(e).context("configuration")
    })
}

fn sync_directory_of(path: &Path) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    File::open(parent.unwrap_or(Path::new(".")))?.sync_all()
}
