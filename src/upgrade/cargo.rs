//! `Cargo.lock`. Cargo runs what its configuration names, which does not go to the copy, and nothing of a package.

use super::exact::{Exact, Project, Unmet};
use super::lockfile::{Job, WAIT_IN_DAYS, read, steps_back, tool_failed};
use crate::document::{self, Format};
use crate::number::Number;
use crate::pattern::pattern;
use crate::reference;
use crate::registry::Stop;
use crate::tool::Copy;
use crate::tracked;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use toml::{Table, Value};

/// The first with `registry.global-min-publish-age`. An older one ignores it.
const OLDEST: &str = "1.100.0";

/// What of its configuration decides which packages there are, and is not what sbomer can keep.
const DECISIVE: [&str; 7] = ["include", "patch", "paths", "registries", "registry", "resolver", "source"];

/// What a dependency has when it does not come from crates.io.
const FOREIGN: [&str; 3] = ["git", "registry", "registry-index"];

static EXACT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\s*=\s*([0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?)\s*$"));
static CHANNEL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:[0-9]+\.[0-9]+(?:\.[0-9]+)?|stable|beta|nightly(?:-[0-9-]+)?)$"));

pub struct Cargo<'job> {
    job: &'job Job<'job>,
    copy: Copy,
    folder: PathBuf,
    toolchain: Option<String>,
    /// As they are before any exact version moves.
    manifests: BTreeMap<String, String>,
}

impl<'job> Cargo<'job> {
    pub fn new(job: &'job Job) -> Result<Self, Stop> {
        let folder = Path::new(job.file).parent().unwrap_or(Path::new("")).to_owned();
        let toolchain = settings(job, &folder)?;
        let tracked = tracked::files(job.root)?;
        let manifests = manifests(job, &folder, &tracked)?;
        let cargo = Cargo { job, copy: Copy::new()?, folder, toolchain, manifests };
        cargo.write(&HashMap::new())?;
        for file in tracked.iter().filter(|file| file.ends_with(".rs")) {
            // Cargo looks for the files of each target, and does not read them.
            cargo.copy.write(file, "")?;
        }
        cargo.copy.write(job.file, job.text)?;
        check_version(&cargo.run(&["--version".to_owned()])?)?;
        Ok(cargo)
    }

    fn write(&self, changed: &HashMap<String, String>) -> Result<(), String> {
        let mut manifests = self.manifests.iter();
        manifests.try_for_each(|(file, text)| self.copy.write(file, changed.get(file).unwrap_or(text)))
    }

    fn run(&self, arguments: &[String]) -> Result<String, Stop> {
        let age = if self.job.now { "0".to_owned() } else { format!("{WAIT_IN_DAYS} days") };
        let mut variables = vec![("CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE", age.as_str())];
        variables.extend(self.toolchain.as_deref().map(|channel| ("RUSTUP_TOOLCHAIN", channel)));
        self.copy.run(&self.folder, "cargo", arguments, &variables).map_err(|trouble| tool_failed("cargo", trouble))
    }

    fn accept(&self) -> Result<(), Stop> {
        self.run(&["update", "--workspace", "--locked"].map(str::to_owned)).map(drop)
    }
}

impl Project for Cargo<'_> {
    fn update(&self) -> Result<(), Stop> {
        let job = self.job;
        let mut kept = BTreeSet::new();
        loop {
            let mut update = vec!["update".to_owned()];
            update.extend(specs(job, &kept));
            if update.len() > 1 || (job.names.is_empty() && kept.is_empty()) {
                self.run(&update)?;
            }
            // Cargo goes back to an older version when the one that there is has not waited enough.
            let back = steps_back(job.before, &read(job.file, &self.lockfile()?)?);
            let new: Vec<_> = back.into_iter().map(|back| back.name).filter(|name| !kept.contains(name)).collect();
            if new.is_empty() {
                // What goes back all the same is looked at with the rest of the lockfile.
                return self.accept();
            }
            kept.extend(new);
            self.restore(job.text)?;
        }
    }

    fn exacts(&self) -> Result<Vec<Exact>, Stop> {
        let mut found = Vec::new();
        for (file, text) in &self.manifests {
            exacts_in(file, text, &table(file, text)?, &mut Vec::new(), &mut found)?;
        }
        Ok(found)
    }

    fn apply(&self, manifests: &HashMap<String, String>) -> Result<(), Stop> {
        self.write(manifests)?;
        self.run(&["update", "--workspace"].map(str::to_owned))?;
        self.accept()
    }

    fn lockfile(&self) -> Result<String, Stop> {
        Ok(self.copy.read(self.job.file)?)
    }

    fn restore(&self, lockfile: &str) -> Result<(), Stop> {
        Ok(self.copy.write(self.job.file, lockfile)?)
    }

    /// Cargo has none: two versions that do not fit are an error.
    fn peers(&self) -> Option<BTreeSet<Unmet>> {
        Some(BTreeSet::new())
    }

    /// Without the wait, it has no way to keep it for what a fix needs.
    fn is_unwaited(&self, _name: &str, _version: &str) -> bool {
        self.job.now
    }
}

/// The dependencies of crates.io that a table has with an exact version, `=1.2.3`, and those of the tables inside it.
fn exacts_in(
    file: &str,
    text: &str,
    table: &Table,
    path: &mut Vec<String>,
    found: &mut Vec<Exact>,
) -> Result<(), Stop> {
    for (key, value) in table {
        let Some(inside) = value.as_table() else { continue };
        path.push(key.clone());
        match key.replace('_', "-").as_str() {
            "dependencies" | "dev-dependencies" | "build-dependencies" => {
                for (name, asked) in inside {
                    let version = asked.as_str().or_else(|| asked.get("version")?.as_str());
                    let Some(exact) = version.and_then(|version| EXACT.captures(version)?.get(1)) else { continue };
                    path.push(name.clone());
                    path.extend(asked.is_table().then(|| "version".to_owned()));
                    let bytes = document::locate(Format::Toml, text, path);
                    path.truncate(path.len() - if asked.is_table() { 2 } else { 1 });
                    let bytes = bytes.map_err(|error| Stop::Failed(format!("{file}: {error}")))?;
                    let bytes = reference::unquoted(text, bytes);
                    // An escape would leave it in another place.
                    if Some(&text[bytes.clone()]) != version {
                        return Err(Stop::Left(format!("{file} does not write `{name}` as it is")));
                    }
                    let package = asked.get("package").and_then(Value::as_str).unwrap_or(name);
                    found.push(Exact {
                        name: package.to_owned(),
                        file: file.to_owned(),
                        bytes: bytes.start + exact.start()..bytes.start + exact.end(),
                        version: exact.as_str().to_owned(),
                    });
                }
            }
            // Each platform is a table inside `target`.
            _ if key == "workspace" || key == "target" || path.first().is_some_and(|first| first == "target") => {
                exacts_in(file, text, inside, path, found)?;
            }
            _ => {}
        }
        path.pop();
    }
    Ok(())
}

/// The manifests of the workspace of a lockfile, with their text: the one beside it, its members, and what they ask for
/// by its path. Any other of the repository says nothing of the lockfile.
fn manifests(job: &Job, folder: &Path, tracked: &[String]) -> Result<BTreeMap<String, String>, Stop> {
    let mut found = BTreeMap::new();
    let mut pending = vec![folder.to_owned()];
    while let Some(folder) = pending.pop() {
        let file = folder.join("Cargo.toml").to_string_lossy().into_owned();
        if found.contains_key(&file) {
            continue;
        }
        let text = job.read(&file)?;
        let manifest = table(&file, &text)?;
        let inside = |path: &str| inside(&folder, path).ok_or_else(|| out_of_the_repository(&file, path));
        if let Some(name) = foreign(&manifest) {
            return Err(Stop::Left(format!("in {file}, `{name}` does not come from crates.io")));
        }
        for path in paths(&manifest) {
            pending.push(inside(&path)?);
        }
        let workspace = manifest.get("workspace");
        let list = |name: &str| {
            let list = workspace.and_then(|workspace| workspace.get(name)?.as_array()).into_iter().flatten();
            list.filter_map(Value::as_str).map(inside).collect::<Result<Vec<_>, _>>()
        };
        let (members, excluded) = (list("members")?, list("exclude")?);
        for file in tracked.iter().filter(|file| tracked::name(file) == "Cargo.toml") {
            let folder = Path::new(file).parent().unwrap_or(Path::new(""));
            let is_excluded = excluded.iter().any(|excluded| folder.starts_with(excluded));
            if !is_excluded && members.iter().any(|member| matches(member, folder)) {
                pending.push(folder.to_owned());
            }
        }
        let root = Path::new(job.file).parent().unwrap_or(Path::new(""));
        if folder != root
            && let Some(other) = other_workspace(job, &folder, root)
            && (folder.starts_with(root) || inherits(&manifest))
        {
            return Err(Stop::Left(format!("{file} belongs to the workspace of {other}")));
        }
        if let Some(root) = manifest.get("package").and_then(|package| package.get("workspace")?.as_str()) {
            inside(root)?;
        }
        found.insert(file, text);
    }
    Ok(found)
}

/// The nearest workspace above a package, as Cargo looks for it, when it is not the one of the lockfile.
fn other_workspace(job: &Job, folder: &Path, root: &Path) -> Option<String> {
    let mut above = folder.ancestors().take_while(|above| *above != root);
    above.find_map(|above| {
        let file = above.join("Cargo.toml").to_string_lossy().into_owned();
        let manifest = Some(&file).filter(|file| job.exists(file)).and_then(|file| job.read(file).ok())?;
        table(&file, &manifest).ok()?.contains_key("workspace").then_some(file)
    })
}

/// Whether something in a manifest is what its workspace says.
fn inherits(manifest: &Table) -> bool {
    manifest.iter().any(|(key, value)| {
        (key == "workspace" && value.as_bool() == Some(true)) || value.as_table().is_some_and(inherits)
    })
}

fn out_of_the_repository(file: &str, path: &str) -> Stop {
    Stop::Left(format!("{file} names `{path}`, which is out of the repository"))
}

/// A path from a folder of the repository, both without links, when it stays inside.
fn inside(folder: &Path, path: &str) -> Option<PathBuf> {
    let mut inside = folder.to_owned();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(part) => inside.push(part),
            Component::ParentDir if inside.pop() => {}
            _ => return None,
        }
    }
    Some(inside)
}

/// Whether a folder is one of those of `members`, which can have a `*`.
fn matches(member: &Path, folder: &Path) -> bool {
    let written = regex::escape(&member.to_string_lossy());
    let written =
        written.replace(r"\*\*/", "(?:.*/)?").replace(r"\*\*", ".*").replace(r"\*", "[^/]*").replace(r"\?", "[^/]");
    Regex::new(&format!("^{written}$")).is_ok_and(|member| member.is_match(&folder.to_string_lossy()))
}

/// The packages to move, as Cargo names them: none means all.
fn specs(job: &Job, kept: &BTreeSet<String>) -> Vec<String> {
    if job.names.is_empty() && job.held.is_empty() && kept.is_empty() {
        return Vec::new();
    }
    let wanted = job.before.versions.iter().filter(|(name, _)| job.wants(name) && !kept.contains(*name));
    wanted
        .flat_map(|(name, versions)| versions.numbers.iter().map(move |version| format!("{name}@{version}")))
        .collect()
}

fn check_version(said: &str) -> Result<(), Stop> {
    let oldest = Number::parse(OLDEST).expect("it is a number");
    let number = said.split_whitespace().nth(1).and_then(|version| Number::parse(version.split('-').next()?));
    if number.is_some_and(|number| !oldest.is_newer_than(&number)) {
        return Ok(());
    }
    Err(Stop::Left(format!("its Cargo is older than {OLDEST}, which cannot wait for a version to be a week old")))
}

/// The toolchain of the nearest file that says one. It looks at what Cargo and rustup read in each folder up to the root.
fn settings(job: &Job, folder: &Path) -> Result<Option<String>, Stop> {
    let mut toolchain = None;
    for above in folder.ancestors() {
        let in_it = |file: &str| above.join(file).to_string_lossy().into_owned();
        for file in [in_it(".cargo/config.toml"), in_it(".cargo/config")] {
            if job.exists(&file) {
                check_configuration(&file, &table(&file, &job.read(&file)?)?)?;
            }
        }
        for file in [in_it("rust-toolchain"), in_it("rust-toolchain.toml")] {
            if toolchain.is_none() && job.exists(&file) {
                toolchain = Some(channel(&file, &job.read(&file)?)?);
            }
        }
    }
    Ok(toolchain)
}

fn table(file: &str, text: &str) -> Result<Table, Stop> {
    toml::from_str(text).map_err(|error: toml::de::Error| Stop::Failed(format!("{file}: {}", error.message())))
}

fn check_configuration(file: &str, configuration: &Table) -> Result<(), Stop> {
    match DECISIVE.iter().find(|setting| configuration.contains_key(**setting)) {
        Some(setting) => Err(Stop::Left(format!("{file} has `{setting}`, which can change where packages come from"))),
        None => Ok(()),
    }
}

fn channel(file: &str, text: &str) -> Result<String, Stop> {
    let written = match table(file, text) {
        Ok(table) => {
            let toolchain = table.get("toolchain");
            toolchain.and_then(|toolchain| toolchain.get("channel")?.as_str()).map(str::to_owned)
        }
        // The old form, which is only the channel.
        Err(_) => Some(text.trim().to_owned()),
    };
    written
        .filter(|channel| CHANNEL.is_match(channel))
        .ok_or_else(|| Stop::Left(format!("the toolchain of {file} is not a version nor a channel of Rust")))
}

/// What each table of dependencies has, wherever it is: in the package, in the workspace, for a platform or as a patch.
/// Cargo takes their names with an underscore too.
fn dependencies(table: &Table) -> Vec<(&String, &Table)> {
    let mut found = Vec::new();
    for (key, value) in table {
        let Some(inside) = value.as_table() else { continue };
        let tables = || inside.iter().filter_map(|(name, value)| Some((name, value.as_table()?)));
        match key.replace('_', "-").as_str() {
            "dependencies" | "dev-dependencies" | "build-dependencies" | "replace" => found.extend(tables()),
            "patch" => found.extend(
                tables()
                    .flat_map(|(_, source)| source.iter().filter_map(|(name, value)| Some((name, value.as_table()?)))),
            ),
            "workspace" => found.extend(dependencies(inside)),
            "target" => found.extend(tables().flat_map(|(_, platform)| dependencies(platform))),
            _ => {}
        }
    }
    found
}

/// A dependency that does not come from crates.io.
fn foreign(manifest: &Table) -> Option<&String> {
    let mut dependencies = dependencies(manifest).into_iter();
    dependencies.find(|(_, asked)| FOREIGN.iter().any(|key| asked.contains_key(*key))).map(|(name, _)| name)
}

fn paths(manifest: &Table) -> Vec<String> {
    let paths = dependencies(manifest).into_iter().filter_map(|(_, asked)| asked.get("path")?.as_str());
    paths.map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_version_or_a_channel_is_followed() {
        let followed = |text: &str| channel("rust-toolchain.toml", text).ok();
        assert_eq!(followed("[toolchain]\nchannel = \"1.100.1\"\n").as_deref(), Some("1.100.1"));
        assert_eq!(followed("1.100.1\n").as_deref(), Some("1.100.1"));
        for text in [
            "[toolchain]\npath = \"evil\"\n",
            "[toolchain]\nchannel = \"../evil\"\n",
            "evil\n",
            "/evil\n",
            "[toolchain]\n",
        ] {
            assert_eq!(followed(text), None, "{text}");
        }
    }

    #[test]
    fn a_member_is_found_by_its_pattern() {
        for (member, folder, is_member) in [
            ("crates/*", "crates/a", true),
            ("crates/*", "crates/a/b", false),
            ("crates/**", "crates/a/b", true),
            ("a", "a", true),
            ("a", "ab", false),
        ] {
            assert_eq!(matches(Path::new(member), Path::new(folder)), is_member, "{member} {folder}");
        }
        assert_eq!(inside(Path::new("a/b"), "../c"), Some(PathBuf::from("a/c")));
        assert_eq!((inside(Path::new("a"), "../../c"), inside(Path::new("a"), "/c")), (None, None));
    }

    #[test]
    fn a_dependency_out_of_crates_io_is_found_wherever_it_is() {
        for table in [
            "[dependencies]\na = {git = \"https://h.example/a\"}",
            "[workspace.dependencies]\na = {version = \"1\", registry = \"b\"}",
            "[target.'cfg(unix)'.build-dependencies.a]\ngit = \"ext::evil\"",
            "[build_dependencies]\na = {git = \"https://h.example/a\"}",
            "[dev_dependencies.a]\nregistry-index = \"https://h.example/a\"",
            "[patch.crates-io]\na = {git = \"https://h.example/a\"}",
        ] {
            assert!(foreign(&toml::from_str(table).unwrap()).is_some(), "{table}");
        }
        let usual = "[dependencies]\ngit = \"1\"\na = {path = \"../a\"}\n[features]\ngit = []\n[package.metadata.a]\ngit = \"b\"";
        assert!(foreign(&toml::from_str(usual).unwrap()).is_none());
    }
}
