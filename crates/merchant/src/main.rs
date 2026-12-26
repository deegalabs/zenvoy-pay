//! Merchant command line. `init` writes the configuration and the key file; `serve` is the reverse
//! proxy in front of the merchant's server.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};

mod init;
mod serve;

/// Zenvoy Pay merchant (testnets only).
///
/// The API key is never an argument. A word in the place of the command is refused without being
/// printed. A flag the command line does not know, and a value given to `--help` or `--version`,
/// are printed in the error: never give the key as a flag or as the value of one.
#[derive(Parser)]
#[command(version, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Writes the configuration and the API key file, then exits. The key comes on standard input,
    /// never as an argument; nothing is overwritten and the key read there is never printed. A value
    /// given to `--help` is printed in the error: never give the key as one.
    Init {
        /// The configuration file to make. It holds no secret.
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
        /// The facilitator's address.
        #[arg(long, value_name = "URL")]
        facilitator: String,
        /// The id the facilitator gave with the key.
        #[arg(long, value_name = "ID")]
        key_id: String,
        /// The shop's server, which only the proxy may reach.
        #[arg(long, value_name = "URL")]
        upstream: String,
        /// The key file to make, mode 0600. The folders above it, and above the configuration,
        /// must belong to root or to this user, and no one else may change what is in them.
        #[arg(long, value_name = "PATH")]
        key_file: PathBuf,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Serves the priced routes of the configuration until stopped. It speaks plain HTTP: put what
    /// ends TLS in front of it.
    Serve {
        /// The configuration file.
        #[arg(long, value_name = "PATH")]
        config: PathBuf,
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
            eprintln!("merchant: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Init {
            config,
            facilitator,
            key_id,
            upstream,
            key_file,
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("init takes no other argument; nothing was written");
            }
            let values = init::Values {
                facilitator,
                key_id,
                upstream,
            };
            init::run(&config, &key_file, &values)?;
            // The files are made: a closed standard output is no failure.
            let _ = writeln!(
                std::io::stdout(),
                "wrote the configuration and the key file"
            );
        }
        Command::Serve { config, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("serve takes no other argument");
            }
            serve::run(&config)?;
        }
        Command::Other(words) => {
            // Dropped unread: it may be a pasted key.
            drop(words);
            anyhow::bail!("the command must be init or serve; nothing was written");
        }
    }
    Ok(())
}
