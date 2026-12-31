//! A payment reaches an invoice in one way (`spec/v1.md` rules V3 and V4, section 3).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

const ACCEPTED: &str = "crates/facilitator/src/accepted.rs";
const DB: &str = "crates/facilitator/src/db.rs";
const INVOICE: &str = "crates/facilitator/src/invoice.rs";
const PAYOUT: &str = "crates/facilitator/src/payout.rs";
const VERIFY: &str = "crates/facilitator/src/verify.rs";
const WATCH: &str = "crates/facilitator/src/watch.rs";

/// What the shipped code may hold, and the file of each place that holds it. The text is looked for
/// without white space.
const ONCE: &[(&str, &[&str])] = &[
    ("check_payment(", &[INVOICE]),
    ("transition(", &[INVOICE]),
    ("memo::pays(", &[VERIFY]),
    ("==*terms.receiver", &[VERIFY]),
    ("decide(", &[VERIFY]),
    ("INTOpayment", &[INVOICE]),
    ("UPDATEpayment", &[INVOICE, INVOICE]),
    ("INTOreview(", &[INVOICE]),
    ("UPDATEinvoice", &[DB, INVOICE, VERIFY]),
    ("UPDATEinvoiceSETstate", &[INVOICE]),
    ("UPDATEinvoiceSETserved_at_ms", &[VERIFY]),
    ("UPDATEinvoiceSETrefused_at_ms", &[DB]),
    ("settlement.settle(", &[PAYOUT]),
    ("invoice::payout_move(", &[PAYOUT]),
    ("INTOreported", &[WATCH]),
    ("INTOdetection", &[WATCH]),
    ("DELETEFROMdetection", &[WATCH]),
    ("INTOlisted", &[WATCH]),
    ("DELETEFROMlisted", &[WATCH]),
    ("UPDATElisted", &[WATCH]),
    ("UPDATEscanSETlast_reading", &[INVOICE]),
    ("UPDATEscanSETscanned_height", &[WATCH]),
    // The time of an accepted call, and the reset.
    ("UPDATEaccepted", &[ACCEPTED, ACCEPTED]),
    ("resets=resets+1", &[ACCEPTED]),
    ("INTOused_key", &[ACCEPTED]),
];

/// As [`ONCE`], for a condition on a column: it is also found after the name of a table, and in any
/// case. The text is in lower case.
const CONDITION_ONCE: &[(&str, &[&str])] = &[("refused_at_msis", &[DB])];

/// The file of each place where `text` stands in `sources`, but not right after one of `skipped`.
fn found<'a>(sources: &'a [(String, String)], text: &str, skipped: &[&str]) -> Vec<&'a str> {
    let mut found = Vec::new();
    for (path, code) in sources {
        for (at, _) in code.match_indices(text) {
            let before = &code[..at];
            if !skipped.iter().any(|other| before.ends_with(other)) {
                found.push(path.as_str());
            }
        }
    }
    found
}

#[test]
fn a_payment_is_checked_and_applied_in_one_place() {
    let sources: Vec<(String, String)> = common::product_sources()
        .into_iter()
        .map(|(path, source)| (path, source.split_whitespace().collect()))
        .collect();
    for (text, places) in ONCE {
        // A definition, or a longer name.
        assert_eq!(found(&sources, text, &["fn", "_", "."]), *places, "{text}");
    }
    let in_lower_case: Vec<_> = sources
        .into_iter()
        .map(|(path, code)| (path, code.to_lowercase()))
        .collect();
    for (text, places) in CONDITION_ONCE {
        assert_eq!(found(&in_lower_case, text, &["_"]), *places, "{text}");
    }
}
