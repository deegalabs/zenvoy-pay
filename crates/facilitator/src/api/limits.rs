//! How many calls a merchant, and an address that calls, may make, and how often a call may ask the
//! chain. Counted in this process: a restart forgets it.

use std::collections::HashMap;
use std::hash::Hash;

use super::Timing;
use crate::merchant::MerchantId;
use crate::verify::{MAX_TRANSACTIONS, MOST_TRANSACTIONS};

/// What one look at an invoice asks for: its payments, as far as each may be of any amount, and one
/// transaction that a proof names.
const ONE_LOOK: u32 = MAX_TRANSACTIONS as u32 + 1;

/// `burst` calls at once, and one more for each `every_ms` that passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub burst: u32,
    pub every_ms: u64,
}

impl Limit {
    /// The time a bucket that is empty needs to be full again.
    fn whole_ms(self) -> u64 {
        u64::from(self.burst).saturating_mul(self.every_ms)
    }

    /// Half as many, at once and with time.
    fn half(self) -> Self {
        Self {
            burst: self.burst / 2,
            every_ms: self.every_ms.saturating_mul(2),
        }
    }
}

/// For each caller, when its bucket is full again.
pub(super) struct Buckets<K> {
    limit: Limit,
    full_at_ms: HashMap<K, u64>,
}

impl<K: Copy + Eq + Hash> Buckets<K> {
    pub(super) fn new(limit: Limit) -> Self {
        Self {
            limit,
            full_at_ms: HashMap::new(),
        }
    }

    /// Takes one call of `key`, or nothing when it has none left.
    pub(super) fn take(&mut self, key: K, now_ms: u64) -> bool {
        self.take_all(key, 1, now_ms)
    }

    /// Whether `key` has `count` left.
    fn has(&mut self, key: K, count: u32, now_ms: u64) -> bool {
        self.after(key, count, now_ms).is_some()
    }

    /// Takes `count` of `key`, or nothing when it has fewer left.
    fn take_all(&mut self, key: K, count: u32, now_ms: u64) -> bool {
        let Some(after) = self.after(key, count, now_ms) else {
            return false;
        };
        // A full bucket is the same as none.
        self.full_at_ms.retain(|_, full| *full > now_ms);
        if after > now_ms {
            self.full_at_ms.insert(key, after);
        }
        true
    }

    /// When the bucket of `key` is full again after `count` more, or `None` when it has fewer.
    fn after(&mut self, key: K, count: u32, now_ms: u64) -> Option<u64> {
        let latest = now_ms.saturating_add(self.limit.whole_ms());
        let full = self.full_at_ms.get_mut(&key).map_or(now_ms, |full| {
            // Never more than a whole bucket away, and kept so: a clock that was set back blocks
            // nobody for longer.
            *full = latest.min(*full);
            now_ms.max(*full)
        });
        let taken = u64::from(count).saturating_mul(self.limit.every_ms);
        Some(full.saturating_add(taken)).filter(|after| *after <= latest)
    }
}

/// The questions about transactions that calls may ask the chain. Each one comes from here, before it
/// is asked.
pub(super) struct Questions {
    /// The half of [`Timing::questions`] that is not left to the watcher.
    of_all: Buckets<()>,
    /// One merchant has at most half of that, so its calls leave some for every other.
    of_merchant: Buckets<MerchantId>,
    /// What each merchant may take out of the last half of `of_all`, which is kept for the ones that
    /// ask seldom: enough for one look, and then a fourth of what the merchant has with time. So two
    /// merchants that ask all the time leave some for a third.
    of_reserve: Buckets<MerchantId>,
    reserve: u32,
    named_of_merchant: Buckets<MerchantId>,
    /// By the row of the invoice.
    named_of_invoice: Buckets<i64>,
    /// What an invoice needs left in its merchant's bucket when a transaction was read for it before:
    /// the half below it is for the first one of each invoice.
    again: u32,
}

impl Questions {
    /// Or the questions that a merchant would have, when they are too few for an invoice that holds
    /// [`MOST_TRANSACTIONS`]: it could never be served.
    pub(super) fn new(timing: &Timing) -> Result<Self, u32> {
        let of_all = timing.questions.half();
        let of_merchant = of_all.half();
        if of_merchant.burst as usize <= MOST_TRANSACTIONS {
            return Err(of_merchant.burst);
        }
        let of_reserve = Limit {
            burst: ONE_LOOK,
            every_ms: of_merchant.every_ms.saturating_mul(4),
        };
        Ok(Self {
            of_all: Buckets::new(of_all),
            of_merchant: Buckets::new(of_merchant),
            of_reserve: Buckets::new(of_reserve),
            reserve: of_all.half().burst,
            named_of_merchant: Buckets::new(timing.named_per_merchant),
            named_of_invoice: Buckets::new(timing.named_per_invoice),
            again: timing.named_per_merchant.half().burst + 1,
        })
    }

    /// Whether the `count` stored payments of an invoice may be read. All of them or none: with one
    /// that is not read nothing is served. A budget that refuses them takes nothing from another.
    pub(super) fn take_stored(&mut self, merchant: MerchantId, count: usize, now_ms: u64) -> bool {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        if count == 0 {
            return true;
        }
        let above = count.saturating_add(self.reserve);
        let is_there =
            self.of_merchant.has(merchant, count, now_ms) && self.of_all.has((), count, now_ms);
        is_there
            && (self.of_all.has((), above, now_ms)
                || self.of_reserve.take_all(merchant, count, now_ms))
            && self.of_merchant.take_all(merchant, count, now_ms)
            && self.of_all.take_all((), count, now_ms)
    }

    /// Whether one more transaction that a proof names may be read for this invoice of the merchant.
    /// A limit that refuses it takes nothing from another.
    pub(super) fn take_named(&mut self, merchant: MerchantId, invoice: i64, now_ms: u64) -> bool {
        let is_first =
            self.named_of_invoice
                .has(invoice, self.named_of_invoice.limit.burst, now_ms);
        let left = if is_first { 1 } else { self.again };
        let is_there = self.named_of_merchant.has(merchant, left, now_ms)
            && self.named_of_invoice.has(invoice, 1, now_ms);
        is_there
            && self.take_stored(merchant, 1, now_ms)
            && self.named_of_merchant.take(merchant, now_ms)
            && self.named_of_invoice.take(invoice, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: Limit = Limit {
        burst: 2,
        every_ms: 1_000,
    };
    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn a_caller_gets_its_burst_and_then_one_call_at_a_time() {
        let mut limit = Buckets::new(TWO);
        let mut take = |caller: i64, at: u64| limit.take(caller, at);
        assert!(take(1, NOW) && take(1, NOW));
        assert!(!take(1, NOW) && !take(1, NOW + 999));
        // Another caller has a bucket of its own.
        assert!(take(2, NOW + 999));
        // A call that was refused took nothing.
        assert!(take(1, NOW + 1_000));
        assert!(!take(1, NOW + 1_000));
        // It never holds more than its burst.
        assert!(take(1, NOW + 60_000) && take(1, NOW + 60_000));
        assert!(!take(1, NOW + 60_000));
    }

    #[test]
    fn a_clock_that_was_set_back_blocks_nobody_for_longer_than_a_bucket() {
        let mut limit = Buckets::new(TWO);
        assert!(limit.take(1, NOW) && limit.take(1, NOW));
        let back = NOW - 86_400_000;
        assert!(!limit.take(1, back));
        assert!(limit.take(1, back + 2_000));
    }

    #[test]
    fn a_budget_that_refuses_takes_nothing_from_another() {
        let mut questions = Questions::new(&Timing::default()).unwrap();
        let merchant = MerchantId::from_row_id;
        let mut taken = |n: i64, now: u64| {
            let of = merchant(n);
            (0..61)
                .filter(|_| questions.take_stored(of, 1, now))
                .count()
        };
        let first: Vec<_> = (1..=6).map(|n| taken(n, NOW)).collect();
        assert_eq!(first, [60, 17, 17, 17, 9, 0]);
        // The one that got nothing has all of its own left.
        assert!(questions.of_merchant.has(merchant(6), 60, NOW));
        assert!(questions.of_reserve.has(merchant(6), ONE_LOOK, NOW));
        // Nothing to read needs nothing.
        assert!(questions.take_stored(merchant(6), 0, NOW));
    }

    #[test]
    fn a_bucket_that_is_full_again_takes_no_memory() {
        let mut limit = Buckets::new(TWO);
        for n in 0..50 {
            assert!(limit.take(n, NOW + 10_000 * n));
        }
        assert_eq!(limit.full_at_ms.len(), 1);
    }
}
