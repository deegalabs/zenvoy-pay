//! The networks this service runs on, as one typed value.
//!
//! Testnets only: another network is a code change here and a new decision record. The rest of the
//! workspace reads [`TESTNET`]; `crates/core/tests/params.rs` fails when the settlement chain id is
//! written anywhere else, when an address is written outside the records it lists, or when a main
//! network is named.

/// Every network-dependent value. Non-exhaustive, so another crate cannot build one from
/// parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChainParams {
    pub zcash: ZcashParams,
    pub settlement: SettlementParams,
    pub invoice: InvoiceParams,
}

/// The chain the payer pays on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ZcashParams {
    /// CAIP-2 name, the `network` of a challenge.
    pub caip2: &'static str,
    /// Prefix of a Unified Address on this network.
    pub unified_address_prefix: &'static str,
    /// lightwalletd the watcher reads the chain from.
    pub lightwalletd: &'static str,
    /// Target time between blocks.
    pub block_target_secs: u32,
    /// Depth k a payment needs before its payout is queued. A testnet choice, not a finality
    /// argument.
    pub confirmations: u32,
}

/// The chain the merchant is paid on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SettlementParams {
    pub chain_id: u64,
    /// The deployed settlement contract. `None` on a chain without one.
    pub contract: Option<[u8; 20]>,
    /// The token that contract must pay in (a mock): the adapter does not start otherwise. A payout is sent
    /// to the contract, not to the token. `None` on a chain without one.
    pub token: Option<[u8; 20]>,
    pub token_decimals: u8,
}

/// The one source of the invoice clocks. Heights are derived, never stored as constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvoiceParams {
    /// `maxTimeoutSeconds` of every challenge.
    pub max_timeout_secs: u32,
    /// Blocks added to the payment deadline: a transaction built with librustzcash's default
    /// expiry can still be mined about 120 blocks after it was sent.
    pub margin_blocks: u32,
    /// How long a Zenvoy402 client may still present a proof after `max_timeout_secs`.
    pub client_retry_window_secs: u32,
}

/// The bytes of an address written as 40 hex digits. Text of another form does not compile.
/// The checksum in the case of the letters is not checked.
const fn address(text: &str) -> [u8; 20] {
    let text = text.as_bytes();
    assert!(text.len() == 40, "an address has 40 hex digits");
    let mut bytes = [0; 20];
    let mut at = 0;
    while at < 40 {
        let c = text[at].to_ascii_lowercase();
        assert!(c.is_ascii_hexdigit(), "not a hex digit");
        let digit = if c.is_ascii_digit() {
            c - b'0'
        } else {
            c - b'a' + 10
        };
        bytes[at / 2] = bytes[at / 2] << 4 | digit;
        at += 1;
    }
    bytes
}

/// The two heights stored with an invoice, and every question that is asked of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvoiceHeights {
    /// E, [`ChainParams::payment_deadline`].
    pub deadline: u32,
    /// L, [`ChainParams::nonce_lifetime`].
    pub lifetime: u32,
}

impl InvoiceHeights {
    /// Whether a payment in the block at `mined` still settles.
    pub const fn mined_in_time(&self, mined: u32) -> bool {
        mined <= self.deadline
    }

    /// Whether a proof is still accepted while the chain tip is at `tip`.
    pub const fn accepts_proof_at(&self, tip: u32) -> bool {
        tip <= self.lifetime
    }

    /// Whether a payment that is only in the mempool may be served while the chain tip is at
    /// `tip`. The next block must still be in time.
    pub const fn serves_from_mempool_at(&self, tip: u32) -> bool {
        tip < self.deadline
    }

    /// Whether every block in which a payment is in time was read, when `scanned` is the last
    /// block read.
    pub const fn scan_passed_deadline(&self, scanned: u32) -> bool {
        scanned >= self.deadline
    }

    /// Whether every block up to L was read, when `scanned` is the last block read.
    pub const fn scan_passed_lifetime(&self, scanned: u32) -> bool {
        scanned >= self.lifetime
    }
}

/// The only value of [`ChainParams`]: Zcash testnet and BSC testnet.
pub const TESTNET: ChainParams = ChainParams {
    zcash: ZcashParams {
        caip2: "zcash:testnet",
        unified_address_prefix: "utest1",
        lightwalletd: "https://testnet.zec.rocks:443",
        block_target_secs: 25,
        confirmations: 3,
    },
    settlement: SettlementParams {
        chain_id: 97,
        contract: Some(address("4E4fB71156Fbe863531fc77B44da4071dC87a283")),
        token: Some(address("DD1e1664dC44E4B09F085fF0932fa17836b18cF5")),
        token_decimals: 18,
    },
    invoice: InvoiceParams {
        max_timeout_secs: 300,
        margin_blocks: 120,
        client_retry_window_secs: 120,
    },
};

/// Chain id of a development node on this machine (`anvil`). An adapter may sign for it in tests; no
/// network uses it.
pub const LOCAL_CHAIN_ID: u64 = 31_337;

impl ChainParams {
    /// Payment deadline E: the last height at which a payment of an invoice issued at
    /// `issue_height` still settles.
    pub fn payment_deadline(&self, issue_height: u32) -> u32 {
        issue_height
            .saturating_add(self.blocks_for(self.invoice.max_timeout_secs))
            .saturating_add(self.invoice.margin_blocks)
    }

    /// Nonce lifetime L: the last tip height at which a proof is still accepted. Internal; it is
    /// never sent to a client.
    pub fn nonce_lifetime(&self, issue_height: u32) -> u32 {
        let retry = self
            .invoice
            .max_timeout_secs
            .saturating_add(self.invoice.client_retry_window_secs);
        self.payment_deadline(issue_height)
            .saturating_add(self.blocks_for(retry))
            .saturating_add(self.zcash.confirmations)
    }

    /// Both heights of an invoice issued at `issue_height`.
    pub fn invoice_heights(&self, issue_height: u32) -> InvoiceHeights {
        InvoiceHeights {
            deadline: self.payment_deadline(issue_height),
            lifetime: self.nonce_lifetime(issue_height),
        }
    }

    /// Whether a payment mined at `mined` is deep enough for its payout to be queued while the
    /// chain tip is at `tip`. A payment in the tip block is 1 deep.
    pub fn is_deep_enough(&self, mined: u32, tip: u32) -> bool {
        tip.checked_sub(mined)
            .is_some_and(|above| above.saturating_add(1) >= self.zcash.confirmations)
    }

    /// When the page stops asking for a payment, in Unix milliseconds. The heights above, not this
    /// clock, decide whether a payment settles.
    pub fn payment_closes_at_ms(&self, issued_ms: u64) -> u64 {
        issued_ms.saturating_add(u64::from(self.invoice.max_timeout_secs) * 1_000)
    }

    /// Whether the page may still ask for a payment at `now_ms`.
    pub fn takes_payment_at(&self, issued_ms: u64, now_ms: u64) -> bool {
        now_ms < self.payment_closes_at_ms(issued_ms)
    }

    fn blocks_for(&self, secs: u32) -> u32 {
        secs.div_ceil(self.zcash.block_target_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written out again on purpose: a change of network must also change this test.
    #[test]
    fn the_networks_are_the_two_testnets() {
        assert_eq!(TESTNET.zcash.caip2, "zcash:testnet");
        assert_eq!(TESTNET.zcash.unified_address_prefix, "utest1");
        assert_eq!(TESTNET.zcash.lightwalletd, "https://testnet.zec.rocks:443");
        assert_eq!(TESTNET.settlement.chain_id, 97);
        assert_eq!(TESTNET.settlement.token_decimals, 18);
    }

    #[test]
    fn invoice_heights_follow_the_spec() {
        assert_eq!(TESTNET.payment_deadline(1_000), 1_132);
        assert_eq!(TESTNET.nonce_lifetime(1_000), 1_152);
    }

    #[test]
    fn a_partial_block_counts_as_a_whole_one() {
        let mut p = TESTNET;
        p.invoice.max_timeout_secs = 301;
        assert_eq!(p.payment_deadline(0), 13 + 120);
        assert_eq!(p.nonce_lifetime(0), 13 + 120 + 17 + 3);
    }

    /// S3: a payment sent within `maxTimeoutSeconds` and mined at the deadline still has time to
    /// reach depth k and for the client to present it.
    #[test]
    fn nonce_lifetime_covers_the_timeout_and_the_confirmations() {
        let InvoiceParams {
            max_timeout_secs: timeout,
            client_retry_window_secs: retry,
            ..
        } = TESTNET.invoice;
        let spacing = TESTNET.zcash.block_target_secs;
        let deadline = TESTNET.payment_deadline(0);
        let after = TESTNET.nonce_lifetime(0) - deadline;
        assert!(deadline * spacing >= timeout);
        assert!(after * spacing >= timeout + retry + TESTNET.zcash.confirmations * spacing);
    }
}
