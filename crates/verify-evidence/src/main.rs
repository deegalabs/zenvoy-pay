//! Checks recorded evidence. It reads, and holds no key that spends.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use bsc_settle::{transaction_id, Payouts};
use clap::error::ErrorKind;
use clap::Parser;
use pay_core::memo;
use pay_core::params::TESTNET;
use pay_core::settlement::PayoutTxId;
use verify_evidence::{check_pair, check_payout, payment, Failure};
use zcash_protocol::TxId;
use zcash_watch::{load_incoming_key, Address, IncomingKey, Lightwalletd};

/// How long one answer of the Zcash server may take. The BSC client has a limit of its own.
const QUESTION_LIMIT: Duration = Duration::from_secs(30);

/// Checks that a Zcash testnet payment and a payout on BSC testnet belong to the same invoice.
///
/// It opens the payment with an incoming viewing key, takes the nonce from its memo, and looks for the
/// payout of the published contract for that nonce, to the address given with `--payee`. The contract's
/// own record of the payout has to agree. On success the last line is `MATCH`. The two amounts are printed and
/// not compared.
///
/// With `--nonce` it checks the payout alone, for a payer who sees the payment in their own wallet. On
/// success the last line is `MATCH payout-only`. Its exit code is 0 too and says nothing about Zcash or about who
/// should have been paid, so a script compares the whole last line.
///
/// What a server says about its chain is its word: that a transaction is in a block, how deep, whether it
/// is final, and what the contract did and holds. No proof of either chain is checked. A match does not
/// show that the payment was the first with that memo, or that it caused the payout.
///
/// The last line of a failure is on standard error, `MISMATCH` or `NOT CHECKED` with a reason, and the exit
/// code is not 0. It uses no wallet and no database, writes no file, and signs nothing.
#[derive(Parser)]
#[command(version, override_usage = USAGE)]
struct Cli {
    /// File with the incoming viewing key of the account, `uivktest1...`. Never a full viewing key.
    #[arg(long, value_name = "PATH", required_unless_present = "nonce")]
    incoming_viewing_key_file: Option<PathBuf>,
    /// The address of the shop. It must be one of this key.
    #[arg(long, value_name = "ZCASH_ADDRESS", required_unless_present = "nonce")]
    shop: Option<String>,
    /// The address that has to be paid on BSC testnet. Take it from the shop, not from the payout.
    #[arg(long, value_name = "BSC_ADDRESS", required_unless_present = "nonce")]
    payee: Option<String>,
    /// Another lightwalletd server than the one of the service: `https://`, a host and a port. Use one
    /// without a key in its URL, since other users of this machine can see the arguments.
    #[arg(long, value_name = "URL")]
    lightwalletd: Option<String>,
    /// Checks the payout for this nonce alone. It takes no option of the Zcash half and no Zcash id.
    #[arg(long, value_name = "NONCE", allow_hyphen_values = true)]
    nonce: Option<String>,
    /// A node of BSC testnet: `https://`, or `http://` with a loopback IP address. The advice on keys in a
    /// URL holds here too.
    #[arg(long, value_name = "URL")]
    bsc_rpc: String,
    /// The Zcash id as explorers show it, without `0x`, and then the BSC hash, with `0x`. With `--nonce`,
    /// the BSC hash alone.
    #[arg(value_name = "TRANSACTION", required = true, num_args = 1..=2)]
    transactions: Vec<String>,
}

const USAGE: &str = "verify-evidence --incoming-viewing-key-file <PATH> --shop <ZCASH_ADDRESS> \
                     --payee <BSC_ADDRESS> --bsc-rpc <URL> <ZCASH_TXID> <BSC_TX_HASH>\n       \
                     verify-evidence --nonce <NONCE> --bsc-rpc <URL> <BSC_TX_HASH>";

impl Cli {
    /// Takes the place of the one of [`Parser`], which shows the argument that it refuses.
    fn parse() -> Result<Self, Failure> {
        Self::try_parse().map_err(|error| match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion if asks_for_a_text() => error.exit(),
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

/// Whether the one argument is the word for the help or the version. Exit code 0 for anything else
/// would look like a check that ended well.
fn asks_for_a_text() -> bool {
    let words = ["-h", "--help", "-V", "--version"];
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    matches!(&args[..], [one] if words.iter().any(|word| one == word))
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

/// An error of ours, named by its argument and never with its value.
fn refused(name: &str, why: impl std::fmt::Display) -> Failure {
    Failure::Arguments(format!("{name}: {why}"))
}

fn run(cli: Result<Cli, Failure>) -> anyhow::Result<()> {
    let cli = cli?;
    let payouts = Payouts::new(&TESTNET.settlement, &cli.bsc_rpc);
    let payouts = payouts.map_err(|e| refused("--bsc-rpc", e))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let out = &mut std::io::stdout();
    match &cli.nonce {
        Some(nonce) => {
            let payout = payout_alone(&cli, nonce)?;
            runtime.block_on(check_payout(nonce, &payouts, payout, out))?;
        }
        None => {
            let pair = Pair::of(&cli)?;
            runtime.block_on(async {
                let url = cli.lightwalletd.as_deref();
                let url = url.unwrap_or(TESTNET.zcash.lightwalletd);
                let server = Lightwalletd::new(url, QUESTION_LIMIT)
                    .map_err(|e| refused("--lightwalletd", e))?;
                let payment = payment(&server, &pair.key, &pair.shop, pair.txid.as_ref()).await?;
                check_pair(&payment, &payouts, pair.payout, &pair.payee, out).await
            })?;
        }
    }
    Ok(())
}

/// What `--nonce` checks. An option of the Zcash half is refused, or a reader could believe that this
/// half was checked too.
fn payout_alone(cli: &Cli, nonce: &str) -> Result<PayoutTxId, Failure> {
    for (name, given) in [
        (
            "--incoming-viewing-key-file",
            cli.incoming_viewing_key_file.is_some(),
        ),
        ("--shop", cli.shop.is_some()),
        ("--payee", cli.payee.is_some()),
        ("--lightwalletd", cli.lightwalletd.is_some()),
    ] {
        if given {
            return Err(refused(
                name,
                "not with `--nonce`, which checks the payout alone",
            ));
        }
    }
    if memo::for_nonce(nonce).is_none() {
        return Err(refused("--nonce", "it is not a nonce of an invoice"));
    }
    match &cli.transactions[..] {
        [payout] => payout_id(payout),
        _ => Err(refused(
            "--nonce",
            "it takes BSC_TX_HASH alone, and checks no Zcash transaction",
        )),
    }
}

fn payout_id(text: &str) -> Result<PayoutTxId, Failure> {
    let form = "`0x` and 64 hexadecimal characters";
    transaction_id(text).ok_or_else(|| refused("BSC_TX_HASH", form))
}

/// The arguments of a pair, read.
struct Pair {
    key: IncomingKey,
    shop: Address,
    payee: bsc_settle::Address,
    txid: TxId,
    payout: PayoutTxId,
}

impl Pair {
    fn of(cli: &Cli) -> Result<Self, Failure> {
        let (Some(file), Some(shop), Some(payee)) =
            (&cli.incoming_viewing_key_file, &cli.shop, &cli.payee)
        else {
            // The library that reads the arguments asks for the three.
            return Err(Failure::Arguments("an option is missing".to_owned()));
        };
        let key = load_incoming_key(file).map_err(|e| refused("--incoming-viewing-key-file", e))?;
        let shop = key
            .position_of(shop)
            .and_then(|position| key.address(position))
            .map_err(|e| refused("--shop", e))?;
        let payee = payee
            .parse::<bsc_settle::Address>()
            .map_err(|e| refused("--payee", e))?;
        let [txid, payout] = &cli.transactions[..] else {
            return Err(refused("BSC_TX_HASH", "it comes after ZCASH_TXID"));
        };
        let txid = TxId::from_hex(txid).map_err(|_| {
            let form = "64 hexadecimal characters, without `0x`, as explorers show them";
            refused("ZCASH_TXID", form)
        })?;
        Ok(Self {
            key,
            shop,
            payee,
            txid,
            payout: payout_id(payout)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_ends_with_a_line_of_one_form() {
        let ours = Failure::OtherPayee.into();
        assert_eq!(ending(&ours), "MISMATCH other-payee");
        let other = Err::<(), _>(std::fmt::Error).context("while starting");
        assert_eq!(
            ending(&other.unwrap_err()),
            "while starting: an error occurred when formatting an argument\nNOT CHECKED program"
        );
    }
}
