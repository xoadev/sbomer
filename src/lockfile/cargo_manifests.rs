//! The `Cargo.toml` files beside a `Cargo.lock`, which say what the lockfile does not: which dependencies of the
//! project's own crates are only for development or for the build. What is not sure is taken as shipping.

use super::Directory;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use toml::{Table, Value};

const MANIFEST: &str = "Cargo.toml";

/// For each of the project's own crates, the names of the crates that it asks for only for development or the build.
pub type NotShipped = BTreeMap<String, HashSet<String>>;

/// An error says why it cannot be known.
pub fn not_shipped(directory: &Directory, own: &BTreeSet<&str>) -> Result<NotShipped, String> {
    if own.is_empty() {
        return Ok(NotShipped::new());
    }
    let root = read(directory, "")?;
    let inherited = table(&root, &["workspace", "dependencies"]).cloned().unwrap_or_default();
    let mut found: BTreeMap<String, Vec<HashSet<String>>> = BTreeMap::new();
    let mut unread = None;
    let mut seen = HashSet::new();
    let mut pending = members(directory, &root);
    pending.push(String::new());
    while let Some(path) = pending.pop() {
        if !seen.insert(directory.resolved(&path)) {
            continue;
        }
        let manifest = match read(directory, &path) {
            Ok(manifest) => manifest,
            Err(error) => {
                unread.get_or_insert(error);
                continue;
            }
        };
        let paths = dependencies(&manifest).filter_map(|(_, _, value)| value.get("path"));
        pending.extend(paths.filter_map(Value::as_str).map(|dependency| joined(&path, dependency)));
        if path.is_empty() {
            let patches = table(&manifest, &["patch"]).into_iter().flat_map(Table::values).filter_map(Value::as_table);
            let shared = patches.flat_map(Table::values).chain(inherited.values());
            pending.extend(shared.filter_map(|value| value.get("path")?.as_str()).map(str::to_owned));
        }
        if let Some(name) = table(&manifest, &["package"]).and_then(|package| package.get("name")?.as_str()) {
            found.entry(name.to_owned()).or_default().push(only_for_development(&manifest, &inherited));
        }
    }
    let of = |name: &&str| match found.get(*name).map(Vec::as_slice) {
        Some([one]) => Ok(((*name).to_owned(), one.clone())),
        Some(_) => Err(format!("several {MANIFEST} files are of `{name}`")),
        None => Err(unread.clone().unwrap_or_else(|| format!("the {MANIFEST} of `{name}` was not found"))),
    };
    own.iter().map(of).collect()
}

fn read(directory: &Directory, path: &str) -> Result<Table, String> {
    let file = joined(path, MANIFEST);
    let manifest = directory
        .read(&file)
        .and_then(|text| text.parse().map_err(|error: toml::de::Error| error.message().to_owned()));
    manifest.map_err(|error| format!("{file}: {error}"))
}

fn joined(directory: &str, path: &str) -> String {
    if directory.is_empty() { path.to_owned() } else { format!("{directory}/{path}") }
}

fn table<'table>(within: &'table Table, path: &[&str]) -> Option<&'table Table> {
    path.iter().try_fold(within, |table, key| table.get(*key)?.as_table())
}

/// The directories of the workspace's members, with the patterns replaced by what they match. A pattern that is not
/// known matches nothing, and then the crate's manifest is missing.
fn members(directory: &Directory, root: &Table) -> Vec<String> {
    let members = table(root, &["workspace"]).and_then(|workspace| workspace.get("members")?.as_array());
    let patterns = members.into_iter().flatten().filter_map(Value::as_str);
    let expand = |pattern: &str| {
        pattern.trim_end_matches('/').split('/').fold(vec![String::new()], |parents, part| {
            if !part.contains(['*', '?', '[']) {
                return parents.iter().map(|parent| joined(parent, part)).collect();
            }
            let expression = regex::escape(part).replace(r"\*", ".*").replace(r"\?", ".");
            let expression = Regex::new(&format!("^{expression}$")).expect("an escaped name with wildcards");
            let children = |parent: &String| {
                let names = directory.directories(parent).into_iter().filter(|name| expression.is_match(name));
                names.map(|name| joined(parent, &name)).collect::<Vec<_>>()
            };
            parents.iter().flat_map(children).collect()
        })
    };
    // A pattern can match a directory that is no crate.
    let is_crate = |path: &String| directory.read(&joined(path, MANIFEST)).is_ok();
    let is_pattern = |pattern: &str| pattern.contains(['*', '?', '[']);
    patterns
        .flat_map(|pattern| {
            let found = expand(pattern).into_iter();
            found.filter(|path| !is_pattern(pattern) || is_crate(path)).collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Ships,
    Development,
}

/// Each dependency of a manifest, those of a platform included: what it is for, the name it is asked by, and the rest.
fn dependencies(manifest: &Table) -> impl Iterator<Item = (Use, &String, &Value)> {
    let platforms = table(manifest, &["target"]).into_iter().flat_map(Table::values).filter_map(Value::as_table);
    std::iter::once(manifest).chain(platforms).flat_map(|within| {
        let tables = [
            ("dependencies", Use::Ships),
            ("dev-dependencies", Use::Development),
            ("build-dependencies", Use::Development),
        ];
        tables.into_iter().flat_map(|(name, purpose)| {
            let asked = table(within, &[name]).into_iter().flatten();
            asked.map(move |(name, value)| (purpose, name, value))
        })
    })
}

/// The names that a manifest only asks for in `dev-dependencies` or `build-dependencies`. None, when it asks for
/// something that ships and whose name is not known.
fn only_for_development(manifest: &Table, inherited: &Table) -> HashSet<String> {
    let mut shipped = HashSet::new();
    let mut development = HashSet::new();
    for (purpose, key, value) in dependencies(manifest) {
        let is_inherited = value.get("workspace").and_then(Value::as_bool) == Some(true);
        let value = if is_inherited { inherited.get(key) } else { Some(value) };
        // What another crate builds and is then embedded, whatever asks for it.
        let is_artifact = value.is_some_and(|value| value.get("artifact").is_some());
        let name = value.map(|value| value.get("package").and_then(Value::as_str).unwrap_or(key));
        match (purpose, name) {
            (Use::Development, Some(name)) if !is_artifact => {
                development.insert(normalised(name));
            }
            (_, Some(name)) => {
                shipped.insert(normalised(name));
            }
            (Use::Development, None) => {}
            (Use::Ships, None) => return HashSet::new(),
        }
    }
    &development - &shipped
}

/// Cargo takes `a_b` and `a-b` as the same crate.
pub fn normalised(name: &str) -> String {
    name.replace('_', "-")
}
