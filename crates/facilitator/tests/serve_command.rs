//! `facilitator serve` as the operator starts it: what it refuses before it asks or pays anything, and how
//! it ends. Its Zcash servers cannot be reached, so no call is answered here; `serve.rs` has that.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use facilitator::db::FILE;
use pay_core::datadir::DataDir;
use pay_core::params::TESTNET;
use zcash_watch::{Wallet, WALLET_FILE};

mod http;
#[path = "../../bsc-settle/tests/node/mod.rs"]
mod node;
mod world;

use node::{Node, OWNER, SETTLER_KEY};
use world::support::{birthday, key, put, HEIGHT};
use world::{seed, world, World};

/// Held while a test starts a command or holds a directory; `restored_command.rs` says why.
static STARTS: Mutex<()> = Mutex::new(());

const CANARY: &str = "canary-not-a-key";

/// The files of a service that can start, and the node it asks.
struct Host {
    data: tempfile::TempDir,
    files: tempfile::TempDir,
    node: Node,
}

/// What a test gives instead of an option's value.
type Instead<'a> = &'a [(&'a str, &'a str)];

fn host() -> Host {
    let world = world();
    let mut wallet = Wallet::open(&world.dir).unwrap();
    for account in [0, 1] {
        let key = key(seed(account));
        wallet.import(account, &key, &birthday(HEIGHT)).unwrap();
    }
    drop(wallet);
    let World { tmp: data, .. } = world;
    let node = Node::start();
    node.set(|state| state.token = hex::encode(TESTNET.settlement.token.unwrap()));
    let files = tempfile::tempdir().unwrap();
    let at = |name: &str| files.path().join(name);
    std::fs::create_dir(at("keys")).unwrap();
    std::fs::set_permissions(at("keys"), std::fs::Permissions::from_mode(0o700)).unwrap();
    for n in 1..=3 {
        let path = at("keys").join(format!("shop-{n}"));
        put(&path, http::key(n).as_bytes(), 0o600);
    }
    put(&at("settler"), SETTLER_KEY.as_bytes(), 0o600);
    let url = [node.url().expose(), b"/", CANARY.as_bytes()].concat();
    put(&at("bsc"), &url, 0o600);
    // No program listens at either.
    for (name, port) in [("first", 1), ("second", 2)] {
        let url = format!("https://127.0.0.1:{port}/{CANARY}");
        put(&at(name), url.as_bytes(), 0o600);
    }
    Host { data, files, node }
}

impl Host {
    fn file(&self, name: &str) -> PathBuf {
        self.files.path().join(name)
    }

    fn command(&self, instead: Instead<'_>) -> Command {
        let data = self.data.path().to_owned();
        let mut options = vec![
            ("--data-dir", data),
            ("--merchant-keys-dir", self.file("keys")),
            ("--settler-key-file", self.file("settler")),
            ("--bsc-rpc-url-file", self.file("bsc")),
            ("--lightwalletd-url-file", self.file("first")),
            ("--second-lightwalletd-url-file", self.file("second")),
            ("--listen", "127.0.0.1:0".into()),
        ];
        for (name, value) in instead {
            let option = options.iter_mut().find(|(option, _)| option == name);
            option.unwrap().1 = value.into();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command.arg("serve");
        for (name, value) in options {
            command.arg(name).arg(value);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn output(&self, instead: Instead<'_>) -> Output {
        self.command(instead).output().unwrap()
    }

    /// The service does not start, and this is all it prints.
    #[track_caller]
    fn refuses(&self, instead: Instead<'_>, line: &str) {
        let out = self.output(instead);
        assert_eq!(text(&out), format!("facilitator: {line}\n"));
        assert!(!out.status.success());
    }
}

fn text(out: &Output) -> String {
    let (one, two) = (&out.stdout, &out.stderr);
    format!(
        "{}{}",
        String::from_utf8_lossy(one),
        String::from_utf8_lossy(two)
    )
}

/// A service that runs. It does not outlive its test.
struct Started {
    child: Child,
    lines: BufReader<ChildStderr>,
    log: String,
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Started {
    fn new(host: &Host, instead: Instead<'_>) -> Self {
        let mut child = host.command(instead).spawn().unwrap();
        let lines = BufReader::new(child.stderr.take().unwrap());
        let log = String::new();
        Self { child, lines, log }
    }

    /// Reads the log until a line has this in it.
    fn until(&mut self, part: &str) {
        let mut line = String::new();
        while !line.contains(part) {
            line.clear();
            let read = self.lines.read_line(&mut line).unwrap();
            assert!(read > 0, "it ended: {}", self.log);
            self.log.push_str(&line);
        }
    }

    /// Ends without a failure in a few seconds, and never printed an address.
    fn ends_well(&mut self) {
        let end = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < end, "it does not end");
            std::thread::sleep(Duration::from_millis(20));
        };
        self.lines.read_to_string(&mut self.log).unwrap();
        assert!(status.success(), "{}", self.log);
        let mut printed = String::new();
        let mut out = self.child.stdout.take().unwrap();
        out.read_to_string(&mut printed).unwrap();
        assert_eq!(printed, "");
    }

    fn signal(&self, name: &str) {
        let id = self.child.id().to_string();
        let done = Command::new("kill").args([name, &id]).status().unwrap();
        assert!(done.success());
    }
}

/// The wallet cannot be at the tip, so no call is answered: the address is not printed.
#[test]
fn a_signal_ends_the_service_well_before_the_first_good_turn() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    for name in ["-TERM", "-INT"] {
        let host = host();
        let mut service = Started::new(&host, &[]);
        // The service listens for the signals before its first turn.
        service.until("WARN a turn of the watcher was not good");
        // The directory is the one of this service for as long as it runs.
        host.refuses(
            &[],
            "the data directory is in use by another process or command",
        );
        service.signal(name);
        service.ends_well();
        let log = &service.log;
        assert!(!log.contains(CANARY) && !log.contains("127.0.0.1"), "{log}");
        DataDir::open(host.data.path()).unwrap();
    }
}

/// The node takes the call and gives no answer, which the service would wait 20 seconds for.
#[test]
fn a_signal_ends_a_service_that_still_starts() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let host = host();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let file = host.file("silent");
    put(&file, url.as_bytes(), 0o600);
    let option = ("--bsc-rpc-url-file", file.to_str().unwrap());
    let mut service = Started::new(&host, &[option]);
    let _asked = silent.accept().unwrap();
    service.signal("-TERM");
    service.ends_well();
    let line = "INFO the service was stopped before it began\n";
    assert!(service.log.ends_with(line), "{}", service.log);
    DataDir::open(host.data.path()).unwrap();
}

/// Each of these is refused by the parser, before the command could look at it.
#[test]
fn a_word_that_the_parser_refuses_is_not_shown() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let (help, flag) = (format!("--help={CANARY}"), format!("--{CANARY}"));
    let version = format!("--version={CANARY}");
    for words in [
        vec![help.as_str()],
        vec![version.as_str()],
        vec![flag.as_str()],
        vec!["serve", help.as_str()],
        vec!["check", help.as_str()],
        vec!["merchant", "register", help.as_str()],
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        let out = command.args(&words).output().unwrap();
        let line = "error: an argument is wrong. It is not shown, since it may be a pasted \
            key: see `facilitator --help`\n";
        assert_eq!(text(&out), line, "{words:?}");
        assert_eq!(out.status.code(), Some(2));
    }
    // What is asked for, and what is missing, is still said.
    for (words, part, code) in [
        (vec!["serve", "--help"], "[default: 127.0.0.1:8403]", 0),
        (vec!["--version"], "facilitator ", 0),
        (vec!["check"], "--settler-key-file <PATH>", 2),
        (vec![], "Usage: facilitator <COMMAND>", 2),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        let out = command.args(&words).output().unwrap();
        assert!(text(&out).contains(part), "{}", text(&out));
        assert_eq!(out.status.code(), Some(code), "{words:?}");
    }
}

#[test]
fn a_service_without_its_wallet_or_its_database_does_not_start() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let host = host();
    for (file, line) in [
        (
            WALLET_FILE,
            "the wallet does not have the two accounts of the service: run `facilitator \
            import-accounts` first",
        ),
        (FILE, "no database was found in the data directory"),
    ] {
        for entry in std::fs::read_dir(host.data.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name().to_string_lossy().starts_with(file) {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
        host.refuses(&[], line);
        assert!(!host.data.path().join(file).exists());
    }
    assert!(host.node.state().requests.is_empty());
}

#[test]
fn a_service_with_a_wrong_option_does_not_start() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let host = host();
    let first = host.file("first");
    host.refuses(
        &[("--second-lightwalletd-url-file", first.to_str().unwrap())],
        "lightwalletd: the second Zcash source is the same server as the first one: one server \
        cannot confirm itself",
    );
    let readable = host.file("readable");
    put(&readable, SETTLER_KEY.as_bytes(), 0o644);
    host.refuses(
        &[("--settler-key-file", readable.to_str().unwrap())],
        "settler key: the secret file has mode 0644; it must be 0600 or stricter",
    );
    let line = "--listen is not an IP address with a port";
    for listen in [CANARY, "127.0.0.1", "localhost:80"] {
        host.refuses(&[("--listen", listen)], line);
    }
    let line = "0.0.0.0:0 is not an address of this machine alone";
    host.refuses(&[("--listen", "0.0.0.0:0")], line);
    assert!(host.node.state().requests.is_empty());
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken: (SocketAddr, _) = (taken.local_addr().unwrap(), taken);
    let out = host.output(&[("--listen", &taken.0.to_string())]);
    assert!(text(&out).starts_with("facilitator: cannot listen: "));
    assert!(!out.status.success());

    let mut command = host.command(&[]);
    let out = command.arg(CANARY).output().unwrap();
    let line = "facilitator: serve takes no other argument; the service did not start\n";
    assert_eq!(text(&out), line);
}

/// One who holds the key of the owner could add payees and take the float.
#[test]
fn a_service_with_another_chain_or_the_key_of_the_owner_does_not_start() {
    let _alone = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let host = host();
    type Change = fn(&mut node::State);
    let changes: [(Change, &str); 3] = [
        (
            |state| state.chain_id = 56,
            "the node is on chain 56, not on chain 97",
        ),
        (
            |state| state.owner = node::SETTLER.to_owned(),
            "the settler key is the key of the contract's owner, ",
        ),
        (
            |state| state.settler = OWNER.to_owned(),
            "the settler key is for ",
        ),
    ];
    for (change, line) in changes {
        let before = host.node.state();
        host.node.set(change);
        let out = host.output(&[]);
        let text = text(&out);
        assert!(!out.status.success());
        let line = format!("facilitator: settlement: {line}");
        assert!(text.starts_with(&line), "{text}");
        assert!(!text.contains(CANARY) && !text.contains(SETTLER_KEY));
        assert!(host.node.state().sent().is_empty());
        host.node.set(|state| *state = before);
    }
}
