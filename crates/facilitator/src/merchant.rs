//! The merchants of this facilitator: who is paid, at which address, and how much it may ask for.
//!
//! A merchant row names the wallet account that reads its payments, so every later step takes the
//! viewing key through the row and never from a single key of the service.

use pay_core::params::ChainParams;
use pay_core::settlement::Settlement;
use rusqlite::{named_params, OptionalExtension, Row};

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

/// What a merchant is registered with. The address and its receiver come from the wallet that holds
/// the account; this module stores them and does not derive them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMerchant {
    /// Names the merchant's request key, by the rule of [`merchant_client::key_id`]. The name is also
    /// a file name and a command argument.
    pub key_id: String,
    pub account: u32,
    pub diversifier_index: u32,
    pub address: String,
    pub receiver: [u8; 43],
    /// The account on the payout chain, as text of the settlement adapter.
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
    #[error("the key id must be 1 to 64 of a-z, 0-9 and `-`, and not start with `-`")]
    KeyId,
    #[error("the address does not have the form of a Unified Address of this network")]
    Address,
    #[error("the payee is not an account of the payout chain: {0}")]
    Payee(String),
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

/// Registers a merchant. `S` is the settlement adapter that will pay it: the payee is stored as that
/// adapter writes it.
pub fn register<S: Settlement>(
    db: &Db,
    params: &ChainParams,
    new: &NewMerchant,
    now_ms: u64,
) -> Result<MerchantId, MerchantError> {
    merchant_client::key_id(&new.key_id).map_err(|_| MerchantError::KeyId)?;
    let prefix = params.zcash.unified_address_prefix;
    let rest = new.address.strip_prefix(prefix).unwrap_or_default();
    if rest.is_empty()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(MerchantError::Address);
    }
    let payee: S::Payee = new
        .payee
        .parse()
        .map_err(|e: <S::Payee as std::str::FromStr>::Err| MerchantError::Payee(e.to_string()))?;
    if new.open_cap == 0 || new.daily_count_cap == 0 || new.daily_value_cap_zat == 0 {
        return Err(MerchantError::ZeroCap);
    }
    let created_at_ms = i64::try_from(now_ms).map_err(|_| MerchantError::Time)?;
    if !params.merchant_daily_cap_fits(new.daily_value_cap_zat) {
        return Err(MerchantError::DailyValueCap);
    }
    let sql =
        "INSERT INTO merchant (key_id, account, diversifier_index, address, receiver, payee, \
        open_cap, daily_count_cap, daily_value_cap_zat, created_at_ms) \
        VALUES (:key_id, :account, :diversifier_index, :address, :receiver, :payee, \
        :open_cap, :daily_count_cap, :daily_value_cap_zat, :created_at_ms)";
    db.conn().execute(
        sql,
        named_params! {
            ":key_id": new.key_id,
            ":account": new.account,
            ":diversifier_index": new.diversifier_index,
            ":address": new.address,
            ":receiver": new.receiver.as_slice(),
            ":payee": payee.to_string(),
            ":open_cap": new.open_cap,
            ":daily_count_cap": new.daily_count_cap,
            ":daily_value_cap_zat": new.daily_value_cap_zat as i64,
            ":created_at_ms": created_at_ms,
        },
    )?;
    Ok(MerchantId(db.conn().last_insert_rowid()))
}

pub fn by_id(db: &Db, id: MerchantId) -> Result<Option<Merchant>, DbError> {
    let sql = "SELECT id, key_id, account, diversifier_index, address, receiver, payee, open_cap, \
        daily_count_cap, daily_value_cap_zat, created_at_ms FROM merchant WHERE id = ?1";
    Ok(db.conn().query_row(sql, [id.0], read).optional()?)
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
