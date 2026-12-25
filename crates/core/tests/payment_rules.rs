//! A payment reaches an invoice in one way (`spec/v1.md` rules V3 and V4, section 3).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

const DB: &str = "crates/facilitator/src/db.rs";
const INVOICE: &str = "crates/facilitator/src/invoice.rs";
const VERIFY: &str = "crates/facilitator/src/verify.rs";
const WATCH: &str = "crates/facilitator/src/watch.rs";

/// What the shipped code may hold, and the files that hold it once each. The text is looked for
/// without white space.
const ONCE: &[(&str, &[&str])] = &[
    ("check_payment(", &[INVOICE]),
    ("transition(", &[INVOICE]),
    ("memo::pays(", &[VERIFY]),
    ("==*terms.receiver", &[VERIFY]),
    ("decide(", &[VERIFY]),
    ("INTOpayment", &[INVOICE]),
    ("UPDATEpayment", &[INVOICE]),
    ("INTOreview(", &[INVOICE]),
    ("UPDATEinvoice", &[DB, INVOICE, VERIFY]),
    ("UPDATEinvoiceSETstate", &[INVOICE]),
    ("UPDATEinvoiceSETserved_at_ms", &[VERIFY]),
    ("UPDATEinvoiceSETrefused_at_ms", &[DB]),
    ("refused_at_msIS", &[DB]),
    ("INTOreported", &[WATCH]),
    ("INTOdetection", &[WATCH]),
    ("DELETEFROMdetection", &[WATCH]),
    ("INTOlisted", &[WATCH]),
    ("DELETEFROMlisted", &[WATCH]),
    ("UPDATEscanSETscanned_height", &[WATCH]),
];

#[test]
fn a_payment_is_checked_and_applied_in_one_place() {
    let sources: Vec<(String, String)> = common::product_sources()
        .into_iter()
        .map(|(path, source)| (path, source.split_whitespace().collect()))
        .collect();
    for (text, places) in ONCE {
        let mut found = Vec::new();
        for (path, code) in &sources {
            for (at, _) in code.match_indices(text) {
                let before = &code[..at];
                // A definition, or a longer name.
                let other = before.ends_with("fn") || before.ends_with(['_', '.']);
                if !other {
                    found.push(path.as_str());
                }
            }
        }
        assert_eq!(found, *places, "{text}");
    }
}
