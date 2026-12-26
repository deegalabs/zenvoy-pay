//! The request keys of the merchants, as the server holds them.

use std::collections::HashMap;
use std::path::Path;

use merchant_client::mac::{self, Fingerprint, Key, KEY_BYTES};
use pay_core::secrets::{Folder, SecretError};

use crate::accepted;
use crate::db::{Db, DbError};
use crate::merchant::{self, MerchantId};

/// Why the keys of the merchants could not be read. Each names the key id and never the key.
#[derive(Debug, thiserror::Error)]
pub enum KeysError {
    #[error("the directory of the keys: {0}")]
    Folder(SecretError),
    #[error("the key of {0}: {1}")]
    File(String, SecretError),
    #[error(
        "the key of {0} is not 64 lower-case hexadecimal characters, or is one that no merchant may have"
    )]
    Text(String),
    /// What a call signs does not name the key id, so a call of one of the two would be one of the
    /// other too.
    #[error("{0} has the same key as another merchant")]
    Shared(String),
    /// Calls were accepted under it whose ids were let go, and the time that refused them was set back.
    #[error("the key of {0} was replaced after a clock reset and may not be used again")]
    Replaced(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The key of every merchant, by its key id. The memory of a key is cleared on drop
/// ([`Key`]). It has no `Debug`.
pub struct Keys {
    of: HashMap<String, Known>,
    nobodys: Key,
}

/// The key of one merchant.
pub(super) struct Known {
    pub(super) merchant: MerchantId,
    pub(super) key: Key,
    /// Made at the start, since the record of every accepted call asks for it.
    pub(super) fingerprint: Fingerprint,
}

/// The text of the key that stands in for that of a key id nobody has. [`Keys::load`] gives it to no
/// merchant.
const NOBODYS: [u8; 2 * KEY_BYTES] = [b'1'; 2 * KEY_BYTES];

impl Keys {
    /// Reads the key of every registered merchant: the file in `dir` that has the key id as its whole
    /// name (`0001.sql`), with the text [`Key::from_hex`] takes, but not that of the key this program
    /// keeps for itself, nor one that was in use before a clock reset. A merchant without a usable key
    /// ends the start, and one that is registered later is known from the next start on. Whoever can
    /// change `dir` is every merchant, so it is a directory [`Folder`] takes.
    pub fn load(db: &Db, dir: &Path) -> Result<Self, KeysError> {
        let nobodys = Key::from_hex(&NOBODYS).map_err(|_| KeysError::Text("nobody".to_owned()))?;
        let mut keys = HashMap::<String, Known>::new();
        let folder = Folder::open(dir).map_err(KeysError::Folder)?;
        for (merchant, key_id) in merchant::key_ids(db)? {
            let text = folder
                .load(&key_id)
                .map_err(|error| KeysError::File(key_id.clone(), error))?;
            let key = Key::from_hex(text.expose()).map_err(|_| KeysError::Text(key_id.clone()))?;
            if key.bytes() == nobodys.bytes() {
                return Err(KeysError::Text(key_id));
            }
            if keys.values().any(|other| other.key.bytes() == key.bytes()) {
                return Err(KeysError::Shared(key_id));
            }
            let fingerprint =
                mac::fingerprint(&key).map_err(|_| KeysError::Text(key_id.clone()))?;
            if accepted::is_replaced(db.conn(), &fingerprint)? {
                return Err(KeysError::Replaced(key_id));
            }
            let known = Known {
                merchant,
                key,
                fingerprint,
            };
            keys.insert(key_id, known);
        }
        Ok(Self { of: keys, nobodys })
    }

    pub(super) fn get(&self, key_id: &str) -> Option<&Known> {
        self.of.get(key_id)
    }

    /// The fingerprint of every key, by its key id and in the order of the merchants.
    pub(crate) fn fingerprints(&self) -> Vec<(&str, Fingerprint)> {
        let mut all: Vec<_> = self.of.iter().collect();
        all.sort_by_key(|(_, known)| known.merchant.row_id());
        all.into_iter()
            .map(|(key_id, known)| (key_id.as_str(), known.fingerprint))
            .collect()
    }

    /// A key to do the work of a check with when a key id is nobody's.
    pub(super) fn nobodys(&self) -> &Key {
        &self.nobodys
    }
}
