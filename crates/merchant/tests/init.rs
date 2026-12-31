//! `merchant init` writes the configuration and the key file, overwrites nothing and prints no key.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A test value, made for this file.
const KEY: &str = "5a1c0ffee0ddba11fee1dead0123456789abcdef0123456789abcdef01234567";
const CANARY: &str = "canary-not-a-key";
/// The longest address `init` takes.
const MAX_VALUE: usize = 256;

struct Files {
    _dir: tempfile::TempDir,
    config: PathBuf,
    key: PathBuf,
}

fn files() -> Files {
    let dir = tempfile::tempdir().unwrap();
    let (config, key) = (dir.path().join("merchant.toml"), dir.path().join("api.key"));
    Files {
        _dir: dir,
        config,
        key,
    }
}

const VALUES: [(&str, &str); 3] = [
    ("--facilitator", "https://facilitator.example"),
    ("--key-id", "shop-1"),
    ("--upstream", "http://127.0.0.1:8080"),
];

/// `init` with these paths, and the values of `VALUES` but where `changed` names another.
fn command_with(config: &Path, key: &Path, changed: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_merchant"));
    cmd.arg("init").arg("--config").arg(config);
    for (flag, value) in VALUES {
        let value = changed
            .iter()
            .find(|(f, _)| *f == flag)
            .map_or(value, |(_, v)| v);
        cmd.args([flag, value]);
    }
    cmd.arg("--key-file")
        .arg(key)
        .env("MERCHANT_KEY", CANARY)
        .env("MERCHANT_API_KEY", CANARY);
    cmd
}

fn command(config: &Path, key: &Path) -> Command {
    command_with(config, key, &[])
}

/// Runs `init` with these bytes on standard input.
fn init(config: &Path, key: &Path, stdin: &[u8]) -> Output {
    run_with(command(config, key), stdin)
}

/// Runs `cmd` with these bytes on standard input. It can refuse its arguments and end before they are
/// written, so a pipe without a reader is no failure here: what it printed and its status say what it did.
fn run_with(mut cmd: Command, stdin: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(error) = child.stdin.take().unwrap().write_all(stdin) {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    }
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const WRONG_KEY_ID: &str = "key-id: the key id is not 1 to 64 of lower-case letters, digits and '-', or starts with '-', or is 64 hexadecimal digits";

/// Fails with this line on standard error and nothing else.
fn refused(out: &Output, line: &str) {
    assert_eq!(text(out), format!("merchant: {line}\n"));
    assert!(out.stdout.is_empty(), "{}", text(out));
    assert!(!out.status.success());
}

/// No part of the key in any spelling a program could print.
fn holds_no_key(text: &str) {
    for form in [KEY.to_owned(), KEY.to_uppercase(), KEY[..16].to_owned()] {
        assert!(!text.contains(&form), "{text}");
    }
    let bytes = hex::decode(KEY).unwrap();
    // The start of a `{:?}` print of the bytes, open at its end.
    let start = format!("{:?}", &bytes[..4]);
    assert!(!text.contains(start.trim_end_matches(']')), "{text}");
}

#[test]
fn the_key_file_is_0600_and_never_printed() {
    for stdin in [format!("{KEY}\n"), KEY.to_owned()] {
        let f = files();
        let out = init(&f.config, &f.key, stdin.as_bytes());
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(out.stdout, b"wrote the configuration and the key file\n");
        assert!(out.stderr.is_empty(), "{}", text(&out));
        let meta = std::fs::symlink_metadata(&f.key).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o7777, 0o600);
        assert_eq!(std::fs::read_to_string(&f.key).unwrap(), format!("{KEY}\n"));

        let written = std::fs::read_to_string(&f.config).unwrap();
        holds_no_key(&written);
        let config: toml::Table = written.parse().unwrap();
        assert_eq!(
            config["facilitator"].as_str(),
            Some("https://facilitator.example")
        );
        assert_eq!(config["key_id"].as_str(), Some("shop-1"));
        assert_eq!(config["upstream"].as_str(), Some("http://127.0.0.1:8080"));
        assert_eq!(config["key_file"].as_str(), f.key.to_str());
        assert_eq!(config.len(), 4, "{written}");
    }
}

#[test]
fn a_key_that_is_not_the_api_format_is_refused_and_not_echoed() {
    let why = "the key on standard input is not 64 lower-case hexadecimal characters, or all of them are 0";
    for stdin in [
        CANARY.to_owned(),
        KEY.to_uppercase(),
        format!("{KEY}\n\n"),
        format!("{KEY} "),
        format!("{KEY}\r\n"),
        "0".repeat(64),
        String::new(),
    ] {
        let f = files();
        let out = init(&f.config, &f.key, stdin.as_bytes());
        refused(&out, why);
        assert!(!f.key.exists() && !f.config.exists());
    }
}

#[test]
fn init_overwrites_nothing() {
    // A file already at either path: both stay as they were, and nothing is made.
    for at_config in [true, false] {
        let f = files();
        let there = if at_config { &f.config } else { &f.key };
        std::fs::write(there, "old").unwrap();
        let out = init(&f.config, &f.key, KEY.as_bytes());
        let what = if at_config {
            "the configuration"
        } else {
            "the key file"
        };
        refused(
            &out,
            &format!("{what} is already there; init overwrites nothing"),
        );
        assert_eq!(std::fs::read_to_string(there).unwrap(), "old");
        let other = if at_config { &f.key } else { &f.config };
        assert!(!other.exists());
    }
    // A link at the key path, to a file that is not there yet.
    let f = files();
    let target = f.key.with_file_name("target");
    std::os::unix::fs::symlink(&target, &f.key).unwrap();
    let out = init(&f.config, &f.key, KEY.as_bytes());
    refused(
        &out,
        "the key file is already there; init overwrites nothing",
    );
    assert!(!target.exists() && !f.config.exists());
    // One path for both.
    let f = files();
    let out = init(&f.config, &f.config, KEY.as_bytes());
    refused(&out, "the configuration and the key file must be two files");
    assert!(!f.config.exists());
    // One file named once relative, once absolute.
    let f = files();
    let mut cmd = command(Path::new("api.key"), &f.key);
    cmd.current_dir(f.key.parent().unwrap());
    let out = run_with_key(cmd);
    refused(&out, "the configuration and the key file must be two files");
    assert!(!f.key.exists());
}

#[test]
fn a_failed_config_write_leaves_no_key_file() {
    use std::os::unix::fs::PermissionsExt;
    // A folder of this user that passes the folder rule, where the write itself is refused.
    let f = files();
    let closed = f.config.with_file_name("closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o500)).unwrap();
    let config = closed.join("merchant.toml");
    let out = init(&config, &f.key, KEY.as_bytes());
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
    let all = text(&out);
    assert!(!out.status.success());
    assert!(
        all.starts_with("merchant: configuration: ") && all.contains("the key file was removed"),
        "{all}"
    );
    holds_no_key(&all);
    assert!(!f.key.exists());
}

#[test]
fn init_refuses_a_terminal_for_the_key() {
    let f = files();
    // `script` runs the command with a terminal on its standard input.
    let run = format!(
        "{} init --config {} --facilitator https://facilitator.example --key-id shop-1 \
         --upstream http://127.0.0.1:8080 --key-file {} </dev/tty",
        env!("CARGO_BIN_EXE_merchant"),
        f.config.display(),
        f.key.display()
    );
    let out = Command::new("script")
        .args(["-qec", &run, "/dev/null"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains(
            "merchant: standard input is a terminal; the key is read from a pipe or a file, never typed"
        ),
        "{all}"
    );
    assert!(!out.status.success());
    assert!(!f.key.exists() && !f.config.exists());
}

#[test]
fn values_that_do_not_fit_one_line_of_text_are_refused() {
    let address =
        "must be 1 to 256 visible ASCII characters, without a space, a quote, '@', '?' or '#'";
    let long_id = "a".repeat(65);
    let long_address = format!("https://{}", "a".repeat(MAX_VALUE + 1 - 8));
    for (flag, value) in [
        ("--key-id", ""),
        ("--key-id", "shop 1"),
        ("--key-id", "shop\n1"),
        ("--key-id", "Shop_1"),
        ("--key-id", "-shop"),
        ("--key-id", &long_id),
        ("--key-id", "shop/1"),
        ("--facilitator", &long_address),
        ("--facilitator", "https://a.example/'x"),
        ("--facilitator", "https://a.example/ x"),
        ("--facilitator", "https://a.example/\x01"),
        ("--facilitator", "https://\u{e9}.example"),
        ("--facilitator", "https://a.example/\"x"),
        ("--facilitator", "https://user:pass@facilitator.example"),
        ("--upstream", "http://127.0.0.1:8080/?token=1"),
        ("--upstream", "http://127.0.0.1:8080/#x"),
        ("--upstream", ""),
    ] {
        let f = files();
        let mut cmd = command_with(&f.config, &f.key, &[(flag, value)]);
        let out = cmd.stdin(Stdio::null()).output().unwrap();
        let line = match flag {
            "--key-id" => WRONG_KEY_ID.to_owned(),
            _ => format!("{} {address}", flag.trim_start_matches("--")),
        };
        refused(&out, &line);
        assert!(!f.key.exists() && !f.config.exists());
    }
}

/// The longest address and the longest key id are taken as they are.
#[test]
fn the_longest_values_are_written() {
    let f = files();
    let address = format!("https://{}", "a".repeat(MAX_VALUE - 8));
    // Not 64 hexadecimal digits, which are a key.
    let id = "z".repeat(64);
    let changed = [("--facilitator", address.as_str()), ("--key-id", &id)];
    let out = run_with_key(command_with(&f.config, &f.key, &changed));
    assert!(out.status.success(), "{}", text(&out));
    let written = std::fs::read_to_string(&f.config).unwrap();
    assert!(
        written.contains(&format!("facilitator = \"{address}\"")),
        "{written}"
    );
    assert!(written.contains(&format!("key_id = \"{id}\"")), "{written}");
}

/// A relative key file is named in the configuration by its absolute path, so `serve` finds it
/// from any folder.
#[test]
fn the_configuration_names_the_key_file_by_its_absolute_path() {
    let f = files();
    let dir = f.config.parent().unwrap().to_owned();
    let mut cmd = command(Path::new("merchant.toml"), Path::new("api.key"));
    cmd.current_dir(&dir);
    let out = run_with_key(cmd);
    assert!(out.status.success(), "{}", text(&out));
    let written = std::fs::read_to_string(&f.config).unwrap();
    let line = format!("key_file = \"{}\"", f.key.canonicalize().unwrap().display());
    assert!(written.lines().any(|l| l == line), "{written}");
}

/// Two spellings of one file: the configuration is never written over the key file.
#[test]
fn a_second_spelling_of_the_key_file_is_not_taken_as_the_configuration() {
    let f = files();
    let dir = f.config.parent().unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    let config = dir.join("sub").join("..").join("api.key");
    let out = run_with_key(command(&config, &f.key));
    refused(
        &out,
        "configuration: File exists (os error 17); the key file was removed",
    );
    holds_no_key(&text(&out));
    assert!(!f.key.exists(), "{}", text(&out));
}

/// `init` with `cmd` and the key on standard input.
fn run_with_key(cmd: Command) -> Output {
    run_with(cmd, KEY.as_bytes())
}

#[test]
fn a_key_pasted_into_an_argument_is_refused_and_not_printed() {
    let in_argument = "an argument holds the key given on standard input; nothing was written";
    let upper = KEY.to_uppercase();
    for (flag, value, line) in [
        ("--key-id", KEY, WRONG_KEY_ID),
        (
            "--facilitator",
            &format!("https://f.example/{KEY}") as &str,
            in_argument,
        ),
        ("--upstream", &upper, in_argument),
    ] {
        let f = files();
        let out = run_with_key(command_with(&f.config, &f.key, &[(flag, value)]));
        refused(&out, line);
        assert!(!f.key.exists() && !f.config.exists());
    }
    // As either path.
    for as_config in [true, false] {
        let f = files();
        let pasted = f.key.with_file_name(KEY);
        let (config, key) = if as_config {
            (&pasted, &f.key)
        } else {
            (&f.config, &pasted)
        };
        let out = run_with_key(command(config, key));
        refused(&out, in_argument);
        assert!(!pasted.exists() && !f.key.exists() && !f.config.exists());
    }
    // As one more argument, alone or after a flag init does not know.
    for extra in [
        vec![KEY],
        vec!["--key", KEY],
        vec![&format!("--key={KEY}") as &str],
    ] {
        let f = files();
        let mut cmd = command(&f.config, &f.key);
        cmd.args(&extra);
        let out = run_with_key(cmd);
        refused(&out, "init takes no other argument; nothing was written");
        assert!(!f.key.exists() && !f.config.exists());
    }
}

/// `merchant` with `before`, then the arguments of a whole `init`.
fn before_init(f: &Files, before: &[&str]) -> Output {
    let init = command(&f.config, &f.key);
    let mut cmd = Command::new(init.get_program());
    cmd.args(before).args(init.get_args());
    cmd.stdin(Stdio::null()).output().unwrap()
}

#[test]
fn a_key_before_init_is_not_printed() {
    let with_value = format!("--key={KEY}");
    for before in [
        vec![KEY],
        vec!["--", KEY],
        vec![&with_value as &str],
        vec!["--key", KEY],
        vec!["help", KEY],
        vec!["help", "init", KEY],
    ] {
        let f = files();
        let out = before_init(&f, &before);
        if before[0].starts_with("--key") {
            assert!(out.stdout.is_empty() && !out.status.success());
            assert!(
                text(&out).starts_with("error: unexpected argument '--key' found"),
                "{before:?}: {}",
                text(&out)
            );
        } else {
            refused(
                &out,
                "the command must be init or serve; nothing was written",
            );
        }
        holds_no_key(&text(&out));
        assert!(!f.key.exists() && !f.config.exists());
    }
}

/// The forms still printed, as the help says: the key made into a flag, or given as the value of
/// `--help` or `--version`. Nothing is written, and a change to how they are refused shows here.
#[test]
fn a_key_made_into_a_flag_or_its_value_is_refused_by_the_parser() {
    let f = files();
    let out = before_init(&f, &[&format!("--{KEY}")]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("error: unexpected argument '--"),
        "{stderr}"
    );
    assert!(!f.key.exists() && !f.config.exists());
    // After a whole `init`.
    let mut cmd = command(&f.config, &f.key);
    cmd.arg(format!("--help={KEY}"));
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("error: unexpected value '"), "{stderr}");
    assert!(!f.key.exists() && !f.config.exists());
}

#[test]
fn the_configuration_is_0600_whatever_the_umask() {
    let f = files();
    let out = run_under("umask 000; exec", &command(&f.config, &f.key));
    assert!(out.status.success(), "{}", text(&out));
    for path in [&f.config, &f.key] {
        let mode = std::fs::metadata(path).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o600, "{}", path.display());
    }
}

#[test]
fn a_closed_standard_output_is_no_failure_once_both_files_are_made() {
    let f = files();
    let mut child = command(&f.config, &f.key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Closed before init reads the key, so its last line meets a pipe with no reader.
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(KEY.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(f.key.exists() && f.config.exists());
}

/// `cmd` run under `prefix` (a shell line that ends by running the command), the key on standard
/// input.
fn run_under(prefix: &str, inner: &Command) -> Output {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &format!("{prefix} \"$0\" \"$@\"")]);
    cmd.arg(inner.get_program()).args(inner.get_args());
    run_with_key(cmd)
}

#[test]
fn a_write_that_fails_part_way_leaves_neither_file() {
    // Files of at most `limit` bytes: the key file (65 bytes) fails at 10, the configuration at 100.
    for limit in [10, 100] {
        let f = files();
        let out = run_under(
            &format!("exec prlimit --fsize={limit} env --ignore-signal=XFSZ"),
            &command(&f.config, &f.key),
        );
        let all = text(&out);
        // The limit must be what failed, not a missing tool.
        let start = if limit == 10 {
            "merchant: key file: "
        } else {
            "merchant: configuration: "
        };
        assert!(all.starts_with(start), "{limit}: {all}");
        assert!(!out.status.success(), "{all}");
        holds_no_key(&all);
        assert!(!f.key.exists() && !f.config.exists(), "{limit}: {all}");
    }
}

#[test]
fn a_key_file_that_does_not_read_back_is_removed() {
    // The owner cannot read a file made under this umask.
    let f = files();
    let out = run_under("umask 0400; exec", &command(&f.config, &f.key));
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("the key file was removed"),
        "{}",
        text(&out)
    );
    assert!(!f.key.exists() && !f.config.exists());
}

#[test]
fn init_stops_reading_after_one_key_and_a_line_feed() {
    let f = files();
    let mut child = command(&f.config, &f.key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // More than a key, and the writer stays open: a reader that waits for the end never ends.
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&[b'a'; 200]).unwrap();
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            child.kill().unwrap();
            panic!("init waited for the end of standard input");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    refused(
        &out,
        "the key on standard input is not 64 lower-case hexadecimal characters, or all of them are 0",
    );
    assert!(!f.key.exists() && !f.config.exists());
}

/// Either file in a folder others may change: refused before anything is written, the folder named.
#[test]
fn a_folder_others_may_change_is_refused_for_either_file() {
    use std::os::unix::fs::PermissionsExt;
    for (open_config, open_key) in [(true, false), (false, true)] {
        let f = files();
        let open = f.config.parent().unwrap().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let config = if open_config {
            open.join("merchant.toml")
        } else {
            f.config.clone()
        };
        let key = if open_key {
            open.join("api.key")
        } else {
            f.key.clone()
        };
        let out = init(&config, &key, format!("{KEY}\n").as_bytes());
        let what = if open_config {
            "configuration"
        } else {
            "key file"
        };
        let text = text(&out);
        assert!(
            text.starts_with(&format!("merchant: {what}: the folder ")),
            "{text}"
        );
        assert!(
            text.ends_with("has mode 0777; others may rename what is in it\n"),
            "{text}"
        );
        assert!(out.stdout.is_empty() && !out.status.success());
        assert!(!config.exists() && !key.exists(), "{text}");
    }
}

/// A configuration folder that does not exist is refused before the key file is made.
#[test]
fn a_link_in_a_folder_others_may_change_is_refused_for_either_file() {
    use std::os::unix::fs::PermissionsExt;
    for which in ["configuration", "key file"] {
        let f = files();
        let dir = f.config.parent().unwrap();
        let (private, shared) = (dir.join("private"), dir.join("shared"));
        std::fs::create_dir(&private).unwrap();
        std::fs::create_dir(&shared).unwrap();
        std::os::unix::fs::symlink(&private, shared.join("link")).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let through = shared.join("link").join("made");
        let (config, key) = match which {
            "configuration" => (&through, &f.key),
            _ => (&f.config, &through),
        };
        let out = run_with_key(command(config, key));
        assert!(!out.status.success(), "{which}: {}", text(&out));
        assert!(text(&out).contains(which), "{}", text(&out));
        assert!(!private.join("made").exists() && !f.key.exists() && !f.config.exists());
    }
}

#[test]
fn a_missing_config_folder_writes_nothing() {
    let f = files();
    let config = f.config.with_file_name("missing").join("merchant.toml");
    let out = init(&config, &f.key, KEY.as_bytes());
    refused(
        &out,
        "configuration: No such file or directory (os error 2)",
    );
    assert!(!f.key.exists());
}
