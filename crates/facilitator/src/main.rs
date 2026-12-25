use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use bsc_settle::BscSettlement;
use clap::{Parser, Subcommand};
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
    }
    Ok(())
}
