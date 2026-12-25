//! The networks this service runs on, as one typed value.
//!
//! Testnets only: another network is a code change here and a new decision record. The rest of the
//! workspace reads [`TESTNET`]; `crates/core/tests/params.rs` fails when the settlement chain id is
//! written anywhere else, when an address is written outside the records it lists, or when a main
//! network is named.

use crate::rate::{Rate, RateError};

/// Every network-dependent value. Non-exhaustive, so another crate cannot build one from
/// parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChainParams {
    pub zcash: ZcashParams,
    pub settlement: SettlementParams,
    pub invoice: InvoiceParams,
    /// The fixed payout rate. An issued invoice keeps the rate it was issued with.
    pub rate: Rate,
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
    /// What the contract was deployed to pay per day at most, in the smallest units of the token. A
    /// copy: the contract's owner can change the contract's value, and this one does not follow.
    pub daily_cap: u128,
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
        daily_cap: 100 * TOKEN,
    },
    invoice: InvoiceParams {
        max_timeout_secs: 300,
        margin_blocks: 120,
        client_retry_window_secs: 120,
    },
    rate: Rate::per_zec(50 * TOKEN),
};

/// One whole token of the testnet deployment, in its smallest units.
const TOKEN: u128 = 10u128.pow(18);

/// A merchant's most per day is at most one part in this many of the contract's day
/// ([`ChainParams::merchant_daily_cap_fits`]).
const MERCHANT_DAYS_PER_CONTRACT_DAY: u128 = 4;

/// Chain id of a development node on this machine (`anvil`). An adapter may sign for it in tests; no
/// network uses it.
pub const LOCAL_CHAIN_ID: u64 = 31_337;

/// How far a reported tip may be above the last block read once the blocks were read up to the tip:
/// as many blocks as one question of the scan asks for. At the block target they take 41 minutes.
pub const MAX_TIP_ABOVE_SCAN: u32 = 99;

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

    /// Whether every block was read in which a payment mined by L becomes deep enough, when `scanned`
    /// is the last block read.
    pub fn scan_passed_depth_after_lifetime(&self, heights: &InvoiceHeights, scanned: u32) -> bool {
        scanned >= heights.lifetime.saturating_add(self.zcash.confirmations)
    }

    /// [`ChainParams::is_deep_enough`], counted to the lower of the reported tip and the last block
    /// read. Without a block read nothing is deep.
    pub fn is_deep_in_the_scan(&self, mined: u32, tip: u32, scanned: Option<u32>) -> bool {
        scanned.is_some_and(|scanned| self.is_deep_enough(mined, tip.min(scanned)))
    }

    /// Whether a reported tip can be true when `scanned` is the last block read and the blocks were
    /// read up to the tip a moment before. [`MAX_TIP_ABOVE_SCAN`] blocks take far longer than that.
    pub fn tip_fits_the_scan(&self, scanned: u32, tip: u32) -> bool {
        tip <= scanned.saturating_add(MAX_TIP_ABOVE_SCAN)
    }

    /// Whether a chain tip that was read at `read_ms` is young enough to issue an invoice at, at
    /// `now_ms`: two block targets at most. A reading that the clock places after now is held to the
    /// same distance, since the clock was then wrong at one of the two.
    pub fn tip_is_recent(&self, read_ms: u64, now_ms: u64) -> bool {
        now_ms.abs_diff(read_ms) <= u64::from(self.zcash.block_target_secs) * 2_000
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

    /// The payout for `zatoshis` at the rate of today, as the decimal text of the smallest units of the
    /// payout token.
    pub fn payout_amount(&self, zatoshis: u64) -> Result<String, RateError> {
        self.rate
            .payout_units(zatoshis)
            .map(|units| units.to_string())
    }

    /// Whether a merchant may be given `zatoshis` as the most it is paid for per day: the payout of
    /// it is at most a quarter of what the contract pays in its day. The days of a merchant and the
    /// day of the contract do not start at the same moment, so two days of one merchant can fall into
    /// one of the contract; half of that day then stays for the others. The cap counts payouts, not
    /// invoices that were issued and never paid. This guards a merchant record against a wrong
    /// number; it knows the contract's value only as deployed.
    pub fn merchant_daily_cap_fits(&self, zatoshis: u64) -> bool {
        self.rate
            .payout_units(zatoshis)
            .is_ok_and(|units| units <= self.settlement.daily_cap / MERCHANT_DAYS_PER_CONTRACT_DAY)
    }

    fn blocks_for(&self, secs: u32) -> u32 {
        secs.div_ceil(self.zcash.block_target_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tip_far_above_the_scan_does_not_fit_it() {
        assert_eq!(MAX_TIP_ABOVE_SCAN * TESTNET.zcash.block_target_secs, 2_475);
        for (scanned, tip, fits) in [
            (1_000, 1_000, true),
            (1_000, 1_099, true),
            (1_000, 1_100, false),
            (1_000, u32::MAX, false),
            (u32::MAX, u32::MAX, true),
        ] {
            assert_eq!(TESTNET.tip_fits_the_scan(scanned, tip), fits, "{tip}");
        }
    }

    #[test]
    fn a_tip_is_recent_for_two_blocks() {
        let now = 1_800_000_000_000;
        for (read, recent) in [
            (now, true),
            (now - 50_000, true),
            (now - 50_001, false),
            (now + 50_000, true),
            (now + 50_001, false),
            (0, false),
            (u64::MAX, false),
        ] {
            assert_eq!(TESTNET.tip_is_recent(read, now), recent, "{read}");
        }
    }

    /// Written out again on purpose: a change of network must also change this test.
    #[test]
    fn the_networks_are_the_two_testnets() {
        assert_eq!(TESTNET.zcash.caip2, "zcash:testnet");
        assert_eq!(TESTNET.zcash.unified_address_prefix, "utest1");
        assert_eq!(TESTNET.zcash.lightwalletd, "https://testnet.zec.rocks:443");
        assert_eq!(TESTNET.settlement.chain_id, 97);
        assert_eq!(TESTNET.settlement.token_decimals, 18);
        assert_eq!(TESTNET.settlement.daily_cap, 100_000_000_000_000_000_000);
        assert_eq!(TESTNET.rate.to_string(), "50000000000000000000");
    }

    #[test]
    fn a_merchant_cap_is_a_quarter_of_the_contract_day_at_most() {
        // 0.5 ZEC pays 25 tokens, a quarter of the 100 of the contract's day.
        assert!(TESTNET.merchant_daily_cap_fits(1));
        assert!(TESTNET.merchant_daily_cap_fits(50_000_000));
        assert!(!TESTNET.merchant_daily_cap_fits(50_000_001));
        assert!(!TESTNET.merchant_daily_cap_fits(100_000_000));
        assert!(!TESTNET.merchant_daily_cap_fits(200_000_000));
        assert!(!TESTNET.merchant_daily_cap_fits(0));
        assert!(!TESTNET.merchant_daily_cap_fits(u64::MAX));

        // Two full days of one merchant inside one day of the contract leave half of it.
        let two_days = 2 * TESTNET.rate.payout_units(50_000_000).unwrap();
        assert_eq!(two_days, TESTNET.settlement.daily_cap / 2);
    }

    /// The same number of zatoshis is another payout at another rate, and the contract's day is
    /// counted in the payout token.
    #[test]
    fn a_merchant_cap_is_measured_at_the_rate_and_the_contract_day_given() {
        let mut dearer = TESTNET;
        dearer.rate = Rate::per_zec(2 * 50_000_000_000_000_000_000);
        assert!(dearer.merchant_daily_cap_fits(25_000_000));
        assert!(!dearer.merchant_daily_cap_fits(25_000_001));
        assert!(!dearer.merchant_daily_cap_fits(50_000_000));

        let mut smaller = TESTNET;
        smaller.settlement.daily_cap /= 2;
        assert!(smaller.merchant_daily_cap_fits(25_000_000));
        assert!(!smaller.merchant_daily_cap_fits(25_000_001));
    }

    #[test]
    fn the_payout_amount_is_the_text_of_the_rate_conversion() {
        assert_eq!(
            TESTNET.payout_amount(123_456_789).unwrap(),
            "61728394500000000000"
        );
        let mut cheaper = TESTNET;
        cheaper.rate = Rate::per_zec(3_000_000_000_000_000_000);
        assert_eq!(
            cheaper.payout_amount(123_456_789).unwrap(),
            "3703703670000000000"
        );
        assert!(TESTNET.payout_amount(0).is_err());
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
        for timeout in [
            TESTNET.invoice.max_timeout_secs,
            1,
            24,
            25,
            26,
            60,
            299,
            301,
            3_600,
        ] {
            let mut p = TESTNET;
            p.invoice.max_timeout_secs = timeout;
            let retry = p.invoice.client_retry_window_secs;
            let (spacing, k) = (p.zcash.block_target_secs, p.zcash.confirmations);
            let deadline = p.payment_deadline(0);
            let after = p.nonce_lifetime(0) - deadline;
            assert!(deadline >= timeout.div_ceil(spacing) + p.invoice.margin_blocks);
            assert!(deadline * spacing >= timeout);
            assert!(after >= (timeout + retry).div_ceil(spacing) + k);
            assert!(after * spacing >= timeout + retry + k * spacing);
        }
    }
}
