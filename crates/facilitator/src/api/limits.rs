//! How many calls a merchant, and an address that calls, may make. Counted in this process: a
//! restart forgets it.

use std::collections::HashMap;
use std::hash::Hash;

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
}

/// For each caller, when its bucket is full again.
pub(super) struct Buckets<K> {
    limit: Limit,
    full_at_ms: HashMap<K, u64>,
}

impl<K: Eq + Hash> Buckets<K> {
    pub(super) fn new(limit: Limit) -> Self {
        Self {
            limit,
            full_at_ms: HashMap::new(),
        }
    }

    /// Takes one call of `key`, or nothing when it has none left.
    pub(super) fn take(&mut self, key: K, now_ms: u64) -> bool {
        let latest = now_ms.saturating_add(self.limit.whole_ms());
        let full = self.full_at_ms.get_mut(&key).map_or(now_ms, |full| {
            // Never more than a whole bucket away, and kept so: a clock that was set back blocks
            // nobody for longer.
            *full = latest.min(*full);
            now_ms.max(*full)
        });
        let after = full.saturating_add(self.limit.every_ms);
        if after > latest {
            return false;
        }
        // A full bucket is the same as none.
        self.full_at_ms.retain(|_, full| *full > now_ms);
        self.full_at_ms.insert(key, after);
        true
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
    fn a_bucket_that_is_full_again_takes_no_memory() {
        let mut limit = Buckets::new(TWO);
        for n in 0..50 {
            assert!(limit.take(n, NOW + 10_000 * n));
        }
        assert_eq!(limit.full_at_ms.len(), 1);
    }
}
