use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bsc_settle::BscSettlement;
use clap::{Parser, Subcommand};
use facilitator::accounts::{self, Accounts, Checks};
use facilitator::db::Restored;
use facilitator::restore;
use facilitator::sync::QUESTION_LIMIT;
use pay_core::params::TESTNET;
use pay_core::secrets;
use pay_core::settlement::Settlement;
use zcash_watch::Lightwalletd;

/// Zenvoy Pay facilitator (testnets only).
///
/// No key and no URL is an argument: each is in a file. A word in the wrong place is refused without
/// being printed. A flag in the place of the command, and a value given to `--help` or `--version`,
/// are printed in the error: never give a key as a flag or as the value of one.
#[derive(Parser)]
#[command(version, disable_help_subcommand = true)]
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
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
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
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Puts the viewing keys that `bootstrap keys` made into the wallet of the service.
    ///
    /// Nothing is written unless both keys give the check addresses that `bootstrap keys` printed.
    /// Bring the two addresses another way than the folder. An account that is there already with the
    /// same key and birthday is left as it is, so a run that stopped can be repeated. Delete the folder
    /// from this machine afterwards. Prints no key.
    ImportAccounts {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// The folder of viewing keys, mode 0700, with its three files and nothing else.
        #[arg(long, value_name = "PATH")]
        keys_from: PathBuf,
        /// File with the https URL of the lightwalletd server, mode 0600: it can hold a key.
        #[arg(long, value_name = "PATH")]
        lightwalletd_url_file: PathBuf,
        /// The hosted check address, as `bootstrap keys` printed it.
        #[arg(long, value_name = "ADDRESS")]
        hosted_check: OsString,
        /// The evidence check address, as `bootstrap keys` printed it.
        #[arg(long, value_name = "ADDRESS")]
        evidence_check: OsString,
        /// The birthday that was given to `bootstrap keys`, from the same note as the addresses.
        #[arg(long, value_name = "HEIGHT")]
        birthday_check: OsString,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Any other word in the place of the command, refused without being printed.
    #[command(external_subcommand)]
    Other(Vec<OsString>),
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
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("check takes no other argument");
            }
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
        Command::Restored { data_dir, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("restored takes no other argument; no invoice was refused");
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            let now_ms = i64::try_from(now.context("clock")?.as_millis()).context("clock")?;
            // The text of this error ends with that of its cause, so the cause is not added again.
            let restored = restore::run(&data_dir, now_ms)
                .map_err(|e| anyhow::anyhow!("no invoice was refused: {e}"))?;
            print_list(&restored, &mut io::stdout().lock()).context(
                "the invoices are refused, but the list was not printed to its end: run the \
                command again before the service starts, and it prints the whole list",
            )?;
        }
        Command::ImportAccounts {
            data_dir,
            keys_from,
            lightwalletd_url_file,
            hosted_check,
            evidence_check,
            birthday_check,
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("import-accounts takes no other argument; nothing was written");
            }
            let checks = Checks {
                hosted: hosted_check,
                evidence: evidence_check,
                birthday: birthday_check,
            };
            let accounts = Accounts::read(&keys_from, &checks)?;
            let url = secrets::load(&lightwalletd_url_file).context("lightwalletd URL")?;
            let url = std::str::from_utf8(url.expose())
                .ok()
                .context("the lightwalletd URL is not text")?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let imported = runtime.block_on(async {
                let server = Lightwalletd::new(url, QUESTION_LIMIT)?;
                accounts::import(&data_dir, &accounts, &server).await
            })?;
            // The accounts are in the wallet: a closed standard output is no failure.
            let _ = writeln!(
                io::stdout(),
                "accounts imported by this run: {}; both accounts are in the wallet with the \
                birthday {}. Delete the folder of viewing keys from this machine now",
                imported.len(),
                accounts.birthday()
            );
        }
        Command::Other(words) => {
            // Dropped unread: it may be a pasted key.
            drop(words);
            anyhow::bail!("the command must be check, restored or import-accounts");
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    fn options(command: &clap::Command, all: &mut Vec<String>) {
        for option in command.get_arguments() {
            all.push(format!("{} {}", command.get_name(), option.get_id()));
        }
        for below in command.get_subcommands() {
            options(below, all);
        }
    }

    /// Every option of the service, the hidden ones and those without a name too. A new one is added
    /// here after a look at what it asks for: never a seed and never the key of a shop's owner.
    #[test]
    fn no_option_of_the_service_asks_for_a_seed() {
        let mut all = Vec::new();
        options(&Cli::command(), &mut all);
        let expected = [
            "check settler_key_file",
            "check bsc_rpc_url_file",
            "check rest",
            "restored data_dir",
            "restored rest",
            "import-accounts data_dir",
            "import-accounts keys_from",
            "import-accounts lightwalletd_url_file",
            "import-accounts hosted_check",
            "import-accounts evidence_check",
            "import-accounts birthday_check",
            "import-accounts rest",
        ];
        assert_eq!(all, expected);
    }
}
