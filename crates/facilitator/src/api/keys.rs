//! The request keys of the merchants, as the server holds them.

use std::collections::HashMap;
use std::path::Path;

use merchant_client::mac::Key;
use pay_core::secrets::{self, SecretError};

use crate::db::{Db, DbError};
use crate::merchant::{self, MerchantId};

/// Why the keys of the merchants could not be read. Each names the key id and never the key.
#[derive(Debug, thiserror::Error)]
pub enum KeysError {
    #[error("the key of {0}: {1}")]
    File(String, SecretError),
    #[error("the key of {0} is not 64 lower-case hexadecimal characters")]
    Text(String),
    /// What a call signs does not name the key id, so a call of one of the two would be one of the
    /// other too.
    #[error("{0} has the same key as another merchant")]
    Shared(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The key of every merchant, by its key id. The memory of a key is cleared on drop
/// ([`Key`]). It has no `Debug`.
pub struct Keys(HashMap<String, (MerchantId, Key)>);

impl Keys {
    /// Reads the key of every registered merchant: the file in `dir` that has the key id as its whole
    /// name (`0001.sql`), with the text [`Key::from_hex`] takes. A merchant without a usable key ends
    /// the start, and one that is registered later is known from the next start on.
    pub fn load(db: &Db, dir: &Path) -> Result<Self, KeysError> {
        let mut keys = HashMap::<String, (MerchantId, Key)>::new();
        for (merchant, key_id) in merchant::key_ids(db)? {
            let text = secrets::load(&dir.join(&key_id))
                .map_err(|error| KeysError::File(key_id.clone(), error))?;
            let key = Key::from_hex(text.expose()).map_err(|_| KeysError::Text(key_id.clone()))?;
            if keys.values().any(|(_, other)| other.bytes() == key.bytes()) {
                return Err(KeysError::Shared(key_id));
            }
            keys.insert(key_id, (merchant, key));
        }
        Ok(Self(keys))
    }

    pub(super) fn get(&self, key_id: &str) -> Option<(MerchantId, &Key)> {
        self.0.get(key_id).map(|(merchant, key)| (*merchant, key))
    }
}
