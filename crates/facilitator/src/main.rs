use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bsc_settle::BscSettlement;
use clap::{Parser, Subcommand};
use facilitator::clock_reset::{self, ClockReset};
use facilitator::db::Restored;
use facilitator::restore;
use pay_core::params::TESTNET;
use pay_core::secrets;
use pay_core::settlement::Settlement;

/// Zenvoy Pay facilitator (testnets only).
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Checks the files, the BSC node, the settler key, the contract and its token, then exits. Prints no secret.
    Check {
        /// File with the settler key, mode 0600.
        #[arg(long, value_name = "PATH")]
        settler_key_file: PathBuf,
        /// File with the URL of the BSC node, mode 0600: a provider's URL often holds a key.
        #[arg(long, value_name = "PATH")]
        bsc_rpc_url_file: PathBuf,
    },
    /// Run it only after a restore of the database: it refuses every invoice that was not served yet.
    ///
    /// The restored file does not hold what was served after the backup, so none of its unserved
    /// invoices is served from now on. This cannot be taken back, and there is no preview: check the
    /// path first. Prints how many invoices the database holds; then, for each one that is refused, its
    /// row, the row of its merchant and its state; then how many this run refused and how many are
    /// refused in all. Run again before the service starts, it prints the same list.
    ///
    /// Run it after every new restore. If the service started on a restored file before this command
    /// ran, stop it and run the command: it also refuses the invoices issued since, and that is the
    /// lesser loss. Otherwise do not run it again once the service has started.
    Restored {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
    },
    /// Run it only after the clock was ahead and was set right: it lets the service accept calls again.
    ///
    /// While the clock is behind the latest time at which a call was accepted, no call is accepted. This
    /// sets that time back to 0. The calls that were accepted before would then be good again, so first
    /// give every merchant a new key, one that nobody ever used. When a call was accepted under one of the
    /// keys, the time stays and those keys are named. It knows only the calls that the database holds a key
    /// of: a key that was used elsewhere, or for no accepted call, is taken for a new one. The service does
    /// not start again with a key that a call was accepted under before this.
    ///
    /// Prints the time from before, how many keys were checked and, for each merchant with invoices
    /// that were issued later than now, its row, their number and the time of the last one. Those
    /// invoices are not changed, and each counts for the daily limit of its merchant until a day after
    /// its time. Run again, it changes nothing and prints the list again.
    ClockReset {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// The directory with the new key of every merchant, mode 0700.
        #[arg(long, value_name = "PATH")]
        merchant_keys_dir: PathBuf,
    },
}

// The one line a user reads when it fails.
#[allow(clippy::print_stderr)]
fn main() -> ExitCode {
    let tls = pay_core::tls::install_tls_provider();
    match tls.context("TLS provider").and_then(|()| run(Cli::parse())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("facilitator: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Check {
            settler_key_file,
            bsc_rpc_url_file,
        } => {
            let key = secrets::load(&settler_key_file).context("settler key")?;
            let url = secrets::load(&bsc_rpc_url_file).context("BSC node URL")?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let connecting = BscSettlement::connect(&TESTNET.settlement, &url, &key);
            let settlement = runtime.block_on(connecting).context("settlement")?;
            // What the command was asked for.
            #[allow(clippy::print_stdout)]
            {
                println!("settlement through {}: ok", settlement.deployment());
            }
        }
        Command::Restored { data_dir } => {
            // The text of this error ends with that of its cause, so the cause is not added again.
            let restored = restore::run(&data_dir, now_ms()?)
                .map_err(|e| anyhow::anyhow!("no invoice was refused: {e}"))?;
            print_list(&restored, &mut io::stdout().lock()).context(
                "the invoices are refused, but the list was not printed to its end: run the \
                command again before the service starts, and it prints the whole list",
            )?;
        }
        Command::ClockReset {
            data_dir,
            merchant_keys_dir,
        } => {
            // As above.
            let reset = clock_reset::run(&data_dir, &merchant_keys_dir, now_ms()?)
                .map_err(|e| anyhow::anyhow!("nothing was reset: {e}"))?;
            print_reset(&reset, &mut io::stdout().lock()).context(
                "the time of the last accepted call is 0 now, but the list was not printed to its \
                end: run the command again before the service starts, and it prints the whole list",
            )?;
        }
    }
    Ok(())
}

fn now_ms() -> anyhow::Result<i64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    i64::try_from(now.context("clock")?.as_millis()).context("clock")
}

fn print_reset(reset: &ClockReset, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "accepted time before: {}", reset.accepted_ms)?;
    writeln!(out, "keys checked: {}", reset.keys)?;
    for later in &reset.later {
        writeln!(
            out,
            "merchant {}: {} invoices issued after now, the latest at {}",
            later.merchant_row, later.invoices, later.latest_ms
        )?;
    }
    out.flush()
}

fn print_list(restored: &Restored, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "invoices in the database: {}", restored.invoices)?;
    for invoice in &restored.refused {
        let (row, merchant) = (invoice.row, invoice.merchant_row);
        writeln!(
            out,
            "invoice {row} of merchant {merchant}: {}",
            invoice.state
        )?;
    }
    writeln!(
        out,
        "invoices refused by this run: {}",
        restored.refused_now
    )?;
    writeln!(out, "invoices refused in all: {}", restored.refused.len())?;
    out.flush()
}
