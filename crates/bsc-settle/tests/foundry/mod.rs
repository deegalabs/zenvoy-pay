//! A local anvil and the Foundry tools against it.

// Each test binary uses a part of this file.
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use super::node::OWNER;

const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts");

pub struct Anvil {
    process: Child,
    pub url: String,
}

impl Drop for Anvil {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Anvil {
    pub fn start() -> Self {
        let mut process = Command::new("anvil")
            // The final block is two behind the newest one.
            .args(["--port", "0", "--slots-in-an-epoch", "1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("anvil: {e}"));
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let address = lines.find_map(|line| {
            let line = line.unwrap();
            line.strip_prefix("Listening on ").map(str::to_owned)
        });
        // Keeps the pipe open: anvil writes a line for each request.
        std::thread::spawn(move || lines.for_each(drop));
        let url = format!("http://{}", address.unwrap());
        Self { process, url }
    }

    /// Every block up to the present one is final after this.
    pub fn finalize(&self) {
        self.run("cast", &["rpc", "anvil_mine", "0x2"]);
    }

    /// Runs a Foundry tool against this node and returns what it prints.
    pub fn run(&self, tool: &str, args: &[&str]) -> String {
        let out = Command::new(tool)
            .args(args)
            .env("ETH_RPC_URL", &self.url)
            .current_dir(CONTRACTS)
            .output()
            .unwrap_or_else(|e| panic!("{tool}: {e}"));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{tool} {args:?}: {error}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Deploys as the owner, whose account anvil has unlocked.
    pub fn deploy(&self, contract: &str, args: &[&str]) -> String {
        let target = format!("src/{contract}.sol:{contract}");
        let mut all = vec!["create", &target, "--broadcast", "--json"];
        all.extend(["--unlocked", "--from", OWNER, "--constructor-args"]);
        all.extend(args);
        let out = self.run("forge", &all);
        let json = &out[out.find('{').unwrap()..];
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        json["deployedTo"].as_str().unwrap().to_owned()
    }

    pub fn send(&self, contract: &str, call: &[&str]) {
        let mut all = vec!["send", "--unlocked", "--from", OWNER, contract];
        all.extend(call);
        self.run("cast", &all);
    }
}
