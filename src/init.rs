//! Proposes a `sbomer.yaml`: what `check` would call undeclared, with the field where each version is.

use crate::address::Address;
use crate::config::{self, Component, Config, FILE, Reference, Target};
use crate::package;
use crate::problem::{Kind, Problem};
use crate::reference::{self, Version};
use crate::{Outcome, action, check, dockerfile, document, tracked};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{ErrorKind, Write as _};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;
use time::OffsetDateTime;

/// Other names of a tool, so that it has the same one wherever it is found.
const ALIASES: [(&str, &str); 3] = [("golang", "go"), ("nodejs", "node"), ("rust-toolchain", "rust")];

/// Tools that several images bring: `node` and `example/node` are both Node. Any other name that two images share is
/// two things, and each has its whole name.
const SHARED_TOOLS: [&str; 12] =
    ["bun", "deno", "flutter", "go", "gradle", "java", "node", "php", "playwright", "python", "ruby", "rust"];

static TOOL_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^([^#\s]\S*)[ \t]+\S").expect("a fixed expression"));

pub fn run(root: &Path) -> Result<Outcome, String> {
    let path = root.join(FILE);
    let exists = || format!("{} exists, and init never writes over it", path.display());
    if path.symlink_metadata().is_ok() {
        return Err(exists());
    }
    let (config, mut notes) = propose(root)?;
    if config.components.is_empty() {
        let notes: String = notes.iter().map(|note| format!("\n- {note}")).collect();
        return Err(format!("git tracks nothing to declare in {}, so no {FILE} is written{notes}", root.display()));
    }
    let left = check::problems(root, &config, OffsetDateTime::now_utc().date())?;
    let left = left.iter().filter(|problem| matches!(problem.kind, Kind::BrokenReference | Kind::Undeclared));
    notes.extend(left.map(Problem::to_string));

    let text = yaml(&config);
    config::parse(&text).map_err(|error| format!("cannot write a valid {FILE}: {error}"))?;
    let mut file = std::fs::File::create_new(&path).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => exists(),
        _ => format!("{}: {error}", path.display()),
    })?;
    file.write_all(text.as_bytes()).map_err(|error| format!("{}: {error}", path.display()))?;

    let mut stdout = format!("wrote {}:\n\n{text}\nto look at:\n", path.display());
    notes.push("scripts and Makefiles: a version written in one is not found, and is declared by hand".to_owned());
    for note in notes {
        let _ = writeln!(stdout, "- {note}");
    }
    Ok(Outcome { stdout, stderr: String::new(), problems: false })
}

/// The proposal, and what somebody has to look at.
fn propose(root: &Path) -> Result<(Config, Vec<String>), String> {
    let files = tracked::files(root)?;
    let mut finder = Finder { root, shared: HashSet::new(), notes: Vec::new() };
    let carriers: Vec<_> = files
        .iter()
        .filter(|file| dockerfile::is_dockerfile(file) || action::is_action(file) || tracked::carries_versions(file))
        .filter_map(|file| finder.read(file).map(|text| (file.as_str(), text)))
        .collect();
    finder.shared = shared_names(&carriers);
    let mut by_directory: BTreeMap<&str, Vec<Reference>> = BTreeMap::new();
    for (file, text) in &carriers {
        let references = finder.references(file, text);
        if !references.is_empty() {
            by_directory.entry(directory(file)).or_default().extend(references);
        }
    }
    let names = component_names(&repository_name(root), &by_directory.keys().copied().collect::<Vec<_>>());
    let components = by_directory.into_iter().zip(names);
    let components = components.map(|((_, references), name)| Component { name, references }).collect();
    Ok((Config { components, exceptions: Vec::new() }, finder.notes))
}

/// The directory a file is of, empty for the root. Gradle keeps its files in one of its own, inside the project's.
fn directory(file: &str) -> &str {
    let directory = file.rsplit_once('/').map_or("", |(directory, _)| directory);
    let of_gradle = match tracked::name(file) {
        "gradle-wrapper.properties" => "gradle/wrapper",
        "libs.versions.toml" => "gradle",
        _ => return directory,
    };
    let project = directory.strip_suffix(of_gradle);
    project
        .filter(|project| project.is_empty() || project.ends_with('/'))
        .map_or(directory, |project| project.trim_end_matches('/'))
}

/// Each directory's own name, or its whole path when two share it.
fn component_names(repository: &str, directories: &[&str]) -> Vec<String> {
    let own = |directory: &str| if directory.is_empty() { repository } else { tracked::name(directory) }.to_owned();
    let mut times: HashMap<String, usize> = HashMap::new();
    for directory in directories {
        *times.entry(own(directory)).or_default() += 1;
    }
    let name = |directory: &&str| match own(directory) {
        name if directory.is_empty() || times[&name] == 1 => name,
        // A directory of the root with the repository's name.
        name if name == *directory => format!("./{directory}"),
        _ => (*directory).to_owned(),
    };
    directories.iter().map(name).collect()
}

/// The repository's name where it comes from, which is the same in every copy, or else its directory's.
fn repository_name(root: &Path) -> String {
    let is_whole = tracked::git(root, &["rev-parse", "--show-prefix"]).is_ok_and(|prefix| prefix.trim().is_empty());
    let origin = tracked::git(root, &["config", "--get", "remote.origin.url"]).ok().filter(|_| is_whole);
    let origin = origin.and_then(|url| Address::new(url.trim()).ok());
    let path = origin.as_ref().and_then(Address::path).map(|path| path.trim_end_matches(".git"));
    let name = path.map(tracked::name).filter(|name| !name.is_empty());
    let directory = || Some(root.canonicalize().ok()?.file_name()?.to_string_lossy().into_owned());
    name.map(str::to_owned).or_else(directory).unwrap_or_else(|| "root".to_owned())
}

/// The last parts that several images share, and are no known tool.
fn shared_names(carriers: &[(&str, String)]) -> HashSet<String> {
    let mut images: HashMap<String, HashSet<String>> = HashMap::new();
    for (file, text) in carriers {
        let found = if dockerfile::is_dockerfile(file) {
            dockerfile::images(text)
        } else if tracked::is_compose_file(file) {
            compose_images(text).into_iter().map(|(image, _)| image).collect()
        } else if action::is_action(file) {
            let uses = action::uses(text).unwrap_or_default();
            uses.into_iter().filter(|used| used.is_image).map(|used| used.from).collect()
        } else {
            Vec::new()
        };
        for image in found {
            images.entry(tool(tracked::name(&image.name)).to_owned()).or_default().insert(image.name);
        }
    }
    images.retain(|name, images| images.len() > 1 && !SHARED_TOOLS.contains(&name.as_str()));
    images.into_keys().collect()
}

fn tool(name: &str) -> &str {
    ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, tool)| tool)
}

/// The images of a compose file's services, and where the version of each is.
fn compose_images(text: &str) -> Vec<(dockerfile::Image, Range<usize>)> {
    let document: Value = serde_saphyr::from_str(text).unwrap_or_default();
    let services = document["services"].as_object().into_iter().flatten();
    let images = services.filter_map(|(service, _)| {
        let path = ["services".to_owned(), service.clone(), "image".to_owned()];
        let written = document::locate(document::Format::Yaml, text, &path).ok()?;
        let bytes = reference::unquoted(text, written);
        let image = dockerfile::image(&text[bytes.clone()]);
        let version = bytes.start + image.bytes.start..bytes.start + image.bytes.end;
        Some((image, version))
    });
    images.collect()
}

struct Finder<'root> {
    root: &'root Path,
    /// What `shared_names` finds.
    shared: HashSet<String>,
    notes: Vec<String>,
}

impl Finder<'_> {
    fn read(&mut self, file: &str) -> Option<String> {
        // A lockfile goes in whole, whatever it has.
        if tracked::is_lockfile(file) {
            return Some(String::new());
        }
        reference::read_file(self.root, file).map_err(|error| self.notes.push(format!("{file}: {error}"))).ok()
    }

    /// What a file has to declare: the versions that a field points at, or else the whole file.
    fn references(&mut self, file: &str, text: &str) -> Vec<Reference> {
        if tracked::is_lockfile(file) {
            return self.whole(file);
        }
        if dockerfile::is_dockerfile(file) {
            return self.dockerfile(file, text);
        }
        if action::is_action(file) {
            return self.action(file, text);
        }
        let found = match tracked::name(file) {
            ".nvmrc" | ".node-version" => self.first_of("node", file, &[r"/^v?(\d\S*)/", r"/(?m)^v?([^#\s]\S*)/"]),
            ".python-version" => self.first_of("python", file, &[r"/^(\d\S*)/", r"/(?m)^([^#\s]\S*)/"]),
            "gradle-wrapper.properties" => self.first_of("gradle", file, &[r"/gradle-(\S+)-(?:bin|all)\.zip/"]),
            "rust-toolchain.toml" => self.first_of("rust", file, &["toolchain.channel"]),
            ".tool-versions" => self.tool_versions(file, text),
            "codemagic.yaml" => self.codemagic(file, text),
            "libs.versions.toml" => self.version_catalog(file, text),
            _ => self.compose(file, text),
        };
        let found = without_repetitions(found);
        if found.is_empty() {
            self.notes.push(format!("{file}: it goes in whole, since no version was found in it"));
            return self.whole(file);
        }
        found.into_iter().map(|(reference, _)| reference).collect()
    }

    fn action(&mut self, file: &str, text: &str) -> Vec<Reference> {
        let uses = action::uses(text).map_err(|error| self.notes.push(format!("{file}: {error}"))).unwrap_or_default();
        let mut found = Vec::new();
        for action::Use { from, is_image } in uses {
            let mut fields = expressions(text, from.bytes.clone());
            let name = if is_image {
                self.image_name(&from.name)
            } else {
                let line = text[..from.bytes.start].rsplit('\n').next().unwrap_or_default();
                if let Some(start) = line.rfind("uses:") {
                    let start = from.bytes.start - line.len() + start;
                    fields.insert(0, expressions_from(text, start, from.bytes.clone()).swap_remove(0));
                }
                from.name
            };
            found.extend(self.first_or_note(&name, file, &fields.iter().map(String::as_str).collect::<Vec<_>>()));
        }
        self.notes.push(format!("{file}: a version in an input's default or in a script is declared by hand"));
        without_repetitions(found).into_iter().map(|(reference, _)| reference).collect()
    }

    fn whole(&mut self, file: &str) -> Vec<Reference> {
        Reference::lockfile(file).map_err(|error| self.notes.push(error)).into_iter().collect()
    }

    /// The first of some fields that reads one version.
    fn first_of(&self, name: &str, file: &str, fields: &[&str]) -> Vec<(Reference, Vec<Version>)> {
        let read = |field: &&str| {
            let reference = Reference::version(name, file, field).ok()?;
            let versions = reference::read(self.root, &reference).ok()?;
            Some((reference, versions))
        };
        fields.iter().find_map(read).into_iter().collect()
    }

    /// As `first_of`, but it says when there is none.
    fn first_or_note(&mut self, name: &str, file: &str, fields: &[&str]) -> Vec<(Reference, Vec<Version>)> {
        let found = self.first_of(name, file, fields);
        if found.is_empty() {
            self.notes.push(format!("{file}: no field points at the version of `{name}`"));
        }
        found
    }

    fn tool_versions(&mut self, file: &str, text: &str) -> Vec<(Reference, Vec<Version>)> {
        let names = TOOL_VERSION.captures_iter(text).map(|line| line.extract::<1>().1[0]);
        let find = |name: &str| {
            let field = format!(r"/(?m)^{}[ \t]+(\S+)/", regex::escape(name));
            self.first_or_note(tool(name), file, &[&field])
        };
        names.flat_map(find).collect()
    }

    /// Everything with a single value in the environment of a workflow is the version of something.
    fn codemagic(&mut self, file: &str, text: &str) -> Vec<(Reference, Vec<Version>)> {
        let document: Value = serde_saphyr::from_str(text).unwrap_or_default();
        let mut found = Vec::new();
        for (workflow, content) in document["workflows"].as_object().into_iter().flatten() {
            for (name, value) in content["environment"].as_object().into_iter().flatten() {
                if value.is_string() || value.is_number() {
                    let field = format!("workflows.{workflow}.environment.{name}");
                    found.extend(self.first_or_note(tool(name), file, &[&field]));
                }
            }
        }
        found
    }

    fn version_catalog(&mut self, file: &str, text: &str) -> Vec<(Reference, Vec<Version>)> {
        let document: toml::Table = toml::from_str(text).unwrap_or_default();
        let table = |name: &str| document.get(name).and_then(toml::Value::as_table).into_iter().flatten();
        let has_its_own = |entry: &toml::Value| match entry {
            toml::Value::String(notation) => notation.matches(':').count() > 0,
            entry => entry.get("version").is_some_and(|version| version.get("ref").is_none()),
        };
        if table("libraries").chain(table("plugins")).any(|(_, entry)| has_its_own(entry)) {
            self.notes.push(format!("{file}: the versions written outside `[versions]` are not declared"));
        }
        let find =
            |(name, _): (&String, &toml::Value)| self.first_or_note(tool(name), file, &[&format!("versions.{name}")]);
        table("versions").flat_map(find).collect()
    }

    fn compose(&mut self, file: &str, text: &str) -> Vec<(Reference, Vec<Version>)> {
        let mut found = Vec::new();
        for (image, bytes) in compose_images(text) {
            let name = self.image_name(&image.name);
            let fields = expressions(text, bytes);
            found.extend(self.first_or_note(&name, file, &fields.iter().map(String::as_str).collect::<Vec<_>>()));
        }
        found
    }

    /// Each image by its whole name, or with an expression for each of its versions when it has several.
    fn dockerfile(&mut self, file: &str, text: &str) -> Vec<Reference> {
        let mut images: IndexMap<String, Vec<Range<usize>>> = IndexMap::new();
        for image in dockerfile::images(text) {
            images.entry(image.name).or_default().push(image.bytes);
        }
        let mut found = Vec::new();
        for (image, places) in images {
            let name = self.image_name(&image);
            let by_name = self.first_of(&name, file, &[&image]);
            if !by_name.is_empty() {
                found.extend(by_name);
                continue;
            }
            for bytes in places {
                let fields = expressions(text, bytes);
                found.extend(self.first_or_note(&name, file, &fields.iter().map(String::as_str).collect::<Vec<_>>()));
            }
        }
        without_repetitions(found).into_iter().map(|(reference, _)| reference).collect()
    }

    fn image_name(&self, image: &str) -> String {
        let name = tool(tracked::name(image));
        if !self.shared.contains(name) {
            name.to_owned()
        } else if matches!(package::typed(image), Ok(None)) {
            image.to_owned()
        } else {
            // `composer/composer` would be read as a package of Composer.
            format!("docker.io/{image}")
        }
    }
}

/// Leaves out the references that read a place that another one already reads, as two workflows with a shared part do.
fn without_repetitions(found: Vec<(Reference, Vec<Version>)>) -> Vec<(Reference, Vec<Version>)> {
    let mut places = IndexSet::new();
    let is_new = |(_, versions): &(Reference, Vec<Version>)| {
        let starts = versions.iter().flat_map(|version| &version.positions).map(|position| position.start);
        starts.map(|start| places.insert(start)).fold(false, |any, is_new| any | is_new)
    };
    let mut is_new = is_new;
    found.into_iter().filter(|reference| is_new(reference)).collect()
}

/// Expressions that read the version of an image in its line, without its variant, from the simplest to those that say
/// the whole line, and which one it is of the lines that start like it.
fn expressions(text: &str, version: Range<usize>) -> Vec<String> {
    let start = text[..version.start].rfind('\n').map_or(0, |newline| newline + 1);
    let indent = text[start..].len() - text[start..].trim_start().len();
    expressions_from(text, start + indent, version)
}

/// As `expressions`, for what comes before the version from a place of its line.
fn expressions_from(text: &str, start: usize, version: Range<usize>) -> Vec<String> {
    let written = &text[version.clone()];
    let core = if written.contains('@') { written } else { reference::without_variant(written) };
    let end = text[version.start..].find('\n').map_or(text.len(), |newline| version.start + newline);
    // In a list or a map in one line, they end the value.
    let is_in_line = text[version.end..].starts_with([',', '}', ']']);
    let mut stops = if is_in_line { r#"\s"',}\]"# } else { r#"\s"'"# }.to_owned();
    if core.len() < written.len() && !core.contains('-') {
        stops.push('-');
    }
    let group = format!("([^{stops}]+)");
    let start = start.min(version.start);
    let written_before = &text[start..version.start];
    let before = regex::escape(written_before);
    let after = regex::escape(text[version.start + core.len()..end].trim_end());
    let indent = if before.is_empty() { "" } else { r"^\s*" };
    let mut found = vec![
        format!("/{before}{group}/"),
        format!("/{before}{group}{after}/"),
        format!("/(?m){indent}{before}{group}{after}\\s*$/"),
    ];
    if !before.is_empty() {
        let times = text[..version.start].matches(written_before).count();
        found.push(format!("/(?s)^(?:.*?{before}){{{times}}}{group}/"));
    }
    found
}

fn yaml(config: &Config) -> String {
    let mut text = "components:\n".to_owned();
    for Component { name, references } in &config.components {
        let _ = writeln!(text, "  {}:", scalar(name));
        for reference in references {
            let place = scalar(&reference.to_string());
            let _ = match &reference.target {
                Target::Lockfile => writeln!(text, "    - {place}"),
                Target::Version { name, .. } => writeln!(text, "    - {}: {place}", scalar(name)),
            };
        }
    }
    text
}

/// A YAML string, with quotes when any reader of YAML could take it for something else: a number, a date or a boolean.
fn scalar(value: &str) -> String {
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[A-Za-z_/]|\.[^0-9])[A-Za-z0-9_./@+$^?*|=(){}\[\]\\#:-]*$").expect("a fixed expression")
    });
    const RESERVED: [&str; 11] = ["null", "true", "false", "yes", "no", "on", "off", "y", "n", ".inf", ".nan"];
    let is_reserved = RESERVED.contains(&value.to_ascii_lowercase().as_str());
    let is_plain = PLAIN.is_match(value) && !value.ends_with(':') && !is_reserved;
    if is_plain { value.to_owned() } else { format!("'{}'", value.replace('\'', "''")) }
}
