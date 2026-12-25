//! What the payments of an invoice say about it (`spec/v1.md` sections 2.4 and 3), at the heights of
//! `spec/vectors/deadline.json`.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use pay_core::invoice::Place::{Gone, Mempool, Mined, NotOnChain};
use pay_core::invoice::ReviewReason::{Dropped, Late, Underpaid};
use pay_core::invoice::{decide, Decision, Facts, Paid, Place, ReviewReason, SumTooLarge, View};
use pay_core::params::TESTNET;

const AMOUNT: u64 = 1_000;
const ISSUED: u32 = 1_000;
/// E and L of an invoice issued at [`ISSUED`], as the vectors have them.
const E: u32 = 1_132;
const L: u32 = 1_152;

/// A payment that was first read before any block was.
fn paid(value_zat: u64, place: Place) -> Paid {
    Paid {
        value_zat: NonZeroU64::new(value_zat).unwrap(),
        place,
        seen_mined: matches!(place, Mined(_)),
        first_seen: None,
    }
}

/// The scan and the tip at one height, no review before.
fn facts(at: u32, payments: &[Paid]) -> Facts<'_> {
    let heights = TESTNET.invoice_heights(ISSUED);
    assert_eq!((heights.deadline, heights.lifetime), (E, L));
    Facts {
        amount_zat: AMOUNT,
        heights,
        decided: Some(at),
        scanned: Some(at),
        tip: Some(at),
        payments,
        last_reason: None,
    }
}

fn answer(facts: &Facts<'_>) -> Decision {
    decide(&TESTNET, facts).unwrap()
}

fn view(at: u32, payments: &[Paid]) -> View {
    answer(&facts(at, payments)).view
}

fn reviewed(at: u32, payments: &[Paid], last: ReviewReason) -> View {
    let facts = Facts {
        last_reason: Some(last),
        ..facts(at, payments)
    };
    answer(&facts).view
}

#[test]
fn an_invoice_expires_only_when_the_scan_passed_l_and_nothing_was_found() {
    assert_eq!(view(E, &[]), View::Nothing);
    assert_eq!(view(L - 1, &[]), View::Nothing);
    assert_eq!(view(L, &[]), View::Expired);
    // The tip is far above, the scan is not.
    let mut behind = facts(L - 1, &[]);
    behind.tip = Some(u32::MAX);
    assert_eq!(answer(&behind).view, View::Nothing);
    // A height that is held keeps it open, whatever the wallet read.
    behind.scanned = Some(u32::MAX);
    assert_eq!(answer(&behind).view, View::Nothing);
    behind.decided = None;
    assert_eq!(answer(&behind).view, View::Nothing);
    // Any payment that was found, on the chain or not.
    for place in [Mined(E), Mined(E + 1), Mempool, NotOnChain, Gone] {
        assert_ne!(view(L, &[paid(1, place)]), View::Expired, "{place:?}");
    }
}

#[test]
fn a_payment_counts_at_e_and_is_late_at_e_plus_1() {
    let at_e = [paid(AMOUNT, Mined(E))];
    let after_e = [paid(AMOUNT, Mined(E + 1))];
    assert_eq!(view(E, &at_e), View::Seen);
    assert_eq!(view(E + 2, &at_e), View::Confirmed);
    assert_eq!(view(L, &at_e), View::Confirmed);
    for at in [E, E + 1, L, L + 100] {
        assert_eq!(view(at, &after_e), View::UnderReview(Late), "{at}");
    }
    // Until the scan passed E a payment mined above it does not say anything yet.
    assert_eq!(view(E - 1, &after_e), View::Unchanged);
    // A late payment completes the amount: still late, also with the first one in time.
    let top_up = [paid(600, Mined(E)), paid(400, Mined(E + 1))];
    assert_eq!(view(E + 1, &top_up), View::UnderReview(Late));
    assert_eq!(answer(&facts(E + 1, &top_up)).received_zat, 600);
}

#[test]
fn a_payment_below_the_height_of_issue_is_in_time() {
    assert_eq!(view(E, &[paid(AMOUNT, Mined(1))]), View::Confirmed);
}

#[test]
fn an_amount_that_is_not_reached_is_underpaid_and_then_under_review() {
    let short = [paid(AMOUNT - 1, Mined(1_100))];
    assert_eq!(view(E - 1, &short), View::Underpaid);
    assert_eq!(view(E, &short), View::UnderReview(Underpaid));
    assert_eq!(view(L, &short), View::UnderReview(Underpaid));
    assert_eq!(view(E - 1, &[paid(1, Mempool)]), View::Underpaid);
    // Mined late and still short.
    let both = [paid(1, Mined(E)), paid(1, Mined(E + 1))];
    assert_eq!(view(E + 1, &both), View::UnderReview(Underpaid));
    // Two in time reach it.
    let two = [paid(AMOUNT - 1, Mined(1_100)), paid(1, Mempool)];
    assert_eq!(view(E - 1, &two), View::Seen);
}

#[test]
fn a_payment_in_the_mempool_counts_until_the_scan_passed_e() {
    let waiting = [paid(AMOUNT, Mempool)];
    assert_eq!(view(E - 1, &waiting), View::Seen);
    assert_eq!(view(E, &waiting), View::UnderReview(Dropped));
}

#[test]
fn a_payment_that_is_not_on_the_chain_is_dropped_when_it_left_the_mempool_too() {
    assert_eq!(view(E - 1, &[paid(AMOUNT, NotOnChain)]), View::Unchanged);
    let gone = [paid(AMOUNT, Gone)];
    assert_eq!(view(E - 1, &gone), View::UnderReview(Dropped));
    for place in [Mempool, NotOnChain, Gone] {
        assert_eq!(
            view(E, &[paid(AMOUNT, place)]),
            View::UnderReview(Dropped),
            "{place:?}"
        );
    }
    // What is left reaches the amount: nothing to review.
    let enough = [paid(AMOUNT, Mined(1_100)), paid(5, Gone)];
    assert_eq!(view(E, &enough), View::Confirmed);
    // Nothing was read yet, so nothing says that E passed; gone is gone.
    let mut unread = facts(E, &gone);
    unread.decided = None;
    assert_eq!(answer(&unread).view, View::UnderReview(Dropped));
}

#[test]
fn the_first_reason_that_is_true_is_given() {
    // Late and dropped, late and underpaid, dropped and underpaid.
    let late = [paid(AMOUNT, Mined(E + 1)), paid(1, Gone)];
    assert_eq!(view(E + 1, &late), View::UnderReview(Late));
    let dropped = [paid(1, Mined(E)), paid(1, Mined(E + 1)), paid(1, Gone)];
    assert_eq!(view(E + 1, &dropped), View::UnderReview(Dropped));
    assert_eq!(view(E + 1, &dropped[..2]), View::UnderReview(Underpaid));
}

#[test]
fn the_last_reason_stays_when_none_is_true() {
    let back = [paid(AMOUNT - 1, Mempool)];
    assert_eq!(reviewed(E - 1, &back, Dropped), View::UnderReview(Dropped));
    let unknown = [paid(AMOUNT, NotOnChain)];
    assert_eq!(reviewed(E - 1, &unknown, Late), View::UnderReview(Late));
    // A reason that is true replaces it, and an amount that is reached ends the review.
    let mined_late = [paid(AMOUNT, Mined(E + 1))];
    assert_eq!(
        reviewed(E + 1, &mined_late, Dropped),
        View::UnderReview(Late)
    );
    let in_time = [paid(AMOUNT, Mined(E))];
    assert_eq!(reviewed(E, &in_time, Dropped), View::Seen);
}

#[test]
fn a_payment_first_found_in_the_mempool_after_e_is_not_found_until_it_is_mined() {
    let found_at = |first_seen, place| Paid {
        first_seen: Some(first_seen),
        ..paid(AMOUNT, place)
    };
    assert_eq!(view(E, &[found_at(E, Mempool)]), View::Nothing);
    assert_eq!(view(L, &[found_at(E, Mempool)]), View::Expired);
    assert_eq!(view(L, &[found_at(E, Gone)]), View::Expired);
    assert_eq!(
        view(L, &[found_at(E, Mined(E + 1))]),
        View::UnderReview(Late)
    );
    // Found before, so it is dropped and not unknown.
    assert_eq!(
        view(E, &[found_at(E - 1, Mempool)]),
        View::UnderReview(Dropped)
    );
    // Mined once and out of its block again: it stays found.
    let mut left_its_block = found_at(E, Mempool);
    left_its_block.seen_mined = true;
    assert_eq!(view(L, &[left_its_block]), View::UnderReview(Dropped));
}

#[test]
fn a_payment_is_confirmed_at_depth_k_of_what_was_read() {
    let payment = [paid(AMOUNT, Mined(1_100))];
    assert_eq!(view(1_100, &payment), View::Seen);
    assert_eq!(view(1_101, &payment), View::Seen);
    assert_eq!(view(1_102, &payment), View::Confirmed);

    let at = |scanned, tip| {
        let facts = Facts {
            scanned,
            tip,
            ..facts(1_101, &payment)
        };
        answer(&facts).view
    };
    // The lower of the tip and the last block read.
    assert_eq!(at(Some(1_100), Some(1_102)), View::Seen);
    assert_eq!(at(Some(1_100), Some(u32::MAX)), View::Seen);
    assert_eq!(at(Some(1_102), Some(1_101)), View::Seen);
    assert_eq!(at(Some(1_102), Some(1_102)), View::Confirmed);
    assert_eq!(at(None, Some(1_102)), View::Seen);
    assert_eq!(at(Some(1_102), None), View::Seen);
}

#[test]
fn a_small_payment_beside_a_deep_one_takes_nothing_from_it() {
    for place in [Mempool, Mined(1_120), Mined(E + 1), NotOnChain, Gone] {
        let both = [paid(AMOUNT, Mined(1_100)), paid(1, place)];
        assert_eq!(view(1_120, &both), View::Confirmed, "{place:?}");
        assert_eq!(view(E + 1, &both), View::Confirmed, "{place:?}");
    }
    // The amount needs both: the shallow one decides.
    let needed = [paid(AMOUNT - 1, Mined(1_100)), paid(1, Mined(1_120))];
    assert_eq!(view(1_121, &needed), View::Seen);
    assert_eq!(view(1_122, &needed), View::Confirmed);
}

#[test]
fn a_late_payment_makes_no_other_one_deep() {
    let both = [paid(AMOUNT, Mempool), paid(AMOUNT, Mined(E + 1))];
    // Blocks were scanned that are not decided yet.
    let mut held = facts(E + 9, &both);
    held.decided = Some(E - 1);
    assert_eq!(answer(&held).view, View::Seen);
}

#[test]
fn a_payment_may_be_served_from_the_mempool_while_the_tip_is_below_e() {
    let serves = |tip, place| {
        let payments = [paid(AMOUNT, place)];
        let facts = Facts {
            tip,
            ..facts(E - 1, &payments)
        };
        answer(&facts).may_serve
    };
    assert!(serves(Some(E - 1), Mempool));
    assert!(!serves(Some(E), Mempool));
    assert!(!serves(None, Mempool));
    // In a block the tip does not matter, E does.
    assert!(serves(Some(E), Mined(E)));
    assert!(!serves(Some(E + 1), Mined(E + 1)));
    assert!(!serves(Some(E - 1), NotOnChain));
    assert!(!serves(Some(E - 1), Gone));
    assert!(!answer(&facts(E - 1, &[])).may_serve);
    assert!(!answer(&facts(E - 1, &[paid(AMOUNT - 1, Mined(E - 1))])).may_serve);
    // Not after the scan passed E, whatever tip is reported.
    let waiting = [paid(AMOUNT, Mempool)];
    let mut late = facts(E, &waiting);
    late.tip = Some(E - 1);
    assert!(!answer(&late).may_serve);
}

#[test]
fn an_invoice_is_served_by_the_first_payment_that_counts_for_it() {
    let first = |tip, payments: &[Paid]| {
        let facts = Facts {
            tip: Some(tip),
            ..facts(E - 1, payments)
        };
        answer(&facts).served_by
    };
    let whole = |place| paid(AMOUNT, place);
    assert_eq!(first(E, &[whole(Mined(E)), whole(Mined(E - 1))]), Some(0));
    // What is dropped, late or not to be served from the mempool any more is passed over.
    for other in [Gone, NotOnChain, Mined(E + 1), Mempool] {
        assert_eq!(first(E, &[whole(other), whole(Mined(E))]), Some(1));
        assert_eq!(first(E, &[whole(other)]), None);
    }
    // One under the amount counts, once they are enough together.
    let part = paid(AMOUNT - 1, Mined(E));
    assert_eq!(first(E, &[part]), None);
    assert_eq!(first(E, &[part, paid(1, Mined(E))]), Some(0));
}

#[test]
fn a_sum_that_does_not_fit_is_an_error() {
    let payments = [paid(u64::MAX, Mined(1_100)), paid(1, Gone)];
    assert_eq!(decide(&TESTNET, &facts(1_100, &payments)), Err(SumTooLarge));
}
