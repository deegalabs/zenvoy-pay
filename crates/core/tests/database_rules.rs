//! A database file is opened in one place, so the checks on its directory cannot be passed by.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

/// The calls that open a database file through the libraries of this workspace. A statement that
/// opens one from SQL is not in this list.
const OPENS: [&str; 4] = [
    "Connection::open",
    "sqlite3_open",
    "for_path(",
    "open_with_flags",
];

fn opens(source: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap_or_default();
        if OPENS.iter().any(|open| code.contains(open)) {
            found.push(at + 1);
        }
    }
    found
}

#[test]
fn a_database_is_opened_in_one_place() {
    let mut found = Vec::new();
    for (path, source) in common::product_sources() {
        for line in opens(&source) {
            found.push(format!("{path}:{line}"));
        }
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("crates/facilitator/src/db.rs:"),
        "{found:?}"
    );
}

#[test]
fn the_scan_sees_each_way_to_open_a_database() {
    let source = "\
        let a = Connection::open(path)?;\n\
        let b = rusqlite::Connection::open_with_flags(path, flags)?;\n\
        // Connection::open(path) in a comment\n\
        let c = Connection::open_in_memory()?;\n\
        let d = WalletDb::for_path(path, params, clock, rng)?;\n\
        unsafe { ffi::sqlite3_open_v2(name, &mut db, flags, null()) };\n\
        let e = conn.open_table()?;\n";
    assert_eq!(opens(source), [1, 2, 4, 5, 6]);
}
