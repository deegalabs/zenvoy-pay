mod log;

use std::ffi::{OsStr, OsString};
use std::future::{poll_fn, Future};
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::pin;
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::Arc;
use std::task::Poll;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use bsc_settle::BscSettlement;
use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use facilitator::accounts::{self, Accounts, Checks};
use facilitator::api::{Keys, ServerError, Timing};
use facilitator::clock_reset::{self, ClockReset};
use facilitator::db::{Refused, Restored};
use facilitator::lookup::{self, Found};
use facilitator::payout::Sources;
use facilitator::registration::{self, NewShop, Place, Registered};
use facilitator::restore;
use facilitator::serve::{self, Service};
use facilitator::sync::QUESTION_LIMIT;
use pay_core::invoice::State;
use pay_core::key_folder::EVIDENCE_ACCOUNT;
use pay_core::params::TESTNET;
use pay_core::secrets;
use pay_core::settlement::Settlement;
use rand::rngs::SysRng;
use tokio::signal::unix::{signal, SignalKind};
use zcash_watch::Lightwalletd;

/// Zenvoy Pay facilitator (testnets only).
///
/// No key and no URL is an argument: each is in a file. A word in the wrong place is refused without
/// being printed, and so is a flag that does not exist or a value where none belongs.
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
    /// Runs the service: it watches for payments, answers the merchants and pays them.
    ///
    /// Run `import-accounts` and `merchant register` first, and `restored` after a restore. It makes no
    /// database and no wallet, and does not start when the wallet is not the one that the database
    /// followed. It answers no call before the wallet is at the chain tip, and then prints the address it
    /// listens at. The log goes to standard error. SIGTERM or SIGINT stops it: it ends what is under way
    /// first, which can take some minutes.
    ///
    /// Never run a second one with the same settler key, also not on a copy of the data directory.
    Serve(#[command(flatten)] ServeArgs),
    /// Run it only after a restore of the database: it refuses every invoice that was not served yet.
    ///
    /// The restored file does not hold what was served after the backup, so none of its unserved
    /// invoices is served from now on. This cannot be taken back, and there is no preview: check the
    /// path first. Prints how many invoices the database holds; then the list that `refused-invoices`
    /// prints; then how many this run refused and how many are refused in all.
    ///
    /// Run it after every new restore. If the service started on a restored file before this command
    /// ran, stop it and run the command: it also refuses the invoices issued since that were not
    /// served, and that is the lesser loss. Otherwise do not run it again once the service has started.
    Restored {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Prints the invoices that a restore refused, as they are now. It refuses none and changes no invoice.
    ///
    /// For each one: its row, the row and the key id of its merchant, when it was issued and refused in Unix
    /// milliseconds, the last block of its lifetime, its state, and how much of its amount was found. That is
    /// what its payments pay that are on the chain or can come there. These lines have no nonce. A database of an
    /// older version is refused. If `restored` did not run since the last restore, run it. If it did, start the
    /// service of this version once instead: `restored` would refuse the invoices issued since that were not
    /// served.
    RefusedInvoices {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Run it only after the clock was ahead and was set right: it lets the service accept calls again.
    ///
    /// While the clock is more than 60 seconds behind the latest time at which a call was accepted, calls
    /// that carry the right time are refused. This sets that time back to 0. The calls that were accepted
    /// before would then be good again, so first give every merchant a new key, one that nobody ever used.
    /// When a call was accepted under one of the keys, the time stays. The error tells the first thing that
    /// is wrong, so another one may follow once it is put right. It knows only the calls that the database
    /// holds a key of: a key that was used elsewhere, or for no accepted call, is taken for a new one. The
    /// service does not start again with a key that a call was accepted under before this.
    ///
    /// Prints the time from before, how many keys were checked and, for each merchant with invoices
    /// that were issued later than now, its row, their number and the time of the last one. Those
    /// invoices are not changed, and each counts for the daily limit of its merchant until a day after
    /// its time. Run again before the service starts, with the new keys still in place, it changes nothing and
    /// prints the list again, by the clock of that run.
    ClockReset {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// The directory with the new key of every merchant, mode 0700.
        #[arg(long, value_name = "PATH")]
        merchant_keys_dir: PathBuf,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Reads the nonce of one invoice from standard input and prints what became of the invoice.
    ///
    /// The nonce comes from the payer or the merchant, and is never printed. Prints the row of the invoice
    /// and the one of its merchant, when it was issued, its state, whether it was served, whether a restore
    /// refused it, whether its merchant was paid, and the transactions of the payout. It changes no table: a database of an older version
    /// is refused.
    Invoice {
        /// The data directory of the service, mode 0700. The service must be stopped.
        #[arg(long, value_name = "PATH")]
        data_dir: PathBuf,
        /// Anything else, refused without being printed: it may be the nonce.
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
    /// Registers a shop, or gives it a new API key. The service must be stopped.
    Merchant {
        #[command(subcommand)]
        command: MerchantCommand,
    },
    /// Any other word in the place of the command, refused without being printed.
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

#[derive(Subcommand)]
enum MerchantCommand {
    /// Registers a shop with a new Zcash address and writes its API key to a new file.
    ///
    /// Prints the key id, the address, its account, the path of the key file and the payout address, and
    /// never the key. The service knows the shop from its next start on. It cannot be paid out before the owner
    /// of the payout contract has registered the payout address there, which this command does not do.
    ///
    /// Write the first three and the payout address down away from this machine: a restore of an older
    /// database loses the shop, and only that record brings its address back.
    Register {
        #[command(flatten)]
        shop: ShopArgs,
        /// The BSC address the shop is paid at, with the capital and small letters its wallet shows.
        #[arg(long, value_name = "ADDRESS")]
        payee: OsString,
        /// The most invoices that may be open at once.
        #[arg(long, value_name = "NUMBER")]
        open_cap: OsString,
        /// The most invoices in any 24 hours.
        #[arg(long, value_name = "NUMBER")]
        daily_count_cap: OsString,
        /// The most zatoshis the shop is paid for per day, and the largest invoice.
        #[arg(long, value_name = "ZATOSHIS")]
        daily_value_cap_zat: OsString,
        /// Only for a shop that a restore lost: the address it had, from your record. It gets a new API key.
        #[arg(long, value_name = "ADDRESS")]
        address: Option<OsString>,
        /// Only for a shop of your own, for payments that anybody is to check: its address is of the
        /// evidence account. Once the incoming viewing key of that account is published, everybody can read
        /// every payment to it, those of before too. A shop never changes its account.
        #[arg(long)]
        evidence: bool,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Puts a new API key in the place of the one a shop has, and prints what `register` prints.
    ///
    /// The old key is refused from the next start of the service on.
    NewKey {
        #[command(flatten)]
        shop: ShopArgs,
        /// Anything else, refused without being printed: it may be a pasted key.
        #[arg(hide = true, allow_hyphen_values = true)]
        rest: Vec<OsString>,
    },
    /// Any other command, refused without being printed.
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

#[derive(Args)]
struct ServeArgs {
    /// The data directory of the service, mode 0700.
    #[arg(long, value_name = "PATH")]
    data_dir: PathBuf,
    /// The directory of the API keys, mode 0700, with one file for each shop.
    #[arg(long, value_name = "PATH")]
    merchant_keys_dir: PathBuf,
    /// File with the settler key, mode 0600. It is not the key of the owner of the payout contract.
    #[arg(long, value_name = "PATH")]
    settler_key_file: PathBuf,
    /// File with the URL of the BSC node, mode 0600: a provider's URL often holds a key.
    #[arg(long, value_name = "PATH")]
    bsc_rpc_url_file: PathBuf,
    /// File with the https URL of the lightwalletd server, mode 0600: it can hold a key.
    #[arg(long, value_name = "PATH")]
    lightwalletd_url_file: PathBuf,
    /// The same for a second server, of another operator. Nothing is paid unless both agree.
    #[arg(long, value_name = "PATH")]
    second_lightwalletd_url_file: PathBuf,
    /// The address for the calls of the merchants, which only programs of this machine reach.
    #[arg(long, value_name = "ADDRESS:PORT", default_value = "127.0.0.1:8403")]
    listen: OsString,
    /// Anything else, refused without being printed: it may be a pasted key.
    #[arg(hide = true, allow_hyphen_values = true)]
    rest: Vec<OsString>,
}

#[derive(Args)]
struct ShopArgs {
    /// The data directory of the service, mode 0700. The service must be stopped.
    #[arg(long, value_name = "PATH")]
    data_dir: PathBuf,
    /// The directory of the API keys, mode 0700, with one file for each shop.
    #[arg(long, value_name = "PATH")]
    merchant_keys_dir: PathBuf,
    /// The name of the shop: a-z, 0-9 and `-`. It is public, and also the name of the key file.
    #[arg(long, value_name = "NAME")]
    key_id: OsString,
}

impl ShopArgs {
    fn place(&self) -> Place<'_> {
        Place {
            data_dir: &self.data_dir,
            keys_dir: &self.merchant_keys_dir,
        }
    }
}

impl Cli {
    /// Takes the place of the one of [`Parser`], which shows the argument that it refuses.
    fn parse() -> Self {
        let error = match Self::try_parse() {
            Ok(cli) => return cli,
            Err(error) => error,
        };
        match error.kind() {
            // What is asked for, and the names of what is missing.
            ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | ErrorKind::MissingRequiredArgument => error.exit(),
            kind => {
                let line =
                    "an argument is wrong. It is not shown, since it may be a pasted key: see \
                    `facilitator --help`\n";
                clap::Error::raw(kind, line).exit()
            }
        }
    }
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
        Command::Serve(args) => run_service(&args)?,
        Command::Restored { data_dir, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("restored takes no other argument; no invoice was refused");
            }
            // The text of this error ends with that of its cause, so the cause is not added again.
            let restored = restore::run(&data_dir, now_ms()?)
                .map_err(|e| anyhow::anyhow!("no invoice was refused: {e}"))?;
            print_list(&restored, &mut io::stdout().lock()).context(
                "the invoices are refused, but the list was not printed to its end: `facilitator \
                refused-invoices` prints the whole list and refuses nothing",
            )?;
        }
        Command::RefusedInvoices { data_dir, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("refused-invoices takes no other argument");
            }
            let refused = restore::list(&data_dir)?;
            let out = &mut io::stdout().lock();
            print_refused(&refused, out)?;
            writeln!(out, "invoices refused in all: {}", refused.len())?;
            out.flush()?;
        }
        Command::ClockReset {
            data_dir,
            merchant_keys_dir,
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("clock-reset takes no other argument; nothing was reset");
            }
            // As above.
            let reset = clock_reset::run(&data_dir, &merchant_keys_dir, now_ms()?)
                .map_err(|e| anyhow::anyhow!("nothing was reset: {e}"))?;
            print_reset(&reset, &mut io::stdout().lock()).context(
                "the time of the last accepted call is 0 now, but the list was not printed to its \
                end: run the command again before the service starts, and it prints the whole list",
            )?;
        }
        Command::Invoice { data_dir, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("invoice takes no other argument: give the nonce on standard input");
            }
            let mut nonce = String::new();
            io::stdin()
                .lock()
                .take(MOST_INPUT)
                .read_to_string(&mut nonce)
                .ok()
                .context("the standard input is not text")?;
            let found = lookup::run(&data_dir, nonce.trim())?;
            let found =
                found.context("no invoice in this database has the nonce that was given")?;
            print_invoice(&found, &mut io::stdout().lock())?;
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
        Command::Merchant { command } => merchant(command)?,
        Command::Other(words) => {
            // Dropped unread: it may be a pasted key.
            drop(words);
            anyhow::bail!(
                "the command must be check, serve, restored, refused-invoices, clock-reset, invoice, \
                import-accounts or merchant"
            );
        }
    }
    Ok(())
}

fn run_service(args: &ServeArgs) -> anyhow::Result<()> {
    if !args.rest.is_empty() {
        anyhow::bail!("serve takes no other argument; the service did not start");
    }
    let listen: Option<SocketAddr> = args.listen.to_str().and_then(|text| text.parse().ok());
    let listen = listen.context("--listen is not an IP address with a port")?;
    // The server refuses it too, but only after the node was asked.
    if !listen.ip().is_loopback() {
        return Err(ServerError::NotLoopback(listen).into());
    }
    tracing::subscriber::set_global_default(log::Lines::new(io::stderr())).context("log")?;
    log::tell_of_panics();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // From here on a signal is a stop. While the service still starts, it ends the start, unless that
        // fails first.
        let mut stop = Box::pin(stop_signal().context("signals")?);
        let mut starting = pin!(start(args, listen));
        let started = poll_fn(|cx| match stop.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(None),
            Poll::Pending => starting.as_mut().poll(cx).map(Some),
        });
        let Some(service) = started.await.transpose()? else {
            tracing::info!("the service was stopped before it began");
            return Ok(());
        };
        let address = service.address()?;
        let answers = move || {
            // The service runs: a closed standard output is no failure.
            let _ = writeln!(io::stdout(), "listening on {address}");
        };
        Ok(service.run(stop, answers).await?)
    })
}

/// Opens the files, and then asks the node. Nothing is sent.
async fn start(
    args: &ServeArgs,
    listen: SocketAddr,
) -> anyhow::Result<Service<BscSettlement, Lightwalletd>> {
    // Held from here on, before anything is asked or sent.
    let opened = accounts::open(&args.data_dir)?;
    let settler_key = secrets::load(&args.settler_key_file).context("settler key")?;
    let bsc_url = secrets::load(&args.bsc_rpc_url_file).context("BSC node URL")?;
    let first = secrets::load(&args.lightwalletd_url_file).context("lightwalletd URL")?;
    let second = secrets::load(&args.second_lightwalletd_url_file);
    let second = second.context("second lightwalletd URL")?;
    let keys = Keys::load(&opened.db, &args.merchant_keys_dir)?;
    let first = std::str::from_utf8(first.expose()).ok();
    let second = std::str::from_utf8(second.expose()).ok();
    let sources = Sources::connect(
        first.context("the lightwalletd URL is not text")?,
        second.context("the second lightwalletd URL is not text")?,
        |url| Lightwalletd::new(url, QUESTION_LIMIT),
    )
    .context("lightwalletd")?;
    let settlement = BscSettlement::connect(&TESTNET.settlement, &bsc_url, &settler_key);
    let config = serve::Config {
        params: TESTNET,
        settlement: Arc::new(settlement.await.context("settlement")?),
        sources,
        keys,
        clock: clock_ms,
        timing: Timing::default(),
        pause: serve::PAUSE,
    };
    Ok(Service::bind(opened, listen, config)?)
}

/// Ends with the first SIGTERM or SIGINT. From this call on neither of them ends the process.
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        poll_fn(|cx| {
            if terminate.poll_recv(cx).is_ready() || interrupt.poll_recv(cx).is_ready() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    })
}

/// The clock of the service. One that is before 1970 gives 0, which is no time that anything is accepted
/// or issued at.
fn clock_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| u64::try_from(now.as_millis()).unwrap_or(u64::MAX))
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

/// The most bytes that `invoice` reads. A nonce has 32, and white space around it does no harm.
const MOST_INPUT: u64 = 256;

fn print_invoice(found: &Found, out: &mut impl Write) -> io::Result<()> {
    let yes_or_no = |is: bool| if is { "yes" } else { "no" };
    let payout = match found.state {
        State::Settled => "paid",
        State::PayoutMismatch => {
            "the contract holds another payout for this invoice; a person has to look at it"
        }
        State::Confirmed | State::Settling | State::FailedPayout => {
            "not finished: do not pay by hand"
        }
        State::Expired => "none: no payment was found before the invoice expired",
        _ => "none yet; one can follow: do not pay by hand",
    };
    let (row, merchant) = (found.row, found.merchant_row);
    writeln!(out, "invoice {row} of merchant {merchant}")?;
    writeln!(out, "issued at: {}", found.issued_at_ms)?;
    writeln!(out, "state: {}", found.state)?;
    writeln!(out, "served: {}", yes_or_no(found.is_served))?;
    writeln!(
        out,
        "refused after a restore: {}",
        yes_or_no(found.is_refused)
    )?;
    writeln!(out, "payout to the merchant: {payout}")?;
    if let Some(reason) = &found.waits_for {
        writeln!(out, "last recorded payout wait: {reason}")?;
    }
    for (transaction, end) in &found.transactions {
        let end = match end.as_deref() {
            Some("paid") => "the contract held a payout of the invoice after it",
            Some("reverted") => "it was reverted",
            Some("cannot_land") => "it can no longer be included",
            Some("never_sent") => "it was never sent",
            Some(_) => "what became of it is not known",
            None => "it may still be included",
        };
        writeln!(out, "transaction 0x{}: {end}", hex::encode(transaction))?;
    }
    out.flush()
}

fn merchant(command: MerchantCommand) -> anyhow::Result<()> {
    match command {
        MerchantCommand::Register {
            shop,
            payee,
            open_cap,
            daily_count_cap,
            daily_value_cap_zat,
            address,
            evidence,
            rest,
        } => {
            if !rest.is_empty() {
                anyhow::bail!("merchant register takes no other argument; nothing was written");
            }
            let new = NewShop {
                key_id: text("--key-id", &shop.key_id)?.to_owned(),
                payee: text("--payee", &payee)?.to_owned(),
                open_cap: number("--open-cap", &open_cap)?,
                daily_count_cap: number("--daily-count-cap", &daily_count_cap)?,
                daily_value_cap_zat: number("--daily-value-cap-zat", &daily_value_cap_zat)?,
                address: match &address {
                    Some(address) => Some(text("--address", address)?.to_owned()),
                    None => None,
                },
                evidence,
            };
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            let now_ms = u64::try_from(now.context("clock")?.as_millis()).context("clock")?;
            let place = shop.place();
            let done = registration::register::<BscSettlement>(
                place,
                &TESTNET,
                &mut SysRng,
                &new,
                now_ms,
            )?;
            print_shop("registered", &done, &mut io::stdout().lock()).context(
                "the shop is registered, but that was not printed to its end: run `facilitator \
                merchant new-key`, which prints it with a new API key",
            )
        }
        MerchantCommand::NewKey { shop, rest } => {
            if !rest.is_empty() {
                anyhow::bail!("merchant new-key takes no other argument; nothing was written");
            }
            let key_id = text("--key-id", &shop.key_id)?;
            let done = registration::new_key(shop.place(), &mut SysRng, key_id)?;
            print_shop("given a new API key", &done, &mut io::stdout().lock()).context(
                "the shop has a new API key, but that was not printed to its end: run the command \
                again",
            )
        }
        MerchantCommand::Other(words) => {
            // Dropped unread: it may be a pasted key.
            drop(words);
            anyhow::bail!("the commands of merchant are register and new-key; nothing was written")
        }
    }
}

/// The value of an option, whose text no error repeats: it may be a pasted key.
fn text<'a>(option: &str, value: &'a OsStr) -> anyhow::Result<&'a str> {
    value
        .to_str()
        .with_context(|| format!("{option} is not text; nothing was written"))
}

fn number<N: FromStr>(option: &str, value: &OsStr) -> anyhow::Result<N> {
    let number = text(option, value)?.parse().ok();
    number.with_context(|| {
        format!("{option} is not a whole number that fits there; nothing was written")
    })
}

/// What the operator writes down, and never the key. The payout address is one to compare, not to copy:
/// whoever changed this machine could have changed it.
fn print_shop(done: &str, registered: &Registered, out: &mut impl Write) -> io::Result<()> {
    let shop = &registered.shop;
    writeln!(out, "shop {done}: {}", shop.key_id)?;
    writeln!(out, "Zcash address: {}", shop.address)?;
    // It cannot be changed, so a forgotten option has to be seen before the first payment.
    let account = if shop.account == EVIDENCE_ACCOUNT {
        "evidence, whose incoming viewing key is meant to be published"
    } else {
        "hosted"
    };
    writeln!(out, "account: {account}")?;
    writeln!(out, "API key file: {}", registered.key_file.display())?;
    writeln!(out, "payout address, for comparison only: {}", shop.payee)?;
    if !registered.same_payee.is_empty() {
        let others = registered.same_payee.join(", ");
        writeln!(out, "warning: also the payout address of {others}")?;
    }
    for note in &registered.notes {
        writeln!(out, "note: {note}")?;
    }
    writeln!(
        out,
        "The service knows this from its next start on. Before it pays the shop, the owner of the \
        payout contract registers the payout address that the shop gave them, on another machine: \
        contracts/README.md, \"Deploy and register\"."
    )?;
    out.flush()
}

fn print_list(restored: &Restored, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "invoices in the database: {}", restored.invoices)?;
    print_refused(&restored.refused, out)?;
    writeln!(
        out,
        "invoices refused by this run: {}",
        restored.refused_now
    )?;
    writeln!(out, "invoices refused in all: {}", restored.refused.len())?;
    out.flush()
}

fn print_refused(refused: &[Refused], out: &mut impl Write) -> io::Result<()> {
    for invoice in refused {
        writeln!(
            out,
            "invoice {} of merchant {} ({}), issued at {}, refused at {}, lifetime to block {}: {}, {} of \
            {} zat found",
            invoice.row,
            invoice.merchant_row,
            invoice.key_id,
            invoice.issued_at_ms,
            invoice.refused_at_ms,
            invoice.lifetime,
            invoice.state,
            invoice.found_zat,
            invoice.amount_zat
        )?;
    }
    Ok(())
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
    /// here after a look at what it asks for: never a seed and never the owner key of the payout contract.
    #[test]
    fn no_option_of_the_service_asks_for_a_seed() {
        let mut all = Vec::new();
        options(&Cli::command(), &mut all);
        let expected = [
            "check settler_key_file",
            "check bsc_rpc_url_file",
            "check rest",
            "serve data_dir",
            "serve merchant_keys_dir",
            "serve settler_key_file",
            "serve bsc_rpc_url_file",
            "serve lightwalletd_url_file",
            "serve second_lightwalletd_url_file",
            "serve listen",
            "serve rest",
            "restored data_dir",
            "restored rest",
            "refused-invoices data_dir",
            "refused-invoices rest",
            "clock-reset data_dir",
            "clock-reset merchant_keys_dir",
            "clock-reset rest",
            "invoice data_dir",
            "invoice rest",
            "import-accounts data_dir",
            "import-accounts keys_from",
            "import-accounts lightwalletd_url_file",
            "import-accounts hosted_check",
            "import-accounts evidence_check",
            "import-accounts birthday_check",
            "import-accounts rest",
            "register data_dir",
            "register merchant_keys_dir",
            "register key_id",
            "register payee",
            "register open_cap",
            "register daily_count_cap",
            "register daily_value_cap_zat",
            "register address",
            "register evidence",
            "register rest",
            "new-key data_dir",
            "new-key merchant_keys_dir",
            "new-key key_id",
            "new-key rest",
        ];
        assert_eq!(all, expected);
    }
}
