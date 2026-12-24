//! The invoice states and the payment deadline follow `spec/v1.md` and the vectors that the pay page
//! reads too.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use pay_core::invoice::{ReviewReason, State};
use pay_core::params::TESTNET;
use pay_core::settlement::PayoutState;
use serde_json::Value;

/// Name to (payable, next states).
type Table = BTreeMap<String, (bool, BTreeSet<String>)>;

fn read(path: &str) -> String {
    std::fs::read_to_string(common::root().join(path)).unwrap()
}

fn vectors(name: &str) -> Value {
    serde_json::from_str(&read(&format!("spec/vectors/{name}.json"))).unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn published() -> Table {
    let file = vectors("states");
    let states = file["states"].as_object().unwrap().iter();
    states
        .map(|(name, state)| {
            let next = state["next"].as_array().unwrap().iter().map(text).collect();
            (name.clone(), (state["payable"].as_bool().unwrap(), next))
        })
        .collect()
}

fn in_code() -> Table {
    let states = State::ALL.iter();
    states
        .map(|s| {
            let next = s.next().iter().map(|n| n.name().to_owned()).collect();
            (s.name().to_owned(), (s.is_payable(), next))
        })
        .collect()
}

/// The name inside backticks.
fn quoted(cell: &str) -> String {
    let name = cell.strip_prefix('`').and_then(|c| c.strip_suffix('`'));
    name.unwrap_or_else(|| panic!("no backticks: {cell}"))
        .to_owned()
}

/// The table of section 3: state, entered when, next states, payable.
fn in_spec(spec: &str) -> Table {
    let section = spec.split_once("\n## 3. Invoice states").unwrap().1;
    // A row may be indented or lack its first pipe: the table ends at an empty line.
    let table_on = section.lines().skip_while(|l| !l.starts_with('|'));
    let rows = table_on.skip(2).take_while(|l| !l.trim().is_empty());
    let mut table = Table::new();
    for row in rows {
        let cells: Vec<_> = row
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        let [state, _, next, payable] = cells[..] else {
            panic!("expected four cells: {row}");
        };
        let next = match next {
            "none" => BTreeSet::new(),
            names => names.split(", ").map(quoted).collect(),
        };
        let payable = match payable {
            "yes" => true,
            "no" => false,
            other => panic!("payable is {other:?}"),
        };
        let row_before = table.insert(quoted(state), (payable, next));
        assert!(row_before.is_none(), "{row}");
    }
    table
}

/// Fails when a state that takes no payment leads, in any number of steps, to one that does.
fn never_reopens(table: &Table) -> Result<(), String> {
    for (start, (payable, _)) in table {
        let (mut seen, mut open) = (BTreeSet::new(), vec![start]);
        while let Some(state) = open.pop().filter(|_| !payable) {
            if table[state].0 {
                return Err(format!("{start} leads back to {state}"));
            }
            open.extend(table[state].1.iter().filter(|n| seen.insert(*n)));
        }
    }
    Ok(())
}

#[test]
fn the_states_are_those_of_the_vectors_and_of_the_spec() {
    assert_eq!(in_code(), published());
    assert_eq!(in_spec(&read("spec/v1.md")), published());
}

#[test]
fn every_pair_of_states_follows_the_vectors() {
    let table = published();
    for from in State::ALL {
        for to in State::ALL {
            let allowed = table[from.name()].1.contains(to.name());
            assert_eq!(from.can_become(*to), allowed, "{from} to {to}");
        }
    }
}

/// The marks that depend on how far the chain was read, at each height where one of them may turn.
#[test]
fn the_cap_and_the_watch_follow_the_vectors() {
    let states = &vectors("states")["states"];
    let heights = TESTNET.invoice_heights(1_000);
    let (l, k) = (heights.lifetime, TESTNET.zcash.confirmations);
    let read_to = [
        None,
        Some(heights.deadline),
        Some(l - 1),
        Some(l),
        Some(l + k - 1),
        Some(l + k),
        Some(u32::MAX),
    ];
    for state in State::ALL {
        let holds = |mark: &str, read: Option<u32>| match &*text(&states[state.name()][mark]) {
            "always" => true,
            "never" => false,
            "until_l" => read.is_none_or(|read| read < l),
            "until_l_plus_k" => read.is_none_or(|read| read < l + k),
            other => panic!("{state} is {other:?}"),
        };
        for read in read_to {
            let counts = state.counts_for_cap(&heights, read);
            assert_eq!(counts, holds("counts_for_cap", read), "{state} at {read:?}");
            let watched = state.is_watched(&TESTNET, &heights, read);
            assert_eq!(watched, holds("watched", read), "{state} at {read:?}");
        }
    }
}

/// Every state, those that are not servable too.
#[test]
fn the_states_that_can_be_served_follow_the_vectors() {
    let states = &vectors("states")["states"];
    for state in State::ALL {
        let servable = states[state.name()]["servable"].as_bool().unwrap();
        assert_eq!(state.is_servable(), servable, "{state}");
    }
}

#[test]
fn payment_is_never_reopened() {
    let mut table = published();
    never_reopens(&table).unwrap();

    // The check itself: one edge back, two steps away from a payable state.
    let review = table.get_mut("UNDER_REVIEW").unwrap();
    review.1.insert("CREATED".to_owned());
    assert!(never_reopens(&table).is_err());
}

#[test]
fn the_review_reasons_are_those_of_the_vectors_and_of_the_spec() {
    let file = vectors("states");
    let published: Vec<_> = file["review_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(text)
        .collect();
    let code: Vec<_> = ReviewReason::ALL.iter().map(|r| r.name()).collect();
    assert_eq!(code, published);

    // The numbered list of section 3, whose order decides.
    let spec = read("spec/v1.md");
    let section = spec.split_once("\n## 3. Invoice states").unwrap().1;
    let items = section
        .lines()
        .filter_map(|l| l.trim_start().split_once(". `"));
    let listed: Vec<_> = items
        .filter(|(number, _)| number.parse::<u8>().is_ok())
        .map(|(_, item)| item.split_once('`').unwrap().0)
        .collect();
    assert_eq!(listed, published);
}

#[test]
fn the_contracts_answer_decides_how_a_payout_ends() {
    let after = State::after_payout_answer;
    assert_eq!(after(PayoutState::NotPaid), None);
    assert_eq!(after(PayoutState::PaidAsAsked), Some(State::Settled));
    assert_eq!(
        after(PayoutState::PaidOtherwise),
        Some(State::PayoutMismatch)
    );
    for answer in [PayoutState::PaidAsAsked, PayoutState::PaidOtherwise] {
        let end = after(answer).unwrap();
        assert!(State::Settling.can_become(end));
        assert!(end.next().is_empty(), "{end} is final");
    }
}

#[test]
fn deadlines_follow_the_vectors() {
    let file = vectors("deadline");
    let rows = |name: &str| {
        let rows = file[name].as_array().unwrap().clone();
        assert!(!rows.is_empty(), "{name}");
        rows
    };
    let height = |row: &Value, key: &str| u32::try_from(row[key].as_u64().unwrap()).unwrap();
    let ms = |row: &Value, key: &str| row[key].as_u64().unwrap();
    let is = |row: &Value, key: &str| row[key].as_bool().unwrap();

    for row in rows("heights") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        assert_eq!(heights.deadline, height(&row, "deadline"), "{row}");
        assert_eq!(heights.lifetime, height(&row, "lifetime"), "{row}");
    }
    for row in rows("mined_in_time") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        let answer = heights.mined_in_time(height(&row, "mined"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("proof_accepted") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        let answer = heights.accepts_proof_at(height(&row, "tip"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("served_from_mempool") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        let answer = heights.serves_from_mempool_at(height(&row, "tip"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("scan_passed_deadline") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        let answer = heights.scan_passed_deadline(height(&row, "scanned"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("scan_passed_lifetime") {
        let heights = TESTNET.invoice_heights(height(&row, "issued"));
        let answer = heights.scan_passed_lifetime(height(&row, "scanned"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("deep_enough") {
        let answer = TESTNET.is_deep_enough(height(&row, "mined"), height(&row, "tip"));
        assert_eq!(answer, is(&row, "expected"), "{row}");
    }
    for row in rows("payment_window") {
        let closes = TESTNET.payment_closes_at_ms(ms(&row, "issued_ms"));
        assert_eq!(closes, ms(&row, "closes_ms"), "{row}");
        let open = TESTNET.takes_payment_at(ms(&row, "issued_ms"), ms(&row, "now_ms"));
        assert_eq!(open, is(&row, "open"), "{row}");
    }
}

#[test]
fn the_payout_of_an_amount_follows_the_rate_vectors() {
    use pay_core::rate::{Rate, RateError};

    let file = vectors("rate");
    let case = |v: &Value| {
        let rate: Rate = text(&v["units_per_zec"]).parse().unwrap();
        let zatoshis: u64 = text(&v["zatoshis"]).parse().unwrap();
        rate.payout_units(zatoshis)
    };
    let paid = file["payout"].as_array().unwrap();
    let refused = file["refused"].as_array().unwrap();
    assert!(paid.len() >= 10 && refused.len() >= 8);
    for v in paid {
        let units = case(v).map(|units| units.to_string());
        assert_eq!(units, Ok(text(&v["expected"])), "{v}");
    }
    let mut reasons = BTreeSet::new();
    for v in refused {
        let reason = match case(v) {
            Err(RateError::ZeroAmount) => "zero_amount",
            Err(RateError::AmountTooLarge) => "amount_too_large",
            Err(RateError::ZeroPayout) => "zero_payout",
            Err(RateError::PayoutTooLarge) => "payout_too_large",
            Ok(units) => panic!("{v} pays {units}"),
        };
        assert_eq!(reason, text(&v["reason"]), "{v}");
        reasons.insert(reason);
    }
    assert_eq!(reasons.len(), 4, "a reason has no vector");
}
