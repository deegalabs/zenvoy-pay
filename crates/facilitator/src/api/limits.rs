//! How many calls a merchant, and an address that calls, may make. Counted in this process: a
//! restart forgets it.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;

use crate::merchant::MerchantId;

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
struct Buckets<K> {
    limit: Limit,
    full_at_ms: HashMap<K, u64>,
}

impl<K: Eq + Hash> Buckets<K> {
    fn new(limit: Limit) -> Self {
        Self {
            limit,
            full_at_ms: HashMap::new(),
        }
    }

    /// When the bucket of `key` is full again after one more call at `now_ms`, or `None` when it has
    /// no call left.
    fn after_one(&mut self, key: &K, now_ms: u64) -> Option<u64> {
        let latest = now_ms.saturating_add(self.limit.whole_ms());
        let full = self.full_at_ms.get_mut(key).map_or(now_ms, |full| {
            // Never more than a whole bucket away, and kept so: a clock that was set back blocks
            // nobody for longer.
            *full = latest.min(*full);
            now_ms.max(*full)
        });
        full.checked_add(self.limit.every_ms)
            .filter(|after| *after <= latest)
    }

    fn set(&mut self, key: K, full_at_ms: u64, now_ms: u64) {
        // A full bucket is the same as none.
        self.full_at_ms.retain(|_, full| *full > now_ms);
        self.full_at_ms.insert(key, full_at_ms);
    }
}

pub(super) struct Limits {
    merchants: Buckets<MerchantId>,
    peers: Buckets<IpAddr>,
}

impl Limits {
    pub(super) fn new(merchant: Limit, peer: Limit) -> Self {
        Self {
            merchants: Buckets::new(merchant),
            peers: Buckets::new(peer),
        }
    }

    /// Takes one call from both, or from neither when one of them has none left.
    pub(super) fn take(&mut self, merchant: MerchantId, peer: IpAddr, now_ms: u64) -> bool {
        let of_merchant = self.merchants.after_one(&merchant, now_ms);
        let of_peer = self.peers.after_one(&peer, now_ms);
        let (Some(of_merchant), Some(of_peer)) = (of_merchant, of_peer) else {
            return false;
        };
        self.merchants.set(merchant, of_merchant, now_ms);
        self.peers.set(peer, of_peer, now_ms);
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
    const MANY: Limit = Limit {
        burst: 100,
        every_ms: 1,
    };
    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    const THERE: IpAddr = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn a_caller_gets_its_burst_and_then_one_call_at_a_time() {
        for (limits, by_merchant) in [
            (Limits::new(TWO, MANY), true),
            (Limits::new(MANY, TWO), false),
        ] {
            let mut limits = limits;
            let mut take = |caller: i64, at: u64| {
                if by_merchant {
                    limits.take(MerchantId(caller), HERE, at)
                } else {
                    let peer = if caller == 1 { HERE } else { THERE };
                    limits.take(MerchantId(1), peer, at)
                }
            };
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
    }

    #[test]
    fn a_call_that_one_limit_refuses_takes_nothing_from_the_other() {
        let mut limits = Limits::new(TWO, TWO);
        let (one, two) = (MerchantId(1), MerchantId(2));
        assert!(limits.take(one, HERE, NOW) && limits.take(one, HERE, NOW));
        // `two` is refused for the address alone, and has both of its calls at another.
        assert!(!limits.take(two, HERE, NOW));
        assert!(limits.take(two, THERE, NOW) && limits.take(two, THERE, NOW));
        assert!(!limits.take(two, THERE, NOW));
    }

    #[test]
    fn a_clock_that_was_set_back_blocks_nobody_for_longer_than_a_bucket() {
        let mut limits = Limits::new(TWO, MANY);
        let merchant = MerchantId(1);
        assert!(limits.take(merchant, HERE, NOW) && limits.take(merchant, HERE, NOW));
        let back = NOW - 86_400_000;
        assert!(!limits.take(merchant, HERE, back));
        assert!(limits.take(merchant, HERE, back + 2_000));
    }

    #[test]
    fn a_bucket_that_is_full_again_takes_no_memory() {
        let mut limits = Limits::new(TWO, TWO);
        for n in 0..50 {
            let at = NOW + 10_000 * n;
            assert!(limits.take(MerchantId(n as i64), HERE, at));
        }
        assert_eq!(limits.merchants.full_at_ms.len(), 1);
        assert_eq!(limits.peers.full_at_ms.len(), 1);
    }
}
