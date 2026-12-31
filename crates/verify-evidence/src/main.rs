//! Checks recorded evidence. It reads, and holds no key that spends.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::error::ErrorKind;
use clap::Parser;
use pay_core::params::TESTNET;
use verify_evidence::{check, Failure};
use zcash_protocol::TxId;
use zcash_watch::{load_incoming_key, Lightwalletd};

/// How long one answer of a server may take.
const QUESTION_LIMIT: Duration = Duration::from_secs(30);

/// Shows what a Zcash testnet transaction pays to a shop address, and for which nonce.
///
/// It opens the outputs with an incoming viewing key, computes the transaction id itself, and prints
/// the block, the value, the address and the nonce. That the transaction is in a block of the test
/// network, and how deep, is the word of the server: the proofs of the transaction are not checked.
/// Whether the value is enough, or an invoice with this nonce was issued, is not checked either.
///
/// It does not check the payout on BSC testnet yet, so it never says that a payment and a payout belong
/// together: when it finds a payment it ends with `NOT CHECKED bsc-side`.
///
/// The last line of a failure is on standard error: `MISMATCH` or `NOT CHECKED`, with a reason. It
/// uses no wallet and no database, writes no file, and signs nothing.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// File with the incoming viewing key of the account, `uivktest1...`. Never a full viewing key.
    #[arg(long, value_name = "PATH")]
    incoming_viewing_key_file: PathBuf,
    /// The address of the shop. It must be one of this key.
    #[arg(long, value_name = "ZCASH_ADDRESS")]
    shop: String,
    /// Another lightwalletd server than the one of the service: `https://`, a host and a port. Use one
    /// without a key in its URL, since other users of this machine can see the arguments.
    #[arg(long, value_name = "URL")]
    lightwalletd: Option<String>,
    /// The id of the transaction, as explorers show it.
    #[arg(value_name = "ZCASH_TXID")]
    txid: String,
}

impl Cli {
    /// Takes the place of the one of [`Parser`], which shows the argument that it refuses.
    fn parse() -> Result<Self, Failure> {
        Self::try_parse().map_err(|error| match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => error.exit(),
            // The names of what is missing.
            ErrorKind::MissingRequiredArgument => {
                Failure::Arguments(error.to_string().trim_end().to_owned())
            }
            _ => Failure::Arguments(
                "an argument is wrong. It is not shown, since it may be a pasted key: see \
                 `verify-evidence --help`"
                    .to_owned(),
            ),
        })
    }
}

// The lines a user reads when it fails.
#[allow(clippy::print_stderr)]
fn main() -> ExitCode {
    let tls = pay_core::tls::install_tls_provider();
    match tls.context("TLS provider").and_then(|()| run(Cli::parse())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", ending(&e));
            ExitCode::FAILURE
        }
    }
}

/// The text of a failure. Its last line has the same form for every one of them.
fn ending(error: &anyhow::Error) -> String {
    match error.downcast_ref::<Failure>() {
        Some(failure) => failure.to_string(),
        None => Failure::Program(format!("{error:#}")).to_string(),
    }
}

fn run(cli: Result<Cli, Failure>) -> anyhow::Result<()> {
    let cli = cli?;
    // An error of ours, named by its argument and never with its value.
    let refused =
        |name: &str, why: &dyn std::fmt::Display| Failure::Arguments(format!("{name}: {why}"));
    let key = load_incoming_key(&cli.incoming_viewing_key_file)
        .map_err(|e| refused("--incoming-viewing-key-file", &e))?;
    let shop = key
        .position_of(&cli.shop)
        .and_then(|position| key.address(position))
        .map_err(|e| refused("--shop", &e))?;
    let txid = TxId::from_hex(&cli.txid).map_err(|_| {
        let form = "64 hexadecimal characters, without `0x`, as explorers show them";
        refused("ZCASH_TXID", &form)
    })?;
    let url = cli.lightwalletd.as_deref();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let server = Lightwalletd::new(url.unwrap_or(TESTNET.zcash.lightwalletd), QUESTION_LIMIT)
            .map_err(|e| refused("--lightwalletd", &e))?;
        Ok(check(&server, &key, &shop, txid.as_ref(), &mut std::io::stdout()).await?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_ends_with_a_line_of_one_form() {
        let ours = Failure::BscSide.into();
        assert_eq!(ending(&ours), "NOT CHECKED bsc-side");
        let other = Err::<(), _>(std::fmt::Error).context("while starting");
        assert_eq!(
            ending(&other.unwrap_err()),
            "while starting: an error occurred when formatting an argument\nNOT CHECKED program"
        );
    }
}
