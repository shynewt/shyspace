//! Which meta keys the crate's source names, so the fixture coverage can
//! ask that each holds something, and a check that every write to `meta`
//! names its key that way.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::Result;

use super::fixture_stores::files_in;

/// The keys of every `*_META` constant in the crate's source, which is how
/// the crate names what it keeps in `meta`. A key ending in `/` starts a
/// family of keys.
pub fn meta_keys_in_the_code() -> Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    for file in crate_sources()? {
        for line in std::fs::read_to_string(&file)?.lines() {
            if let Some((_, rest)) = line.split_once("_META: &str = \"")
                && let Some((key, _)) = rest.split_once('"')
            {
                keys.insert(key.to_owned());
            }
        }
    }
    Ok(keys)
}

/// Parameters that hand `set_meta` its key, which every caller fills with
/// a `*_META` constant.
const KEYS_PASSED_ON: [&str; 1] = ["generation_meta"];

/// The store's own meta methods, which write whatever key their callers,
/// checked here, give them.
const STORE_META_METHODS: [&str; 2] = ["set_meta", "delete_meta"];

/// Each write to `meta` outside tests whose key [`meta_keys_in_the_code`]
/// would miss: a `set_meta` key that isn't a `*_META` constant or a call to
/// a `*_meta` helper, a `*_meta` helper that uses no `*_META` constant, and
/// a raw `INTO meta` statement that names none. An `UPDATE meta` changes
/// only a key already there.
fn meta_writes_named_otherwise() -> Result<Vec<String>> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests");
    let mut unnamed = Vec::new();
    for file in crate_sources()? {
        if file.starts_with(&tests) {
            continue;
        }
        let source = std::fs::read_to_string(&file)?;
        let code = source.split("\nmod tests {").next().unwrap_or_default();
        let place = file.display();
        for after in code.split(".set_meta(").skip(1) {
            let key = after
                .split(',')
                .next()
                .unwrap_or_default()
                .trim()
                .trim_start_matches('&');
            if !is_meta_constant(key) && !is_meta_helper_call(key) && !KEYS_PASSED_ON.contains(&key) {
                unnamed.push(format!("{place}: set_meta({key}, ...)"));
            }
        }
        for (helper, body) in functions_named_meta(code) {
            if !STORE_META_METHODS.contains(&helper) && !body.contains("_META") {
                unnamed.push(format!("{place}: fn {helper}"));
            }
        }
        for (function, statement) in raw_meta_inserts(code) {
            if !STORE_META_METHODS.contains(&function) && !statement.contains("_META") {
                unnamed.push(format!("{place}: {statement}"));
            }
        }
    }
    Ok(unnamed)
}

fn is_meta_constant(name: &str) -> bool {
    name.ends_with("_META")
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn is_meta_helper_call(call: &str) -> bool {
    call.split_once('(').is_some_and(|(name, _)| {
        name.ends_with("_meta")
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    })
}

/// Each function in `code` named `*_meta`, with its body: up to the brace
/// that closes it, at the indent its line starts with.
fn functions_named_meta(code: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("fn ") {
        let rest = &code[at + 3..];
        let name = &rest[..rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len())];
        if !name.ends_with("_meta") {
            continue;
        }
        let line = &code[code[..at].rfind('\n').map_or(0, |newline| newline + 1)..];
        let indent = line.len() - line.trim_start_matches(' ').len();
        let closing = format!("\n{}}}", " ".repeat(indent));
        found.push((name, &rest[..rest.find(&closing).unwrap_or(rest.len())]));
    }
    found
}

/// Each raw `INTO meta` statement in `code`, up to the end of the Rust
/// statement around it, with the name of the function it's in.
fn raw_meta_inserts(code: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    for (at, matched) in code.match_indices("INTO meta") {
        if code[at + matched.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let statement = &code[at..code[at..].find(';').map_or(code.len(), |end| at + end)];
        let function = code[..at].rfind("fn ").map_or("", |fn_at| {
            let rest = &code[fn_at + 3..];
            &rest[..rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len())]
        });
        found.push((function, statement));
    }
    found
}

fn crate_sources() -> Result<Vec<PathBuf>> {
    let files = files_in(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))?;
    Ok(files
        .into_iter()
        .filter(|file| file.extension().is_some_and(|extension| extension == "rs"))
        .collect())
}

#[test]
fn every_meta_key_is_named_by_a_meta_constant() {
    assert_eq!(
        meta_writes_named_otherwise().unwrap(),
        Vec::<String>::new(),
        "name each meta key with a *_META constant, so the fixture coverage sees it"
    );
}
