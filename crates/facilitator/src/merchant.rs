//! The merchants of this facilitator: who is paid, at which address, and how much it may ask for.
//!
//! A merchant row names the wallet account that reads its payments, so every later step takes the
//! viewing key through the row and never from a single key of the service.

use pay_core::key_folder::{CHECK_POSITION, EVIDENCE_ACCOUNT, HOSTED_ACCOUNT};
use pay_core::params::ChainParams;
use pay_core::settlement::Settlement;
use rusqlite::{named_params, Connection, OptionalExtension, Row};
use zcash_watch::{AccountKeys, KeyError, WalletError};

use crate::db::{is_unique_violation, Db, DbError};

/// The row id of a merchant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MerchantId(pub(crate) i64);

impl MerchantId {
    /// The id of a row, as a caller that kept it gives it back.
    pub const fn from_row_id(id: i64) -> Self {
        Self(id)
    }

    pub const fn row_id(self) -> i64 {
        self.0
    }
}

/// What a merchant is registered with. Its address is not here: [`register`] derives it from the key
/// that reads the merchant's payments, so no caller can give a merchant an address of anyone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMerchant {
    /// Names the merchant's request key, by the rule of [`merchant_client::key_id`]. The name is also
    /// a file name and a command argument.
    pub key_id: String,
    pub account: u32,
    pub diversifier_index: u32,
    /// The account on the payout chain, exactly as the settlement adapter writes it.
    pub payee: String,
    /// Invoices that may be open at once.
    pub open_cap: u32,
    /// Invoices it may be issued in any 24 hours.
    pub daily_count_cap: u32,
    /// The zatoshis the merchant is paid for per day. No single invoice is larger.
    pub daily_value_cap_zat: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merchant {
    pub id: MerchantId,
    pub key_id: String,
    pub account: u32,
    pub diversifier_index: u32,
    pub address: String,
    pub receiver: [u8; 43],
    pub payee: String,
    pub open_cap: u32,
    pub daily_count_cap: u32,
    pub daily_value_cap_zat: u64,
    pub created_at_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum MerchantError {
    #[error("the key id must be 1 to 64 of a-z, 0-9 and `-`, not start with `-`, and not be 64 hexadecimal digits")]
    KeyId,
    #[error("the wallet does not have the account that reads the payments of the merchant")]
    NoAccount,
    #[error("the wallet: {0}")]
    Wallet(#[from] WalletError),
    #[error("the address of the merchant: {0}")]
    Key(#[from] KeyError),
    #[error("a merchant is paid through one of the two accounts that the operator imports, and through no other")]
    Account,
    #[error("the address at position {CHECK_POSITION} is the check address of its account, which no shop has")]
    CheckAddress,
    #[error("the wallet does not give Unified Addresses of this network")]
    Address,
    #[error("the payee is not an account of the payout chain: {0}")]
    Payee(String),
    /// Not corrected: capital and small letters are the check of the address, so a wrong one is a sign
    /// that it is not the address it should be.
    #[error("the payee is not written as the payout chain writes it, capital and small letters included: copy it again, whole, from the wallet it belongs to")]
    PayeeForm,
    #[error("a cap is zero")]
    ZeroCap,
    #[error("the daily value cap does not fit what the payout contract pays per day")]
    DailyValueCap,
    #[error("the time of registration is not a time the database can hold")]
    Time,
    #[error("the key id, the address or the account position belongs to a merchant already")]
    Taken,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for MerchantError {
    fn from(error: rusqlite::Error) -> Self {
        if is_unique_violation(&error) {
            Self::Taken
        } else {
            Self::Db(error.into())
        }
    }
}

/// Registers a merchant whose payments `wallet` reads. `S` is the settlement adapter that will pay it.
pub fn register<S: Settlement>(
    db: &Db,
    params: &ChainParams,
    wallet: &impl AccountKeys,
    new: &NewMerchant,
    now_ms: u64,
) -> Result<MerchantId, MerchantError> {
    register_in::<S>(db.conn(), params, wallet, new, now_ms)
}

/// [`register`] for a caller that does more in the same transaction.
pub(crate) fn register_in<S: Settlement>(
    conn: &Connection,
    params: &ChainParams,
    wallet: &impl AccountKeys,
    new: &NewMerchant,
    now_ms: u64,
) -> Result<MerchantId, MerchantError> {
    merchant_client::key_id(&new.key_id).map_err(|_| MerchantError::KeyId)?;
    let payee: S::Payee = new
        .payee
        .parse()
        .map_err(|e: <S::Payee as std::str::FromStr>::Err| MerchantError::Payee(e.to_string()))?;
    if payee.to_string() != new.payee {
        return Err(MerchantError::PayeeForm);
    }
    if new.open_cap == 0 || new.daily_count_cap == 0 || new.daily_value_cap_zat == 0 {
        return Err(MerchantError::ZeroCap);
    }
    let created_at_ms = i64::try_from(now_ms).map_err(|_| MerchantError::Time)?;
    if !params.merchant_daily_cap_fits(new.daily_value_cap_zat) {
        return Err(MerchantError::DailyValueCap);
    }
    // The row cannot be changed later, and an import compares it with the keys of these accounts.
    if ![HOSTED_ACCOUNT, EVIDENCE_ACCOUNT].contains(&new.account) {
        return Err(MerchantError::Account);
    }
    if new.diversifier_index == CHECK_POSITION {
        return Err(MerchantError::CheckAddress);
    }
    let key = wallet
        .viewing_key(new.account)?
        .ok_or(MerchantError::NoAccount)?;
    let address = key.address(new.diversifier_index)?;
    if !address
        .text
        .starts_with(params.zcash.unified_address_prefix)
    {
        return Err(MerchantError::Address);
    }
    let sql =
        "INSERT INTO merchant (key_id, account, diversifier_index, address, receiver, payee, \
        open_cap, daily_count_cap, daily_value_cap_zat, created_at_ms) \
        VALUES (:key_id, :account, :diversifier_index, :address, :receiver, :payee, \
        :open_cap, :daily_count_cap, :daily_value_cap_zat, :created_at_ms)";
    conn.execute(
        sql,
        named_params! {
            ":key_id": new.key_id,
            ":account": new.account,
            ":diversifier_index": new.diversifier_index,
            ":address": address.text,
            ":receiver": address.receiver.as_slice(),
            ":payee": new.payee,
            ":open_cap": new.open_cap,
            ":daily_count_cap": new.daily_count_cap,
            ":daily_value_cap_zat": new.daily_value_cap_zat as i64,
            ":created_at_ms": created_at_ms,
        },
    )?;
    Ok(MerchantId(conn.last_insert_rowid()))
}

const SELECT: &str = "SELECT id, key_id, account, diversifier_index, address, receiver, payee, \
    open_cap, daily_count_cap, daily_value_cap_zat, created_at_ms FROM merchant";

pub fn by_id(db: &Db, id: MerchantId) -> Result<Option<Merchant>, DbError> {
    let sql = format!("{SELECT} WHERE id = ?1");
    Ok(db.conn().query_row(&sql, [id.0], read).optional()?)
}

/// The merchant that has this key id.
pub fn by_key_id(db: &Db, key_id: &str) -> Result<Option<Merchant>, DbError> {
    let sql = format!("{SELECT} WHERE key_id = ?1");
    Ok(db.conn().query_row(&sql, [key_id], read).optional()?)
}

/// The key ids of the other merchants that are paid at the payee of `merchant`.
pub fn with_the_payee_of(db: &Db, merchant: &Merchant) -> Result<Vec<String>, DbError> {
    let sql = "SELECT key_id FROM merchant WHERE payee = ?1 AND id <> ?2 ORDER BY id";
    let mut statement = db.conn().prepare(sql)?;
    let rows = statement.query_map((&merchant.payee, merchant.id.0), |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The key id of the first of `shops` whose address `keys` do not give. The wallet alone decides which
/// payments are seen: with these keys, those of that shop are not.
pub(crate) fn not_given(
    shops: &[Merchant],
    keys: &impl AccountKeys,
) -> Result<Option<String>, WalletError> {
    for shop in shops {
        let key = keys.viewing_key(shop.account)?;
        let address = key.and_then(|key| key.address(shop.diversifier_index).ok());
        if !address.is_some_and(|a| a.text == shop.address && a.receiver == shop.receiver) {
            return Ok(Some(shop.key_id.clone()));
        }
    }
    Ok(None)
}

/// Every merchant, the oldest first.
pub(crate) fn all(db: &Db) -> Result<Vec<Merchant>, DbError> {
    let sql = "SELECT id, key_id, account, diversifier_index, address, receiver, payee, open_cap, \
        daily_count_cap, daily_value_cap_zat, created_at_ms FROM merchant ORDER BY id";
    let mut statement = db.conn().prepare(sql)?;
    let rows = statement.query_map([], read)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The key id of every merchant. A key id names a file, so one that is not written by the rule is not
/// given out.
pub(crate) fn key_ids(db: &Db) -> Result<Vec<(MerchantId, String)>, DbError> {
    let sql = "SELECT id, key_id FROM merchant ORDER BY id";
    let mut statement = db.conn().prepare(sql)?;
    let rows = statement.query_map([], |row| Ok((MerchantId(row.get(0)?), row.get(1)?)))?;
    let mut all = Vec::new();
    for row in rows {
        let (id, key_id): (_, String) = row?;
        merchant_client::key_id(&key_id).map_err(|_| DbError::Corrupt("key id"))?;
        all.push((id, key_id));
    }
    Ok(all)
}

fn read(row: &Row<'_>) -> rusqlite::Result<Merchant> {
    Ok(Merchant {
        id: MerchantId(row.get("id")?),
        key_id: row.get("key_id")?,
        account: row.get("account")?,
        diversifier_index: row.get("diversifier_index")?,
        address: row.get("address")?,
        receiver: row.get("receiver")?,
        payee: row.get("payee")?,
        open_cap: row.get("open_cap")?,
        daily_count_cap: row.get("daily_count_cap")?,
        daily_value_cap_zat: row.get("daily_value_cap_zat")?,
        created_at_ms: row.get("created_at_ms")?,
    })
}
