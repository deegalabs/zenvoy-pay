//! The request keys of the merchants, as the server holds them.

use std::collections::HashMap;
use std::path::Path;

use merchant_client::mac::{self, Fingerprint, Key, KEY_BYTES};
use pay_core::secrets::{Folder, SecretError};
use rand::TryCryptoRng;
use zeroize::Zeroizing;

use crate::accepted::{self, Unusable};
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
    /// Every such key at once, by its key id and in the order of the merchants.
    #[error("these keys may not be used: {}", listed(.0))]
    Unusable(Vec<(String, Unusable)>),
    #[error(transparent)]
    Db(#[from] DbError),
}

fn listed(keys: &[(String, Unusable)]) -> String {
    let each = keys.iter().map(|(key_id, why)| format!("{key_id} ({why})"));
    each.collect::<Vec<_>>().join(", ")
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
    /// keeps for itself, nor one that [`accepted::unusable`] names. A merchant without a usable key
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
            let known = Known {
                merchant,
                key,
                fingerprint,
            };
            keys.insert(key_id, known);
        }
        let keys = Self { of: keys, nobodys };
        keys.check(db)?;
        Ok(keys)
    }

    /// Fails with every key that [`accepted::unusable`] names, as the database is now.
    pub(super) fn check(&self, db: &Db) -> Result<(), KeysError> {
        let mut unusable = Vec::new();
        for (key_id, known) in self.in_order() {
            if let Some(why) = accepted::unusable(db.conn(), known.merchant, &known.fingerprint)? {
                unusable.push((key_id.to_owned(), why));
            }
        }
        if unusable.is_empty() {
            Ok(())
        } else {
            Err(KeysError::Unusable(unusable))
        }
    }

    /// The text of a new key, which [`Keys::load`] takes. `None` when `rng` gives none: a key that is
    /// refused there does not come from a generator that works.
    pub fn new_text(rng: &mut impl TryCryptoRng) -> Option<Zeroizing<[u8; 2 * KEY_BYTES]>> {
        let mut bytes = Zeroizing::new([0; KEY_BYTES]);
        rng.try_fill_bytes(&mut bytes[..]).ok()?;
        let mut text = Zeroizing::new([0; 2 * KEY_BYTES]);
        hex::encode_to_slice(&bytes[..], &mut text[..]).ok()?;
        (*text != NOBODYS && Key::from_hex(&text[..]).is_ok()).then_some(text)
    }

    pub(super) fn get(&self, key_id: &str) -> Option<&Known> {
        self.of.get(key_id)
    }

    /// The fingerprint of every key, by its key id and in the order of the merchants.
    pub(crate) fn fingerprints(&self) -> Vec<(&str, Fingerprint)> {
        let all = self.in_order().into_iter();
        all.map(|(key_id, known)| (key_id, known.fingerprint))
            .collect()
    }

    fn in_order(&self) -> Vec<(&str, &Known)> {
        let all = self.of.iter();
        let mut all: Vec<_> = all
            .map(|(key_id, known)| (key_id.as_str(), known))
            .collect();
        all.sort_by_key(|(_, known)| known.merchant.row_id());
        all
    }

    /// A key to do the work of a check with when a key id is nobody's.
    pub(super) fn nobodys(&self) -> &Key {
        &self.nobodys
    }
}
