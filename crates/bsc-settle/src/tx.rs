//! A legacy transaction, signed as EIP-155 describes: RLP of the fields, then of the fields and
//! the signature. EIP-155 puts the chain id under the signature, so the bytes are valid on that
//! chain only.

use crate::hash::keccak256;
use crate::key::{KeyError, SettlerKey};
use crate::types::{Address, ChainId};

pub(crate) struct LegacyTx {
    pub nonce: u64,
    pub gas_price: u128,
    pub gas_limit: u64,
    pub to: Address,
    /// Native coin sent along, in wei.
    pub value: u128,
    pub data: Vec<u8>,
}

/// Bytes for the network, and the hash the network knows them by.
pub(crate) struct SignedTx {
    pub raw: Vec<u8>,
    pub hash: [u8; 32],
}

impl LegacyTx {
    pub(crate) fn sign(&self, chain: ChainId, key: &SettlerKey) -> Result<SignedTx, KeyError> {
        self.sign_for(chain.get(), key)
    }

    /// Takes any id, for the vector printed in EIP-155. Product code calls [`LegacyTx::sign`].
    fn sign_for(&self, chain_id: u64, key: &SettlerKey) -> Result<SignedTx, KeyError> {
        let signature = key.sign(self.signing_hash(chain_id))?;
        let v = u128::from(chain_id) * 2 + 35 + u128::from(signature.y_parity);
        let raw = self.rlp([uint(v), integer(&signature.r), integer(&signature.s)]);
        let hash = keccak256(&raw);
        Ok(SignedTx { raw, hash })
    }

    fn signing_hash(&self, chain_id: u64) -> [u8; 32] {
        keccak256(&self.rlp([uint(chain_id.into()), uint(0), uint(0)]))
    }

    /// The six fields, then the three that differ between what is signed and what is sent.
    fn rlp(&self, last: [Vec<u8>; 3]) -> Vec<u8> {
        let mut items = vec![
            uint(self.nonce.into()),
            uint(self.gas_price),
            uint(self.gas_limit.into()),
            string(self.to.as_bytes()),
            uint(self.value),
            string(&self.data),
        ];
        items.extend(last);
        let body = items.concat();
        [prefix(0xc0, body.len()), body].concat()
    }
}

fn uint(value: u128) -> Vec<u8> {
    integer(&value.to_be_bytes())
}

/// RLP writes an integer without leading zeros, and zero as the empty string.
fn integer(big_endian: &[u8]) -> Vec<u8> {
    let zeros = big_endian.iter().take_while(|b| **b == 0).count();
    string(&big_endian[zeros..])
}

fn string(bytes: &[u8]) -> Vec<u8> {
    match bytes {
        [single] if *single < 0x80 => vec![*single],
        _ => [prefix(0x80, bytes.len()), bytes.to_vec()].concat(),
    }
}

/// Length prefix of a string (`0x80`) or a list (`0xc0`).
fn prefix(base: u8, len: usize) -> Vec<u8> {
    let bytes = len.to_be_bytes();
    let length = &bytes[bytes.iter().take_while(|b| **b == 0).count()..];
    if len <= 55 {
        // At most 0xc0 + 55.
        vec![base + bytes[bytes.len() - 1]]
    } else {
        // At most 8 length bytes.
        [&[base + 55 + length.len() as u8], length].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi;
    use crate::key::address_of;
    use crate::types::TokenAmount;
    use pay_core::secrets;
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
    use secp256k1::Message;
    use std::os::unix::fs::PermissionsExt;

    const TO: &str = "0x3535353535353535353535353535353535353535";

    /// The example key of EIP-155, read the way the service reads its own.
    fn example_key() -> SettlerKey {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        std::fs::write(&path, "46".repeat(32)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        SettlerKey::from_secret(&secrets::load(&path).unwrap()).unwrap()
    }

    fn settle_tx(nonce: u64, gas_price: u128) -> LegacyTx {
        LegacyTx {
            nonce,
            gas_price,
            gas_limit: 200_000,
            to: TO.parse().unwrap(),
            value: 0,
            data: abi::settle(
                &keccak256(b"nonce-1"),
                ChainId::new(97).unwrap(),
                &"0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
                    .parse()
                    .unwrap(),
                TokenAmount::new(1).unwrap(),
            ),
        }
    }

    /// The example printed in EIP-155 itself.
    #[test]
    fn the_signed_bytes_are_those_of_eip_155() {
        let tx = LegacyTx {
            nonce: 9,
            gas_price: 20_000_000_000,
            gas_limit: 21_000,
            to: TO.parse().unwrap(),
            value: 1_000_000_000_000_000_000,
            data: Vec::new(),
        };
        assert_eq!(
            hex::encode(tx.signing_hash(1)),
            "daf5a779ae972f972197303d7b574746c7ef83eadac0f2791ad23db92e4c8e53"
        );
        assert_eq!(
            hex::encode(tx.sign_for(1, &example_key()).unwrap().raw),
            "f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a7640000\
             8025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276\
             a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83"
        );
    }

    /// `cast mktx --legacy` of Foundry v1.11.0 with the same key and fields. The data is longer
    /// than 55 bytes, the nonces cover zero and two bytes, and v covers one and two bytes.
    #[test]
    fn a_payout_is_signed_as_cast_signs_it() {
        let data = hex::encode(settle_tx(0, 0).data);
        let key = example_key();
        for (id, tx, start, end) in [
            (
                97,
                settle_tx(0, 1_000_000_000),
                "f8ea80843b9aca00",
                "81e5a0f8fecfc2ff1dd9f10605b4a2aaae63770d154f0ec2df4a81a590a19846859c38\
                 a011ed60309ce8651dbc939362eb311301280d35d9250e5f83130fd19c121afff9",
            ),
            (
                31337,
                settle_tx(300, 1),
                "f8e982012c01",
                "82f4f5a0ac92a76b98b040f026dfd9ed506eedfab5be21b422009c2d5418a46601674380\
                 a005413762541e5a5578b5ee2eb22e21b6a4d66c2e0b99c806a84bd913bb394d77",
            ),
        ] {
            let signed = tx.sign(ChainId::new(id).unwrap(), &key).unwrap();
            let expected = format!("{start}83030d4094{}80b884{data}{end}", &TO[2..]);
            assert_eq!(hex::encode(&signed.raw), expected);
            assert_eq!(signed.hash, keccak256(&signed.raw));
        }
    }

    #[test]
    fn the_signature_recovers_to_the_settler_on_its_own_chain_only() {
        let key = example_key();
        for nonce in 0..32 {
            let tx = settle_tx(nonce, 1);
            let signature = key.sign(tx.signing_hash(97)).unwrap();
            let compact = [signature.r, signature.s].concat();
            let id = RecoveryId::from_u8_masked(signature.y_parity);
            let signature = RecoverableSignature::from_compact(&compact, id).unwrap();
            let signer = |chain_id| {
                let digest = Message::from_digest(tx.signing_hash(chain_id));
                signature.recover(digest).ok().and_then(|k| address_of(&k))
            };
            assert_eq!(signer(97), Some(key.address()));
            assert_ne!(signer(31337), Some(key.address()));
        }
    }

    /// Examples of the RLP definition.
    #[test]
    fn rlp_follows_its_definition() {
        assert_eq!(string(b""), [0x80]);
        assert_eq!(string(&[0]), [0]);
        assert_eq!(string(&[0x7f]), [0x7f]);
        assert_eq!(string(&[0x80]), [0x81, 0x80]);
        assert_eq!(string(b"dog"), [0x83, b'd', b'o', b'g']);
        assert_eq!(string(&[1; 55])[..2], [0xb7, 1]);
        assert_eq!(string(&[1; 56])[..3], [0xb8, 56, 1]);
        assert_eq!(string(&[1; 1024])[..4], [0xb9, 4, 0, 1]);
        assert_eq!(prefix(0xc0, 55), [0xf7]);
        assert_eq!(prefix(0xc0, 256), [0xf9, 1, 0]);
        assert_eq!(uint(0), [0x80]);
        assert_eq!(uint(15), [0x0f]);
        assert_eq!(uint(1024), [0x82, 4, 0]);
        // A signature word with leading zeros, which happens once in 256.
        assert_eq!(integer(&[0, 0, 1, 0]), [0x82, 1, 0]);
    }
}
