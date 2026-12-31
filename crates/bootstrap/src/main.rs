//! The operator's tool. It makes the seed and the viewing keys on the operator's own machine, and
//! only the folder of viewing keys goes to the service. It uses no network.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use pay_core::key_folder;
use rand::rngs::SysRng;

mod keys;
mod seed;

/// Makes the seed and the viewing keys of the service (testnets only). Run it on the operator's
/// machine, never on the machine of the service.
///
/// The seed is never an argument. A word in the place of the command is refused without being
/// printed. A flag the command line does not know, and a value given to `--help` or `--version`,
/// are printed in the error: never give the seed as a flag or as the value of one.
#[derive(Parser)]
#[command(version, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Makes a new seed and writes it to a new file, mode 0600. The seed is never printed.
    Seed {
        /// The seed file to make: 64 hexadecimal characters. The folders above it must belong to
        /// root or to this user, and no one else may change what is in them.
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// Anything else, refused without being printed: it may be a pasted seed.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Makes the folder of viewing keys from the seed, and prints one check address for each
    /// account. The same seed always gives the same two addresses: run it on a backup to prove the
    /// backup.
    Keys {
        /// The seed file, which only this user may read.
        #[arg(long, value_name = "PATH")]
        seed_file: PathBuf,
        /// The testnet height to scan from. Below the first payment; payments under it are never
        /// seen.
        // Text, so that a value that is no height is refused without being printed.
        #[arg(long, value_name = "HEIGHT")]
        birthday: OsString,
        /// The folder to make, mode 0700. It is what goes to the service.
        #[arg(long, value_name = "PATH")]
        out_dir: PathBuf,
        /// A new file, mode 0600, for the incoming viewing key of the evidence account. That key opens
        /// every payment to the account and shows nothing that it sends. Not in the folder of
        /// `--out-dir`: it does not go to the service.
        #[arg(long, value_name = "PATH")]
        evidence_incoming_viewing_key: Option<PathBuf>,
        /// Anything else, refused without being printed: it may be a pasted seed.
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
            eprintln!("bootstrap: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Refuses a path whose last part could be a seed, without printing it.
fn no_seed_in<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> anyhow::Result<()> {
    if paths.into_iter().any(|path| seed::is_pasted(path)) {
        anyhow::bail!(
            "the last part of a path must not be 64 hexadecimal characters; nothing was written"
        );
    }
    Ok(())
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Seed { seed_file, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("seed takes no other argument; nothing was written");
            }
            no_seed_in([&seed_file])?;
            seed::create(&seed_file, &mut SysRng)?;
            // The file is made: a closed standard output is no failure.
            let _ = writeln!(
                std::io::stdout(),
                "wrote the seed file; keep a copy of it away from this machine, and never put it on \
                 the machine of the service"
            );
        }
        Command::Keys {
            seed_file,
            birthday,
            out_dir,
            evidence_incoming_viewing_key: incoming,
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("keys takes no other argument; nothing was written");
            }
            let birthday = key_folder::birthday(birthday.as_encoded_bytes())
                .context("--birthday must be a block height above 0; nothing was written")?;
            no_seed_in([&seed_file, &out_dir].into_iter().chain(&incoming))?;
            let seed = seed::load(&seed_file)?;
            let checks = keys::create(&out_dir, &seed, birthday, incoming.as_deref())?;
            let note = match incoming {
                Some(_) => {
                    "\nwrote the incoming viewing key of the evidence account to its own file; it opens \
                     every payment to that account, from the first one on, so keep the file private until \
                     the key is published on purpose"
                }
                None => "",
            };
            // Without these two lines the folder cannot be checked, so here a failed write is an error.
            // An output that was closed before the start gives none; the command with other paths prints them
            // again.
            writeln!(
                std::io::stdout(),
                "hosted check address: {}\nevidence check address: {}\nwrote the folder of viewing \
                 keys; take that folder alone to the service, never the seed file or a folder that \
                 holds it, and take the two addresses and the birthday another way{note}",
                checks.hosted,
                checks.evidence
            )
            .context("the files were made, but the check addresses could not be printed")?;
        }
        Command::Other(words) => {
            // Dropped unread: it may be a pasted seed.
            drop(words);
            anyhow::bail!("the command must be seed or keys; nothing was written");
        }
    }
    Ok(())
}
