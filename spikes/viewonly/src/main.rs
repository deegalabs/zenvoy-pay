//! M1 spikes 1 and 2 (testnet only, throwaway):
//!
//! 1. two view-only accounts, imported from UFVKs, detect and read Ironwood outputs;
//! 2. one Ironwood output is decrypted with nothing but the UIVK.
//!
//! `keygen` is the only command that sees a seed. It writes the seed to the `offhost` directory
//! and the viewing keys to the `host` directory; every other command reads only viewing keys.

mod cache;

use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use rand::{
    rand_core::{Rng, UnwrapErr},
    rngs::SysRng,
};
use tonic::transport::{Channel, ClientTlsConfig};
use zcash_client_backend::{
    data_api::{
        wallet::decrypt_and_store_transaction, Account, AccountBirthday, AccountPurpose,
        WalletRead, WalletWrite,
    },
    proto::service::{self, compact_tx_streamer_client::CompactTxStreamerClient, TreeState},
    wallet::NoteId,
};
use zcash_client_sqlite::{util::SystemClock, wallet::init::init_wallet_db, WalletDb};
use zcash_keys::{
    address::UnifiedAddress,
    keys::{
        UnifiedAddressRequest, UnifiedFullViewingKey, UnifiedIncomingViewingKey, UnifiedSpendingKey,
    },
};
use zcash_note_encryption::try_note_decryption;
use zcash_primitives::transaction::Transaction;
use zcash_protocol::{
    consensus::{BlockHeight, BranchId, Network},
    memo::{Memo, MemoBytes},
    ShieldedPool, TxId,
};
use zip32::{AccountId, DiversifierIndex};

const PARAMS: Network = Network::TestNetwork;

/// (name, ZIP 32 account, diversifier index of the address that is paid).
/// The hosted account is paid on a non-default index: the design gives each merchant its own
/// diversified address, and the wallet database never handed this one out.
const ACCOUNTS: [(&str, u32, u32); 2] = [("hosted", 0, 7), ("evidence", 1, 0)];

type Db = WalletDb<rusqlite::Connection, Network, SystemClock, UnwrapErr<SysRng>>;
type Client = CompactTxStreamerClient<Channel>;

#[derive(Parser)]
#[command(about = "M1 view-only and UIVK spikes (testnet only)")]
struct Cli {
    /// lightwalletd endpoint (https only).
    #[arg(long, default_value = "https://testnet.zec.rocks:443")]
    server: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Off the host: create a throwaway seed, write the viewing keys, print the two addresses.
    Keygen {
        #[arg(long)]
        offhost: PathBuf,
        #[arg(long)]
        host: PathBuf,
    },
    /// Spike 1: create the wallet database and import both UFVKs as view-only accounts.
    Import {
        #[arg(long)]
        host: PathBuf,
        /// First block to scan; must not be above the payments. Default: the tip, rounded down to 100.
        #[arg(long)]
        birthday: Option<u64>,
    },
    /// Spike 1: scan to the tip, then fetch each detected transaction and read its memo.
    Scan {
        #[arg(long)]
        host: PathBuf,
    },
    /// Spike 2: decrypt a transaction's Ironwood outputs with a UIVK file and nothing else.
    UivkDecrypt {
        #[arg(long)]
        uivk: PathBuf,
        #[arg(long)]
        txid: String,
    },
}

/// An Ironwood output opened with an incoming viewing key.
struct Opened {
    action: usize,
    index: String,
    recipient: String,
    zats: u64,
    memo: String,
}

fn make_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// Writes a new owner-only file; refuses to replace one.
fn write_new(path: &Path, text: &str) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    writeln!(f, "{text}")?;
    Ok(())
}

fn read_key(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .to_string())
}

fn db_path(host: &Path) -> PathBuf {
    host.join("watch.sqlite")
}

fn open_db(host: &Path) -> Result<Db> {
    // The database stores the UFVKs in clear text. Create it owner-only before SQLite opens it;
    // SQLite gives the -wal and -shm files the same mode.
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(db_path(host))?;
    let mut db = WalletDb::for_path(db_path(host), PARAMS, SystemClock, UnwrapErr(SysRng))?;
    // No seed is passed: a migration that needed one would fail here.
    init_wallet_db(&mut db, None).map_err(|e| anyhow!("database init: {e:?}"))?;
    Ok(db)
}

fn ufvk_of(seed: &[u8], account: u32) -> Result<UnifiedFullViewingKey> {
    let account = AccountId::try_from(account).map_err(|_| anyhow!("bad account index"))?;
    let usk = UnifiedSpendingKey::from_seed(&PARAMS, seed, account)
        .map_err(|e| anyhow!("key derivation: {e:?}"))?;
    Ok(usk.to_unified_full_viewing_key())
}

/// The Orchard-only unified address at `index`.
fn address_at(ufvk: &UnifiedFullViewingKey, index: u32) -> Result<String> {
    let (ua, found) = ufvk
        .find_address(
            DiversifierIndex::from(index),
            UnifiedAddressRequest::ORCHARD,
        )
        .map_err(|e| anyhow!("address: {e:?}"))?;
    if found != DiversifierIndex::from(index) {
        bail!("diversifier index {index} was skipped");
    }
    Ok(ua.encode(&PARAMS))
}

fn keygen(offhost: &Path, host: &Path) -> Result<()> {
    make_dir(offhost)?;
    make_dir(host)?;
    let mut seed = [0u8; 32];
    UnwrapErr(SysRng).fill_bytes(&mut seed);
    write_new(&offhost.join("seed.hex"), &hex::encode(seed))?;
    for (name, account, index) in ACCOUNTS {
        let ufvk = ufvk_of(&seed, account)?;
        let uivk = ufvk.to_unified_incoming_viewing_key();
        let enc = |e| anyhow!("key encoding: {e:?}");
        write_new(
            &host.join(format!("{name}.ufvk")),
            &ufvk.encode(&PARAMS).map_err(enc)?,
        )?;
        write_new(
            &host.join(format!("{name}.uivk")),
            &uivk.encode(&PARAMS).map_err(enc)?,
        )?;
        println!(
            "{name} (diversifier index {index}): {}",
            address_at(&ufvk, index)?
        );
    }
    Ok(())
}

async fn connect(server: &str) -> Result<Client> {
    if !server.starts_with("https://") {
        bail!("the lightwalletd URL must be https");
    }
    let channel = Channel::from_shared(server.to_string())?
        .tls_config(ClientTlsConfig::new().with_webpki_roots())?
        .connect()
        .await
        .with_context(|| format!("connecting to {server}"))?;
    Ok(CompactTxStreamerClient::new(channel))
}

/// Imports both UFVKs. `treestate` is the state at the end of the block before the birthday.
fn import_accounts(host: &Path, treestate: TreeState) -> Result<()> {
    let mut db = open_db(host)?;
    if !db.get_account_ids()?.is_empty() {
        bail!("accounts already imported");
    }
    let birthday =
        AccountBirthday::from_treestate(treestate, None).map_err(|e| anyhow!("birthday: {e:?}"))?;
    for (name, _, _) in ACCOUNTS {
        let ufvk =
            UnifiedFullViewingKey::decode(&PARAMS, &read_key(&host.join(format!("{name}.ufvk")))?)
                .map_err(|e| anyhow!("{name}.ufvk: {e:?}"))?;
        db.import_account_ufvk(name, &ufvk, &birthday, AccountPurpose::ViewOnly, None)?;
    }
    Ok(())
}

fn print_accounts(db: &Db) -> Result<()> {
    for id in db.get_account_ids()? {
        let account = db.get_account(id)?.context("account vanished")?;
        println!(
            "account {:?}: source {:?}",
            account.name().unwrap_or("-"),
            account.source()
        );
    }
    Ok(())
}

async fn import(client: &mut Client, host: &Path, birthday: Option<u64>) -> Result<()> {
    let tip = client
        .get_latest_block(service::ChainSpec::default())
        .await?
        .into_inner()
        .height;
    let birthday = birthday.unwrap_or(tip / 100 * 100);
    if birthday == 0 || birthday > tip {
        bail!("the birthday must be between 1 and the tip {tip}");
    }
    let treestate = client
        .get_tree_state(service::BlockId {
            height: birthday - 1,
            ..Default::default()
        })
        .await?
        .into_inner();
    import_accounts(host, treestate)?;
    println!("tip {tip}, birthday {birthday}");
    print_accounts(&open_db(host)?)
}

/// The full transaction and its mined height; an unmined transaction is an error.
async fn fetch_tx(client: &mut Client, txid: TxId) -> Result<(Transaction, BlockHeight)> {
    let raw = client
        .get_transaction(service::TxFilter {
            hash: txid.as_ref().to_vec(),
            ..Default::default()
        })
        .await?
        .into_inner();
    let height = match u32::try_from(raw.height) {
        Ok(h) if h > 0 => BlockHeight::from_u32(h),
        _ => bail!("transaction {txid} is not mined"),
    };
    let tx = Transaction::read(&raw.data[..], BranchId::for_height(&PARAMS, height))?;
    if tx.txid() != txid {
        bail!("the server returned another transaction");
    }
    Ok((tx, height))
}

fn index_text(index: DiversifierIndex) -> String {
    u128::from(index).to_string()
}

fn memo_text(memo: &Memo) -> String {
    match memo {
        Memo::Text(t) => t.to_string(),
        Memo::Empty => "(empty)".into(),
        other => format!("{other:?}"),
    }
}

struct Detected {
    account: String,
    txid: TxId,
    mined_height: Option<u32>,
    diversifier: Vec<u8>,
    db_address: Option<String>,
    action: u16,
    zats: u64,
    memo_after_scan: bool,
}

/// The Ironwood notes the scan stored, read from the database file.
fn detected(host: &Path) -> Result<(Vec<Detected>, u32)> {
    let conn = rusqlite::Connection::open_with_flags(
        db_path(host),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut stmt = conn.prepare(
        "SELECT a.name, t.txid, n.action_index, n.value, n.memo IS NOT NULL,
                t.mined_height, n.diversifier, d.address
         FROM ironwood_received_notes n
         JOIN transactions t ON t.id_tx = n.transaction_id
         JOIN accounts a ON a.id = n.account_id
         LEFT JOIN addresses d ON d.id = n.address_id
         ORDER BY t.mined_height, n.action_index",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Detected {
            account: r.get(0)?,
            txid: TxId::from_bytes(r.get(1)?),
            action: r.get(2)?,
            zats: r.get(3)?,
            memo_after_scan: r.get(4)?,
            mined_height: r.get(5)?,
            diversifier: r.get(6)?,
            db_address: r.get(7)?,
        })
    })?;
    let notes = rows.collect::<Result<_, _>>()?;
    let other_pools = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM orchard_received_notes)
              + (SELECT COUNT(*) FROM sapling_received_notes)",
        [],
        |r| r.get(0),
    )?;
    Ok((notes, other_pools))
}

async fn scan(client: &mut Client, host: &Path) -> Result<()> {
    let mut db = open_db(host)?;
    print_accounts(&db)?;
    let cache = cache::MemCache::default();
    zcash_client_backend::sync::run(client, &PARAMS, &cache, &mut db, 1000)
        .await
        .map_err(|e| anyhow!("sync: {e:?}"))?;
    println!(
        "scanned to {:?}",
        db.block_max_scanned()?.map(|b| b.block_height())
    );

    let (notes, other_pools) = detected(host)?;
    println!(
        "{} Ironwood output(s) detected, {other_pools} in Orchard and Sapling",
        notes.len()
    );
    for (name, _, paid_index) in ACCOUNTS {
        let mine: Vec<_> = notes.iter().filter(|n| n.account == name).collect();
        let [n] = mine[..] else {
            bail!(
                "{} outputs detected for account {name}, expected 1",
                mine.len()
            );
        };
        let (tx, height) = fetch_tx(client, n.txid).await?;
        if n.mined_height != Some(u32::from(height)) {
            bail!("the server's height {height} is not the scanned block's height");
        }
        decrypt_and_store_transaction(&PARAMS, &mut db, &tx, Some(height))?;
        let Some(Memo::Text(memo)) =
            db.get_memo(NoteId::new(n.txid, ShieldedPool::Ironwood, n.action))?
        else {
            bail!("no text memo for the output of account {name}");
        };

        let ufvk =
            UnifiedFullViewingKey::decode(&PARAMS, &read_key(&host.join(format!("{name}.ufvk")))?)
                .map_err(|e| anyhow!("{name}.ufvk: {e:?}"))?;
        let issued = address_at(&ufvk, paid_index)?;
        let opened = open_with_uivk(&ufvk.to_unified_incoming_viewing_key(), &tx)?;
        let o = opened
            .iter()
            .find(|o| o.action == usize::from(n.action))
            .context("the stored output does not open")?;
        if o.recipient != issued {
            bail!("the output of account {name} did not pay the issued address");
        }
        println!(
            "account {name}: txid {} height {height} action {} value {} zats, diversifier index {} (diversifier {}), memo stored by the scan alone: {}, memo after decrypt_and_store_transaction: {}",
            n.txid,
            n.action,
            n.zats,
            o.index,
            hex::encode(&n.diversifier),
            n.memo_after_scan,
            &*memo,
        );
        println!(
            "account {name}: the database's address string equals the issued one: {}",
            n.db_address.as_deref() == Some(issued.as_str())
        );
    }
    println!("SPIKE 1 PASS");
    Ok(())
}

/// Trial-decrypts the Ironwood bundle with the UIVK's Orchard item. No other key is involved.
fn open_with_uivk(uivk: &UnifiedIncomingViewingKey, tx: &Transaction) -> Result<Vec<Opened>> {
    let orchard_ivk = uivk
        .orchard()
        .as_ref()
        .context("the UIVK has no Orchard item")?;
    let ivk = orchard::keys::PreparedIncomingViewingKey::new(orchard_ivk);
    let bundle = tx
        .ironwood_bundle()
        .context("the transaction has no Ironwood bundle")?;
    let mut opened = Vec::new();
    for (action, act) in bundle.actions().iter().enumerate() {
        let domain = orchard::note_encryption::IronwoodDomain::for_action(act);
        if let Some((note, recipient, memo)) = try_note_decryption(&domain, &ivk, act) {
            let ua = UnifiedAddress::from_receivers(Some(recipient), None, None, None, None)
                .context("recipient is not encodable")?;
            let index = orchard_ivk
                .diversifier_index(&recipient)
                .context("the recipient is not an address of this key")?;
            opened.push(Opened {
                action,
                index: index_text(index),
                recipient: ua.encode(&PARAMS),
                zats: note.value().inner(),
                memo: memo_text(&Memo::try_from(MemoBytes::from_bytes(&memo)?)?),
            });
        }
    }
    Ok(opened)
}

fn parse_txid(text: &str) -> Result<TxId> {
    let mut bytes: [u8; 32] = hex::decode(text)?
        .try_into()
        .map_err(|_| anyhow!("a txid has 32 bytes"))?;
    bytes.reverse(); // display order to internal order
    Ok(TxId::from_bytes(bytes))
}

fn read_uivk(path: &Path) -> Result<UnifiedIncomingViewingKey> {
    UnifiedIncomingViewingKey::decode(&PARAMS, &read_key(path)?)
        .map_err(|e| anyhow!("not a testnet UIVK: {e:?}"))
}

async fn uivk_decrypt(client: &mut Client, uivk: &Path, txid: &str) -> Result<()> {
    let uivk = read_uivk(uivk)?;
    let (tx, height) = fetch_tx(client, parse_txid(txid)?).await?;
    let opened = open_with_uivk(&uivk, &tx)?;
    println!(
        "txid {txid} height {height}: {} output(s) opened",
        opened.len()
    );
    for o in &opened {
        println!(
            "action {}: {} zats to {} (diversifier index {}), memo: {}",
            o.action, o.zats, o.recipient, o.index, o.memo
        );
    }
    if opened.is_empty() {
        bail!("no Ironwood output of this transaction opens with this UIVK");
    }
    println!("SPIKE 2 PASS");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Keygen { offhost, host } => keygen(offhost, host),
        Cmd::Import { host, birthday } => {
            import(&mut connect(&cli.server).await?, host, *birthday).await
        }
        Cmd::Scan { host } => scan(&mut connect(&cli.server).await?, host).await,
        Cmd::UivkDecrypt { uivk, txid } => {
            uivk_decrypt(&mut connect(&cli.server).await?, uivk, txid).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join("host");
        keygen(&tmp.path().join("offhost"), &host).unwrap();
        (tmp, host)
    }

    #[test]
    fn uivk_file_is_not_a_ufvk() {
        let (_tmp, host) = keys();
        let text = read_key(&host.join("evidence.uivk")).unwrap();
        assert!(text.starts_with("uivktest1"));
        assert!(UnifiedIncomingViewingKey::decode(&PARAMS, &text).is_ok());
        assert!(UnifiedFullViewingKey::decode(&PARAMS, &text).is_err());
    }

    #[test]
    fn two_ufvks_import_as_view_only_without_a_seed() {
        let (_tmp, host) = keys();
        let treestate = TreeState {
            network: "test".into(),
            height: 4_800_000,
            hash: "00".repeat(32),
            ..Default::default()
        };
        import_accounts(&host, treestate).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(db_path(&host)).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        let db = open_db(&host).unwrap();
        let ids = db.get_account_ids().unwrap();
        assert_eq!(ids.len(), 2);
        for id in ids {
            let account = db.get_account(id).unwrap().unwrap();
            assert!(matches!(
                account.source(),
                zcash_client_backend::data_api::AccountSource::Imported {
                    purpose: AccountPurpose::ViewOnly,
                    ..
                }
            ));
        }
    }
}
