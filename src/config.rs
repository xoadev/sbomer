//! `sbomer.yaml`: the components of a repository, each a list of references.

use crate::dockerfile;
use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;
use serde_saphyr::Spanned;
use std::fmt;
use std::path::{Component as PathPart, Path};

pub const FILE: &str = "sbomer.yaml";

#[derive(Debug)]
pub struct Config {
    pub components: Vec<Component>,
}

#[derive(Debug)]
pub struct Component {
    pub name: String,
    pub references: Vec<Reference>,
}

#[derive(Debug)]
pub struct Reference {
    /// Relative to the root, as written.
    pub file: String,
    pub target: Target,
    /// Its line in `sbomer.yaml`.
    pub line: u64,
}

#[derive(Debug)]
pub enum Target {
    Lockfile,
    Version { name: String, field: Field },
}

/// Where a file says a version.
#[derive(Debug)]
pub enum Field {
    /// Keys, from the document's root, in YAML, JSON or TOML.
    Path(Vec<String>),
    /// An image of a Dockerfile, short or full.
    Image(String),
    /// A variable of a script or a Makefile.
    Variable(String),
    /// An expression whose first group is the version.
    Expression(Regex),
}

impl Reference {
    /// What names it in a message: its version's name, or its file.
    pub fn name(&self) -> &str {
        match &self.target {
            Target::Lockfile => &self.file,
            Target::Version { name, .. } => name,
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.target {
            Target::Lockfile => formatter.write_str(&self.file),
            Target::Version { field, .. } => write!(formatter, "{}#{field}", self.file),
        }
    }
}

impl fmt::Display for Field {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Field::Path(keys) => formatter.write_str(&keys.join(".")),
            Field::Image(name) | Field::Variable(name) => formatter.write_str(name),
            Field::Expression(expression) => write!(formatter, "/{expression}/"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    components: IndexMap<String, Vec<Spanned<Entry>>>,
}

#[derive(Deserialize)]
#[serde(untagged, expecting = "a reference is a lockfile, or `name: file#field`")]
enum Entry {
    Lockfile(String),
    Version(IndexMap<String, String>),
}

pub fn parse(text: &str) -> Result<Config, String> {
    let document: Document = serde_saphyr::from_str(text).map_err(|error| error.to_string())?;
    let mut components = Vec::new();
    for (name, entries) in document.components {
        let references = entries.into_iter().map(|entry| {
            let line = entry.referenced.line();
            reference(entry.value, line).map_err(|error| format!("line {line}: {error}"))
        });
        components.push(Component { name, references: references.collect::<Result<_, _>>()? });
    }
    Ok(Config { components })
}

fn reference(entry: Entry, line: u64) -> Result<Reference, String> {
    match entry {
        Entry::Lockfile(file) if file.contains('#') => {
            Err(format!("`{file}` names a version but not whose it is: write `name: {file}`"))
        }
        Entry::Lockfile(file) => Ok(Reference { file: inside_root(file)?, target: Target::Lockfile, line }),
        Entry::Version(pairs) => {
            let mut pairs = pairs.into_iter();
            let (Some((name, place)), None) = (pairs.next(), pairs.next()) else {
                return Err("a reference has one name: start each one with its own `-`".to_owned());
            };
            let Some((file, field)) = place.split_once('#').filter(|(_, field)| !field.is_empty()) else {
                return Err(format!("`{name}: {place}` does not say where the version is: write `{name}: file#field`"));
            };
            let file = inside_root(file.to_owned())?;
            let field = self::field(&file, field)?;
            Ok(Reference { file, target: Target::Version { name, field }, line })
        }
    }
}

fn inside_root(file: String) -> Result<String, String> {
    if !file.is_empty() && Path::new(&file).components().all(|part| matches!(part, PathPart::Normal(_))) {
        Ok(file)
    } else {
        Err(format!("`{file}` is not a file of the repository: write its path from the root, with no `./` nor `..`"))
    }
}

fn field(file: &str, field: &str) -> Result<Field, String> {
    if let Some(expression) = field.strip_prefix('/').and_then(|rest| rest.strip_suffix('/')) {
        let expression = Regex::new(expression).map_err(|error| error.to_string())?;
        if expression.captures_len() < 2 {
            return Err(format!("/{expression}/ has no group: put the version between parentheses"));
        }
        return Ok(Field::Expression(expression));
    }
    if dockerfile::is_dockerfile(file) {
        return Ok(Field::Image(field.to_owned()));
    }
    match Path::new(file).extension().and_then(|extension| extension.to_str()) {
        Some("yaml" | "yml" | "json" | "toml") => Ok(Field::Path(field.split('.').map(str::to_owned).collect())),
        _ => Ok(Field::Variable(field.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        parse(text).unwrap_err()
    }

    #[test]
    fn components_and_references_keep_their_order_and_line() {
        let config = parse("components:\n  web:\n    - b.lock\n    - node: Dockerfile#node\n  api:\n    - a.lock\n");
        let config = config.unwrap();
        assert_eq!(config.components.iter().map(|component| &component.name).collect::<Vec<_>>(), ["web", "api"]);
        let node = &config.components[0].references[1];
        assert_eq!((node.name(), node.to_string().as_str(), node.line), ("node", "Dockerfile#node", 4));
    }

    #[test]
    fn a_mistake_says_its_line_and_what_to_write() {
        assert!(error("components:\n  web:\n    - a#b\n").starts_with("line 3: `a#b` names a version but not whose"));
        assert!(error("components:\n  web:\n    - node: Dockerfile\n").contains("write `node: file#field`"));
        assert!(error("components:\n  web:\n    - node: a.sh#/x/\n").contains("has no group"));
        assert!(error("components:\n  web:\n    - node: a.sh#/(x/\n").contains("unclosed group"));
        assert!(error("components:\n  web:\n    - node: a#b\n      pnpm: a#b\n").contains("one name"));
        assert!(error("components:\n  web:\n    - [a]\n").contains("a reference is a lockfile, or `name: file#field`"));
        assert!(error("component: {}\n").contains("component"));
    }

    #[test]
    fn a_file_outside_the_repository_is_refused() {
        for file in ["../a.lock", "/etc/a.lock", "a/../../b.lock"] {
            assert!(error(&format!("components:\n  web:\n    - {file}\n")).contains("not a file of the repository"));
        }
    }
}
