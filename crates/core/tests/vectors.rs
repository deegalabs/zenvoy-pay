//! Loads the vendored x402 vectors. Checking this service's own challenges against them comes
//! with the seller-side types (M4).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

use serde_json::Value;

const COMMIT: &str = "2ac392797609031090a56335c385b3e3009a5d57";

fn check(vector: &Value) -> Result<(), String> {
    let text = |p: &str| vector.pointer(p).and_then(Value::as_str);
    if text("/source/commit") != Some(COMMIT) {
        return Err(format!("source.commit is not {COMMIT}"));
    }
    if text("/source/repository").is_none() || text("/source/path").is_none() {
        return Err("source names no repository or path".to_owned());
    }
    if !vector["body"].is_object() {
        return Err("no body".to_owned());
    }
    match text("/kind") {
        Some("settlement") => Ok(()),
        Some("challenge")
            if text("/expect") == Some("payable") || text("/expect/refused").is_some() =>
        {
            Ok(())
        }
        other => Err(format!("kind {other:?} without a valid expect")),
    }
}

#[test]
fn every_vector_loads_and_names_its_source_commit() {
    let dir = common::root().join("spec/vectors/x402");
    let files = common::files(&dir, &|n| n.ends_with(".json"));
    assert_eq!(files.len(), 24, "the vector set changed");
    for path in files {
        let vector: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        check(&vector).unwrap_or_else(|e| panic!("{}: {e}", common::rel(&path)));

        let mut unnamed = vector.clone();
        unnamed["source"].as_object_mut().unwrap().remove("commit");
        assert!(check(&unnamed).is_err());
    }
}
