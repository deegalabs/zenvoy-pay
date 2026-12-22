//! Reads the workspace's own files, for the tests that enforce a rule over the whole repository.
#![allow(dead_code)] // each test binary uses a part of it

use std::path::{Path, PathBuf};

use toml::{Table, Value};

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// Every file under `dir` whose name satisfies `want`, build output and dependencies excluded.
pub fn files(dir: &Path, want: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            // Build output lies next to a manifest; `src/target` would be code.
            let output = name == "target" && dir.join("Cargo.toml").exists();
            if !name.starts_with('.') && !output && name != "node_modules" {
                out.extend(files(&path, want));
            }
        } else if want(&name) {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Path relative to the repository root, for messages and allow lists.
pub fn rel(path: &Path) -> String {
    path.strip_prefix(root())
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

/// Every dependency of a manifest with its specification, in any dependency table at any depth
/// (workspace, target, dev, build), by its real crate name when it is renamed.
pub fn dependencies(manifest: &str) -> Vec<(String, Value)> {
    fn collect(table: &Table, out: &mut Vec<(String, Value)>) {
        for (key, value) in table {
            let Value::Table(inner) = value else { continue };
            if key.replace('_', "-").ends_with("dependencies") {
                for (name, spec) in inner {
                    let package = spec.get("package").and_then(Value::as_str);
                    out.push((package.unwrap_or(name).to_owned(), spec.clone()));
                }
            } else {
                collect(inner, out);
            }
        }
    }
    let mut out = Vec::new();
    collect(&manifest.parse().unwrap(), &mut out);
    out
}

/// Contents of a file of the repository.
pub fn read(name: &str) -> String {
    std::fs::read_to_string(root().join(name)).unwrap()
}

/// The packages of a `Cargo.lock` that are not from a registry, with the names they depend on
/// directly. Unlike the manifests, it shows real names whatever renames or replaces a crate.
pub fn local_packages(lock: &str) -> Vec<(String, Vec<String>)> {
    let lock: Table = lock.parse().unwrap();
    let packages = lock["package"].as_array().unwrap().iter();
    packages
        .filter(|p| p.get("source").is_none())
        .map(|p| {
            let depends = p.get("dependencies").and_then(Value::as_array);
            // An entry is `name`, or `name version` when the lock holds more than one.
            let name = |d: &Value| d.as_str().unwrap().split(' ').next().unwrap().to_owned();
            let depends = depends.into_iter().flatten().map(name).collect();
            (p["name"].as_str().unwrap().to_owned(), depends)
        })
        .collect()
}

/// The Rust code that ships: every source under `crates/`, without `crates/*/tests`, unit
/// test modules and comment lines. A test module must be written as `#[cfg(test)]\nmod tests {`
/// and end with a closing brace in the first column; code after it is kept. Other attributes may
/// stand between those two lines. Unit tests in a file of their own count as shipped code.
pub fn product_sources() -> Vec<(String, String)> {
    let sources: Vec<_> = files(&root().join("crates"), &|n| n.ends_with(".rs"))
        .into_iter()
        .map(|p| (rel(&p), std::fs::read_to_string(&p).unwrap()))
        // `crates/<name>/tests`; a module called `tests` under `src` is still read.
        .filter(|(p, _)| p.split('/').nth(2) != Some("tests"))
        .map(|(p, src)| (p, product_part(&src)))
        .collect();
    assert!(
        sources.iter().any(|(p, _)| p == "crates/core/src/tls.rs"),
        "the scan found no sources"
    );
    sources
}

pub fn product_part(src: &str) -> String {
    let marker = "#[cfg(test)]\n";
    let mut lines = src
        .match_indices(marker)
        .filter(|(at, _)| *at == 0 || src[..*at].ends_with('\n'));
    let module = lines.find_map(|(at, _)| {
        let mut rest = &src[at + marker.len()..];
        while rest.starts_with("#[") {
            rest = rest.split_once('\n')?.1;
        }
        Some((at, rest.strip_prefix("mod tests {")?))
    });
    let kept = match module {
        Some((at, rest)) => {
            let end = if rest.starts_with('}') { "}" } else { "\n}\n" };
            let after = rest.split_once(end).map_or("", |(_, a)| a);
            format!("{}{after}", &src[..at])
        }
        None => src.to_owned(),
    };
    kept.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}
