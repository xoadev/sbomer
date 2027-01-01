//! `sbomer.yaml`: the components of a repository, each a list of references.

use crate::dockerfile;
use crate::document::Format;
use crate::package;
use crate::registry::Source;
use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;
use serde_saphyr::Spanned;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component as PathPart, Path};
use time::Date;
use time::macros::format_description;

pub const FILE: &str = "sbomer.yaml";

#[derive(Debug)]
pub struct Config {
    pub components: Vec<Component>,
    pub exceptions: Vec<Exception>,
    /// Where the versions of a name without a type are published, when nothing else says it.
    pub sources: HashMap<String, Source>,
}

impl Config {
    pub fn references(&self) -> impl Iterator<Item = &Reference> {
        self.components.iter().flat_map(|component| &component.references)
    }
}

/// A name whose versions differ on purpose, until a day that is still included.
#[derive(Debug)]
pub struct Exception {
    pub name: String,
    pub until: Date,
    pub reason: String,
    /// Its line in `sbomer.yaml`.
    pub line: u64,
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
    Path(Format, Vec<String>),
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
            Field::Path(_, keys) => formatter.write_str(&keys.join(".")),
            Field::Image(name) | Field::Variable(name) => formatter.write_str(name),
            Field::Expression(expression) => write!(formatter, "/{expression}/"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    components: IndexMap<String, Vec<Spanned<Entry>>>,
    #[serde(default)]
    exceptions: Vec<Spanned<ExceptionEntry>>,
    #[serde(default)]
    sources: IndexMap<String, Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExceptionEntry {
    name: String,
    until: String,
    reason: String,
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
    let sources = sources(document.sources, &components)?;
    Ok(Config { components, exceptions: exceptions(document.exceptions)?, sources })
}

fn sources(
    entries: IndexMap<String, Spanned<String>>,
    components: &[Component],
) -> Result<HashMap<String, Source>, String> {
    let sources = entries.into_iter().map(|(name, entry)| {
        let line = entry.referenced.line();
        let references = components.iter().flat_map(|component| &component.references);
        let mut versions = references.filter(|reference| matches!(reference.target, Target::Version { .. }));
        if !versions.any(|reference| reference.name() == name) {
            return Err(format!("line {line}: no component names a version `{name}`: remove its source"));
        }
        if package::typed(&name).is_ok_and(|typed| typed.is_some()) {
            return Err(format!("line {line}: the type of `{name}` is its source already: remove this one"));
        }
        let source = package::typed(&entry.value).map_err(|error| format!("line {line}: {error}"))?;
        let source = source.and_then(|(kind, package)| Source::of(kind, package)).ok_or_else(|| {
            format!("line {line}: a source is npm/name, cargo/name, pypi/name, github/owner/name or docker/name")
        })?;
        Ok((name, source.map_err(|error| format!("line {line}: {error}"))?))
    });
    sources.collect()
}

fn exceptions(entries: Vec<Spanned<ExceptionEntry>>) -> Result<Vec<Exception>, String> {
    let mut names = HashSet::new();
    let exceptions = entries.into_iter().map(|entry| {
        let line = entry.referenced.line();
        let ExceptionEntry { name, until, reason } = entry.value;
        if name.trim().is_empty() || reason.trim().is_empty() {
            return Err(format!("line {line}: an exception needs a name and a reason"));
        }
        if !names.insert(name.clone()) {
            return Err(format!("line {line}: `{name}` already has an exception"));
        }
        let until = Date::parse(&until, format_description!("[year]-[month]-[day]"))
            .map_err(|_| format!("line {line}: `until: {until}` is not a date: write it as YYYY-MM-DD"))?;
        Ok(Exception { name, until, reason, line })
    });
    exceptions.collect()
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
            if !matches!(field, Field::Image(_)) {
                package::typed(&name)?;
            }
            Ok(Reference { file, target: Target::Version { name, field }, line })
        }
    }
}

impl Reference {
    pub fn lockfile(file: &str) -> Result<Self, String> {
        reference(Entry::Lockfile(file.to_owned()), 0)
    }

    pub fn version(name: &str, file: &str, field: &str) -> Result<Self, String> {
        reference(Entry::Version(IndexMap::from([(name.to_owned(), format!("{file}#{field}"))])), 0)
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
    Ok(match Format::of(file) {
        Some(format) => Field::Path(format, field.split('.').map(str::to_owned).collect()),
        None => Field::Variable(field.to_owned()),
    })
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
    fn an_exception_needs_a_name_of_its_own_a_date_and_a_reason() {
        let with = |exceptions: &str| parse(&format!("components: {{}}\nexceptions:\n{exceptions}"));
        let node = "  - {name: node, until: 2027-06-30, reason: why}\n";
        assert_eq!(with(node).unwrap().exceptions[0].until, time::macros::date!(2027 - 06 - 30));
        assert!(with(&node.repeat(2)).unwrap_err().contains("line 4: `node` already has an exception"));
        assert!(with("  - {name: node, until: 2027-02-30, reason: why}\n").unwrap_err().contains("is not a date"));
        assert!(with("  - {name: node, until: 2027-06-30}\n").unwrap_err().contains("reason"));
        for empty in [node.replace("why", "' '"), node.replace("node", "''")] {
            assert!(with(&empty).unwrap_err().contains("line 3: an exception needs a name and a reason"));
        }
    }

    #[test]
    fn a_source_is_of_a_name_without_a_type_and_in_a_registry_that_is_asked() {
        let with = |name: &str, source: &str| {
            parse(&format!("components:\n  a:\n    - {name}: a.sh#A\nsources:\n  tool: {source}\n"))
        };
        assert_eq!(with("tool", "github/acme/tool").unwrap().sources["tool"].to_string(), "github/acme/tool");
        assert!(with("other", "npm/tool").unwrap_err().contains("line 5: no component names a version `tool`"));
        for source in ["tool", "maven/acme/tool"] {
            assert!(with("tool", source).unwrap_err().contains("line 5: a source is npm/name"), "{source}");
        }
        assert!(with("tool", "github/acme").unwrap_err().contains("write github/namespace/name"));
        assert!(with("tool", "github/../tool").unwrap_err().contains("is not a name that github can have"));
        let typed = "components:\n  a:\n    - npm/a: a.sh#A\nsources:\n  npm/a: npm/b\n";
        assert!(error(typed).contains("line 5: the type of `npm/a` is its source already"));
    }

    #[test]
    fn a_name_with_a_type_is_whole() {
        let with = |name: &str, place: &str| parse(&format!("components:\n  a:\n    - {name}: {place}\n"));
        for (name, form) in [
            ("maven/okio", "write maven/namespace/name"),
            ("composer/composer", "write composer/namespace/name"),
            ("cargo/a/b", "write cargo/name"),
            ("npm/@a", "write npm/name or npm/@scope/name"),
            ("npm/a/b", "write npm/name or npm/@scope/name"),
            ("npm/", "write npm/name or npm/@scope/name"),
            ("npm/@a/b/c", "write npm/name or npm/@scope/name"),
            ("maven/a/b/c", "write maven/namespace/name"),
            ("github/a/b/c", "write github/namespace/name"),
            ("conan/a/b/c", "write conan/name or conan/namespace/name"),
            ("brew/a/b", "write brew/name or brew/owner/repository/name"),
            ("swift/h.example/a", "write swift/host/owner/name"),
            ("NPM/leaflet", "write npm/name or npm/@scope/name"),
            ("Maven/a/b", "write maven/namespace/name"),
        ] {
            let error = with(name, "a.sh#A").unwrap_err();
            assert!(
                error.starts_with(&format!("line 3: `{name}` starts with a type")) && error.ends_with(form),
                "{error}"
            );
        }
        assert!(with("composer/composer", "Dockerfile#composer/composer").is_ok());
        for name in ["acme/a", "golang/h.example/a/b/c", "swift/h.example/a/b/c", "brew/a/b/c", "docker/a/b/c", "npm/a"]
        {
            assert!(with(name, "a.sh#A").is_ok(), "{name}");
        }
    }

    #[test]
    fn a_file_outside_the_repository_is_refused() {
        for file in ["../a.lock", "/etc/a.lock", "a/../../b.lock"] {
            assert!(error(&format!("components:\n  web:\n    - {file}\n")).contains("not a file of the repository"));
        }
    }
}
