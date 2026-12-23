//! A database file is opened in two places, one for each database, and each takes the path of
//! its file from the data directory, so the checks on that directory cannot be passed by.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

/// The invoice database.
const DB: &str = "crates/facilitator/src/db.rs";
/// The wallet database.
const WALLET: &str = "crates/zcash-watch/src/wallet.rs";

/// How the source names a way to open, or to write, a database file by its path: the calls of
/// the libraries of this workspace, the statements that do it from SQL, and another name for the
/// type whose calls are in this list. Each is looked for in the code without its white space, so
/// a call split over lines is seen; the last column says whether the case of letters counts.
const OPENS: &[(&str, bool)] = &[
    ("Connection::open", true),
    ("open_with_flags", true),
    ("sqlite3_open", true),
    ("for_path(", true),
    (".backup(", true),
    (".restore(", true),
    ("Connectionas", true),
    ("=Connection;", true),
    ("=rusqlite::Connection;", true),
    ("attach", false),
    ("vacuuminto", false),
];

/// The one use each database makes of the list, as the code has it without white space: the
/// path comes from the data directory and a link is not followed.
const USES: &[(&str, &str)] = &[
    (
        DB,
        "|OpenFlags::SQLITE_OPEN_NOFOLLOW;Ok(Connection::open_with_flags(dir.file(name)?,flags)?)",
    ),
    (
        WALLET,
        "|OpenFlags::SQLITE_OPEN_NOFOLLOW;Ok(Connection::open_with_flags(dir.file(FILE)?,flags)?)",
    ),
];

/// The code of `source` without comments and white space, and the line of each of its bytes.
fn code(source: &str) -> (String, Vec<usize>) {
    let (mut code, mut lines) = (String::new(), Vec::new());
    for (at, line) in source.lines().enumerate() {
        let kept = line.split("//").next().unwrap_or_default();
        for c in kept.chars().filter(|c| !c.is_whitespace()) {
            code.push(c);
            lines.resize(code.len(), at + 1);
        }
    }
    (code, lines)
}

/// The lines of `source` at which a way to open a database by its path starts.
fn opens(source: &str) -> Vec<usize> {
    let (code, lines) = code(source);
    let lower = code.to_lowercase();
    let mut found = Vec::new();
    for (name, exact) in OPENS {
        let text = if *exact { &code } else { &lower };
        for (at, _) in text.match_indices(name) {
            // One call, named twice in the list.
            let same_call = *name == "open_with_flags" && code[..at].ends_with("Connection::");
            if !same_call {
                found.push(lines[at]);
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

#[test]
fn each_database_is_opened_in_one_place_by_a_path_of_the_data_directory() {
    let mut found = Vec::new();
    for (path, source) in common::product_sources() {
        for _ in opens(&source) {
            found.push(path.clone());
        }
    }
    assert_eq!(found, [DB, WALLET]);
    for (path, call) in USES {
        let (code, _) = code(&common::read(path));
        assert_eq!(code.matches(call).count(), 1, "{path}");
    }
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
        let e = conn.open_table()?;\n\
        let f = BlockDb::for_path(path)?; // a comment after it\n\
        let g = Connection::\n\
            open(path)?;\n\
        let h = rusqlite::Connection\n\
            ::open_with_flags(\n\
                path, flags)?;\n\
        use rusqlite::Connection as Database;\n\
        use rusqlite::{params, Connection\n\
            as Database};\n\
        type Database = Connection;\n\
        type Database = rusqlite::Connection;\n\
        let i = Database::open_with_flags(path, flags)?;\n\
        conn.execute(\"ATTACH DATABASE ?1 AS other\", [path])?;\n\
        conn.execute_batch(\"attach 'other.sqlite' as other\")?;\n\
        conn.execute(\"VACUUM INTO ?1\", [path])?;\n\
        conn.execute(\"vacuum\n\
            into ?1\", [path])?;\n\
        conn.backup(DatabaseName::Main, path, None)?;\n\
        conn\n\
            .restore(DatabaseName::Main, path, none)?;\n\
        let j = Backup::new(&from, &mut to)?;\n\
        let k = self.backup_with(to, tries, wait);\n\
        type Library = WalletDb<Connection, Network>;\n\
        fn id(conn: &Connection) -> i32 {\n";
    assert_eq!(
        opens(source),
        [1, 2, 4, 5, 6, 8, 9, 11, 14, 15, 17, 18, 19, 20, 21, 22, 23, 25, 27]
    );
}
