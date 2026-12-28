use crate::Outcome;
use crate::config::{Config, FILE, Reference, Target};
use crate::problem::{Kind, Problem};
use crate::reference::{self, Position, Version};
use serde::Serialize;
use std::fmt::Write;
use std::path::Path;

/// Of the JSON: what reads it checks it, and it changes only when something is renamed or removed.
const FORMAT: u32 = 1;

#[derive(Serialize)]
struct Listing {
    format: u32,
    components: Vec<Component>,
    problems: Vec<Problem>,
}

#[derive(Serialize)]
struct Component {
    name: String,
    lockfiles: Vec<String>,
    versions: Vec<Row>,
}

#[derive(Serialize)]
struct Row {
    name: String,
    version: String,
    file: String,
    positions: Vec<Position>,
}

pub fn run(root: &Path, config: &Config, json: bool) -> Outcome {
    let listing = listing(root, config);
    let problems = !listing.problems.is_empty();
    if json {
        let stdout = serde_json::to_string_pretty(&listing).expect("a listing is only text and numbers") + "\n";
        return Outcome { stdout, stderr: String::new(), problems };
    }
    let stderr = listing.problems.iter().map(|problem| format!("{problem}\n")).collect();
    Outcome { stdout: listing.table(), stderr, problems }
}

fn listing(root: &Path, config: &Config) -> Listing {
    let mut listing = Listing { format: FORMAT, components: Vec::new(), problems: Vec::new() };
    for component in &config.components {
        let mut listed = Component { name: component.name.clone(), lockfiles: Vec::new(), versions: Vec::new() };
        for reference in &component.references {
            match (reference::read(root, reference), &reference.target) {
                (Err(reason), _) => listing.problems.push(broken(reference, &reason)),
                (Ok(_), Target::Lockfile) => listed.lockfiles.push(reference.file.clone()),
                (Ok(versions), Target::Version { name, .. }) => {
                    listed.versions.extend(versions.into_iter().map(|Version { text, positions }| Row {
                        name: name.clone(),
                        version: text,
                        file: reference.file.clone(),
                        positions,
                    }));
                }
            }
        }
        listing.components.push(listed);
    }
    listing
}

fn broken(reference: &Reference, reason: &str) -> Problem {
    Problem {
        kind: Kind::BrokenReference,
        name: reference.name().to_owned(),
        files: vec![reference.file.clone()],
        versions: Vec::new(),
        message: format!("{reference} ({FILE}:{}): {reason}", reference.line),
    }
}

impl Listing {
    fn table(&self) -> String {
        let rows = || self.components.iter().flat_map(|component| &component.versions);
        let name_width = rows().map(|row| row.name.chars().count()).max().unwrap_or_default();
        let version_width = rows().map(|row| row.version.chars().count()).max().unwrap_or_default();
        let mut table = String::new();
        for component in &self.components {
            let separator = if table.is_empty() { "" } else { "\n" };
            let _ = writeln!(table, "{separator}{}", component.name);
            for lockfile in &component.lockfiles {
                let _ = writeln!(table, "  {lockfile}");
            }
            for Row { name, version, file, positions } in &component.versions {
                let lines: Vec<_> = positions.iter().map(|position| position.line.to_string()).collect();
                let lines = lines.join(",");
                let _ = writeln!(table, "  {name:name_width$}  {version:version_width$}  {file}:{lines}");
            }
        }
        table
    }
}
