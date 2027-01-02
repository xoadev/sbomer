//! `pnpm-lock.yaml`. pnpm runs code that its configuration names, so the copy only has the settings that are known not to
//! be that, written again by sbomer, and a lockfile with any other is left.

use super::exact::{Exact, Project, Unmet};
use super::lockfile::{Job, WAIT_IN_DAYS, tool_failed};
use crate::document::{self, Format};
use crate::number::Number;
use crate::pattern::pattern;
use crate::reference;
use crate::registry::Stop;
use crate::tool::{Copy, Trouble};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The first whose `minimumReleaseAge` can except a version. An older one waits for nothing, or for what is there too.
const OLDEST: &str = "10.19.0";

const WORKSPACE_FILE: &str = "pnpm-workspace.yaml";
const DEPENDENCIES: [&str; 4] = ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"];

/// What is kept of a `package.json`, besides its dependencies. The rest says nothing of them.
const MANIFEST_FIELDS: [&str; 8] =
    ["name", "version", "private", "engines", "os", "cpu", "peerDependenciesMeta", "dependenciesMeta"];

/// The settings that only have names, versions or switches. One that is not here is not copied, and the lockfile is left.
const SETTINGS: [&str; 36] = [
    "allowBuilds",
    "allowedDeprecatedVersions",
    "autoInstallPeers",
    "blockExoticSubdeps",
    "catalogMode",
    "cleanupUnusedCatalogs",
    "dedupePeerDependents",
    "engineStrict",
    "excludeLinksFromLockfile",
    "hoist",
    "hoistPattern",
    "ignoredBuiltDependencies",
    "ignoredOptionalDependencies",
    "injectWorkspacePackages",
    "linkWorkspacePackages",
    "minimumReleaseAge",
    "minimumReleaseAgeExclude",
    "neverBuiltDependencies",
    "nodeLinker",
    "onlyBuiltDependencies",
    "packages",
    "peerDependencyRules",
    "preferWorkspacePackages",
    "publicHoistPattern",
    "resolutionMode",
    "saveExact",
    "savePrefix",
    "saveWorkspaceProtocol",
    "shamefullyHoist",
    "strictDepBuilds",
    "strictPeerDependencies",
    "supportedArchitectures",
    "trustPolicy",
    "trustPolicyExclude",
    "updateConfig",
    "verifyDepsBeforeRun",
];
/// Those that say where a package comes from, which is looked at too.
const SETTINGS_WITH_DEPENDENCIES: [&str; 4] = ["catalog", "catalogs", "overrides", "packageExtensions"];

/// Of `.npmrc`, by the same rule.
const NPMRC_SETTINGS: [&str; 10] = [
    "auto-install-peers",
    "dedupe-peer-dependents",
    "engine-strict",
    "link-workspace-packages",
    "node-linker",
    "resolution-mode",
    "save-exact",
    "save-prefix",
    "shamefully-hoist",
    "strict-peer-dependencies",
];

/// What every command has, so that it only works out the lockfile.
const HARMLESS: [&str; 4] =
    ["--lockfile-only", "--ignore-scripts", "--ignore-pnpmfile", "--config.blockExoticSubdeps=true"];

static EXACT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?$"));
static PACKAGE_MANAGER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^pnpm@[0-9]+\.[0-9]+\.[0-9]+(?:\+sha[0-9]+\.[0-9a-f]+)?$"));
/// A range or a tag, of the registry: it has no `:` nor `/`, which every address, folder and repository has.
static FROM_REGISTRY: LazyLock<Regex> = LazyLock::new(|| {
    let range = r"[\w\s.*+^~<>=|-]*";
    let name = r"(?:@[\w.-]+/)?[\w.-]+";
    pattern(&format!(r"^(?:(?:workspace:|catalog:)?{range}|npm:{name}(?:@{range})?|\${name})$"))
});

pub struct Pnpm<'job> {
    job: &'job Job<'job>,
    copy: Copy,
    folder: PathBuf,
    /// In minutes.
    age: u64,
    /// The rules of what goes without the wait.
    excluded: Vec<String>,
}

impl<'job> Pnpm<'job> {
    pub fn new(job: &'job Job) -> Result<Self, Stop> {
        if job.text.lines().any(|line| line.starts_with("pnpmfileChecksum:")) {
            return Err(Stop::Left("it is made with a .pnpmfile.cjs, whose code sbomer does not run".to_owned()));
        }
        let folder = Path::new(job.file).parent().unwrap_or(Path::new("")).to_owned();
        let mut pnpm = Pnpm { job, copy: Copy::new()?, folder, age: 0, excluded: Vec::new() };
        pnpm.copy.write(job.file, job.text)?;
        let npmrc = pnpm.beside(".npmrc");
        if job.exists(&npmrc) {
            pnpm.copy.write(&npmrc, &self::npmrc(&job.read(&npmrc)?)?)?;
        }
        let mut settings = pnpm.write(&HashMap::new())?;
        let age = WAIT_IN_DAYS * 24 * 60;
        pnpm.age = match settings.remove("minimumReleaseAge") {
            None => age,
            Some(own) => own.as_u64().ok_or_else(|| left(WORKSPACE_FILE, "minimumReleaseAge"))?.max(age),
        };
        pnpm.excluded = excluded(job, settings.remove("minimumReleaseAgeExclude").as_ref())?;
        check_version(pnpm.run(&["--version"], Vec::new()))?;
        Ok(pnpm)
    }

    fn beside(&self, file: &str) -> String {
        self.folder.join(file).to_string_lossy().into_owned()
    }

    fn manifest_of(&self, importer: &str) -> String {
        let folder = if importer == "." { self.folder.clone() } else { self.folder.join(importer) };
        folder.join("package.json").to_string_lossy().into_owned()
    }

    /// Writes the manifests and the settings in the copy, and gives all the settings.
    fn write(&self, changed: &HashMap<String, String>) -> Result<Map<String, Value>, Stop> {
        let read = |file: &str| changed.get(file).map_or_else(|| self.job.read(file), |text| Ok(text.clone()));
        let mut settings = workspace(self.job, &self.folder, read)?;
        for importer in importers(self.job)? {
            let file = self.manifest_of(&importer);
            let (manifest, own) = manifest(&file, &read(&file)?)?;
            self.copy.write(&file, &manifest)?;
            // pnpm only looks at those of the root.
            for (setting, value) in own.into_iter().filter(|_| importer == ".") {
                settings.entry(setting).or_insert(value);
            }
        }
        check_settings(&settings)?;
        // Without it, pnpm could take what has not waited.
        settings.remove("minimumReleaseAgeStrict");
        let mut written = settings.clone();
        // They go as arguments, with what sbomer adds.
        written.retain(|setting, _| !["minimumReleaseAge", "minimumReleaseAgeExclude"].contains(&setting.as_str()));
        written.entry("packages").or_insert_with(|| Value::from(vec!["."]));
        // JSON is YAML too.
        self.copy.write(&self.beside(WORKSPACE_FILE), &Value::Object(written).to_string())?;
        Ok(settings)
    }

    fn run(&self, command: &[&str], more: Vec<String>) -> Result<String, Trouble> {
        let mut arguments: Vec<String> = command.iter().map(|argument| (*argument).to_owned()).collect();
        arguments.extend(more);
        self.copy.run(&self.folder, "pnpm", &arguments, &[])
    }

    fn work_out(&self, command: &[&str], names: Vec<String>) -> Result<(), Stop> {
        let mut options = vec![format!("--config.minimumReleaseAge={}", self.age)];
        options.extend(self.excluded.iter().map(|package| format!("--config.minimumReleaseAgeExclude={package}")));
        options.extend(names);
        self.run(&[command, &HARMLESS].concat(), options).map_err(|trouble| tool_failed("pnpm", trouble))?;
        let accept = ["install", "--frozen-lockfile", "--config.minimumReleaseAge=0"];
        self.run(&[&accept[..], &HARMLESS].concat(), Vec::new()).map_err(|trouble| tool_failed("pnpm", trouble))?;
        Ok(())
    }
}

impl Project for Pnpm<'_> {
    fn update(&self) -> Result<(), Stop> {
        self.work_out(&["update", "--recursive", "--depth", "Infinity", "--no-save"], self.job.selected())
    }

    fn exacts(&self) -> Result<Vec<Exact>, Stop> {
        let mut found = Vec::new();
        for importer in importers(self.job)? {
            let file = self.manifest_of(&importer);
            let text = self.job.read(&file)?;
            let manifest: Value =
                serde_json::from_str(&text).map_err(|error| Stop::Failed(format!("{file}: {error}")))?;
            for field in DEPENDENCIES.into_iter().filter(|field| *field != "peerDependencies") {
                exacts_in(&file, &text, Format::Json, &[field], &manifest[field], &mut found)?;
            }
        }
        let file = self.beside(WORKSPACE_FILE);
        if self.job.exists(&file) {
            let text = self.job.read(&file)?;
            let settings = Value::Object(workspace(self.job, &self.folder, |file| self.job.read(file))?);
            exacts_in(&file, &text, Format::Yaml, &["catalog"], &settings["catalog"], &mut found)?;
            for (name, catalog) in settings["catalogs"].as_object().into_iter().flatten() {
                exacts_in(&file, &text, Format::Yaml, &["catalogs", name], catalog, &mut found)?;
            }
        }
        Ok(found)
    }

    fn apply(&self, manifests: &HashMap<String, String>) -> Result<(), Stop> {
        self.write(manifests)?;
        self.work_out(&["install", "--no-frozen-lockfile"], Vec::new())
    }

    fn lockfile(&self) -> Result<String, Stop> {
        Ok(self.copy.read(self.job.file)?)
    }

    fn restore(&self, lockfile: &str) -> Result<(), Stop> {
        Ok(self.copy.write(self.job.file, lockfile)?)
    }

    fn peers(&self) -> Option<BTreeSet<Unmet>> {
        let arguments = ["peers", "check", "--json", "--lockfile-only"].map(str::to_owned);
        // It fails when there is one that does not fit.
        let output = self.copy.output(&self.folder, "pnpm", &arguments, &[]).ok()?;
        peer_issues(&serde_json::from_slice(&output.stdout).ok()?)
    }

    fn is_unwaited(&self, name: &str, version: &str) -> bool {
        is_excepted(&self.excluded, name, version)
    }
}

/// The dependencies of a table of a manifest that have an exact version, also by another name: `npm:name@1.2.3`.
fn exacts_in(
    file: &str,
    text: &str,
    format: Format,
    table: &[&str],
    dependencies: &Value,
    found: &mut Vec<Exact>,
) -> Result<(), Stop> {
    for (key, asked) in dependencies.as_object().into_iter().flatten() {
        let Some(asked) = asked.as_str() else { continue };
        let (name, version) = match asked.strip_prefix("npm:") {
            Some(other) => other.rsplit_once('@').filter(|(name, _)| !name.is_empty()).unwrap_or((other, "")),
            None => (key.as_str(), asked),
        };
        if !EXACT.is_match(version) {
            continue;
        }
        let mut path: Vec<String> = table.iter().map(|key| (*key).to_owned()).collect();
        path.push(key.clone());
        let bytes = document::locate(format, text, &path).map_err(|error| Stop::Failed(format!("{file}: {error}")))?;
        let mut bytes = reference::unquoted(text, bytes);
        // An escape would leave it in another place.
        if text[bytes.clone()] != *asked {
            return Err(Stop::Left(format!("{file} does not write `{key}` as it is")));
        }
        bytes.start = bytes.end - version.len();
        found.push(Exact { name: name.to_owned(), file: file.to_owned(), bytes, version: version.to_owned() });
    }
    Ok(())
}

/// Each peer that does not fit: who asks for it, and in which package of the workspace.
fn peer_issues(said: &Value) -> Option<BTreeSet<Unmet>> {
    let mut issues = BTreeSet::new();
    for (importer, kinds) in said.as_object()? {
        for (kind, verb) in [("bad", "does not fit"), ("missing", "is missing")] {
            for (peer, asked) in kinds[kind].as_object()? {
                for asked in asked.as_array()?.iter().filter(|asked| asked["optional"] != true) {
                    let parents = asked["parents"].as_array()?.iter().filter_map(|parent| parent["name"].as_str());
                    let parents: Vec<_> = parents.map(str::to_owned).collect();
                    let place = if importer == "." { String::new() } else { format!(" in {importer}") };
                    let said = format!("{peer} {verb} for {}{place}", parents.join(" > "));
                    issues.insert(Unmet { said, names: parents.into_iter().chain([peer.clone()]).collect() });
                }
            }
        }
        for conflict in kinds["conflicts"].as_array()? {
            let peer = conflict.as_str()?;
            let said = format!("{peer} has no version that fits all");
            issues.insert(Unmet { said, names: BTreeSet::from([peer.to_owned()]) });
        }
    }
    Some(issues)
}

fn check_version(version: Result<String, Trouble>) -> Result<(), Stop> {
    let version = version.map_err(|trouble| tool_failed("pnpm", trouble))?;
    let oldest = Number::parse(OLDEST).expect("it is a number");
    let number = version.trim().split('-').next().and_then(Number::parse);
    if number.is_some_and(|number| !oldest.is_newer_than(&number)) {
        return Ok(());
    }
    Err(Stop::Left(format!("its pnpm is older than {OLDEST}, which cannot wait for a version to be a week old")))
}

/// What goes without the wait: what the lockfile already has, or pnpm refuses it whole, what the repository says, and
/// what is asked for `--now`. Each name has one rule, since some versions of pnpm only look at the first.
fn excluded(job: &Job, own: Option<&Value>) -> Result<Vec<String>, Stop> {
    let mut whole = BTreeSet::new();
    let mut versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for rule in own.and_then(Value::as_array).into_iter().flatten() {
        let rule = rule.as_str().ok_or_else(|| left(WORKSPACE_FILE, "minimumReleaseAgeExclude"))?;
        match rule.rsplit_once('@').filter(|(name, _)| !name.is_empty()) {
            Some((name, own)) => {
                versions.entry(name.to_owned()).or_default().extend(own.split("||").map(|own| own.trim().to_owned()));
            }
            None => {
                whole.insert(rule.to_owned());
            }
        }
    }
    for (name, here) in &job.before.versions {
        if job.now && job.names.contains(name) {
            whole.insert(name.clone());
        } else {
            versions.entry(name.clone()).or_default().extend(here.numbers.iter().cloned());
        }
    }
    versions.retain(|name, _| !whole.contains(name));
    let versions = versions
        .into_iter()
        .map(|(name, versions)| format!("{name}@{}", versions.into_iter().collect::<Vec<_>>().join(" || ")));
    Ok(whole.into_iter().chain(versions).collect())
}

/// Whether the repository lets a package go without the wait, by its own rules.
fn is_excepted(rules: &[String], name: &str, version: &str) -> bool {
    rules.iter().any(|rule| match rule.rsplit_once('@').filter(|(name, _)| !name.is_empty()) {
        Some((of, versions)) => of == name && versions.split("||").any(|own| own.trim() == version),
        None => {
            Regex::new(&format!("^{}$", regex::escape(rule).replace(r"\*", ".*"))).is_ok_and(|rule| rule.is_match(name))
        }
    })
}

/// The folders where pnpm looks for packages, which it would read out of the copy too.
fn check_packages(settings: &Map<String, Value>) -> Result<(), Stop> {
    let Some(folders) = settings.get("packages") else { return Ok(()) };
    let is_outside = |folder: &str| {
        let can_be_dots = folder.contains('.') && folder.contains(['{', '[', '(', '\\']);
        folder.contains("..") || can_be_dots || folder.trim_start_matches('!').starts_with(['/', '~'])
    };
    let is_inside = |folder: &Value| folder.as_str().is_some_and(|folder| !is_outside(folder));
    if folders.as_array().is_some_and(|folders| folders.iter().all(is_inside)) {
        return Ok(());
    }
    Err(Stop::Left("pnpm's `packages` has one that can be out of its folder".to_owned()))
}

fn left(file: &str, setting: &str) -> Stop {
    Stop::Left(format!(
        "{file} has `{setting}`, which sbomer does not know to run no code nor take packages from elsewhere"
    ))
}

/// The folders of the packages of the workspace, which the lockfile names.
fn importers(job: &Job) -> Result<BTreeSet<String>, Stop> {
    let documents: Vec<Value> = serde_saphyr::from_multiple(job.text)
        .map_err(|error| Stop::Failed(format!("it cannot be read: {}", error.without_snippet())))?;
    let importers = documents.iter().filter_map(|document| document["importers"].as_object()).flat_map(Map::keys);
    let importers: BTreeSet<String> = importers.cloned().collect();
    match importers.iter().find(|importer| importer.split('/').any(|part| part == "..") || importer.starts_with('/')) {
        Some(outside) => Err(Stop::Left(format!("its package `{outside}` is out of its folder"))),
        None => Ok(importers),
    }
}

fn workspace(
    job: &Job,
    folder: &Path,
    read: impl Fn(&str) -> Result<String, String>,
) -> Result<Map<String, Value>, Stop> {
    let beside = folder.join(WORKSPACE_FILE).to_string_lossy().into_owned();
    if !job.exists(&beside) {
        let mut above = folder.ancestors().skip(1).map(|above| above.join(WORKSPACE_FILE));
        return match above.find(|file| job.exists(&file.to_string_lossy())) {
            Some(file) => Err(Stop::Left(format!("it is inside the workspace of {}", file.display()))),
            None => Ok(Map::new()),
        };
    }
    let settings: Option<Map<String, Value>> = serde_saphyr::from_str(&read(&beside)?)
        .map_err(|error: serde_saphyr::Error| Stop::Failed(format!("{beside}: {}", error.without_snippet())))?;
    let settings = settings.unwrap_or_default();
    Ok(settings)
}

/// Every setting of pnpm, whichever file it comes from.
fn check_settings(settings: &Map<String, Value>) -> Result<(), Stop> {
    for (setting, value) in settings {
        if SETTINGS_WITH_DEPENDENCIES.contains(&setting.as_str()) {
            check_sources("pnpm's configuration", setting, value)?;
        } else if setting != "minimumReleaseAgeStrict" && !SETTINGS.contains(&setting.as_str()) {
            return Err(left("pnpm's configuration", setting));
        }
    }
    check_packages(settings)
}

/// Every text inside is a range of the registry.
fn check_sources(file: &str, name: &str, value: &Value) -> Result<(), Stop> {
    match value {
        Value::String(range) if FROM_REGISTRY.is_match(range) => Ok(()),
        Value::Object(inside) => inside.iter().try_for_each(|(name, value)| check_sources(file, name, value)),
        // `optional: true`, of a `peerDependenciesMeta`.
        Value::Bool(_) | Value::Null => Ok(()),
        _ => Err(Stop::Left(format!("in {file}, `{name}` does not come from the registry by its version"))),
    }
}

/// What of a `package.json` says its dependencies, and its settings of pnpm.
fn manifest(file: &str, text: &str) -> Result<(String, Map<String, Value>), Stop> {
    let cannot = |error: serde_json::Error| Stop::Failed(format!("{file}: {error}"));
    let whole: Map<String, Value> = serde_json::from_str(text).map_err(cannot)?;
    let (mut kept, mut settings) = (Map::new(), Map::new());
    for (field, value) in whole {
        match field.as_str() {
            "packageManager" => {
                if !value.as_str().is_some_and(|tool| PACKAGE_MANAGER.is_match(tool)) {
                    return Err(Stop::Left(format!("the `packageManager` of {file} is not an exact version of pnpm")));
                }
            }
            "devEngines" if value.get("packageManager").is_some() || value.get("runtime").is_some() => {
                return Err(left(file, "devEngines"));
            }
            "pnpm" => {
                settings = value.as_object().cloned().unwrap_or_default();
                continue;
            }
            "resolutions" => check_sources(file, &field, &value)?,
            name if DEPENDENCIES.contains(&name) => check_sources(file, &field, &value)?,
            name if MANIFEST_FIELDS.contains(&name) => {}
            _ => continue,
        }
        kept.insert(field, value);
    }
    Ok((Value::Object(kept).to_string(), settings))
}

fn npmrc(text: &str) -> Result<String, Stop> {
    let mut kept = String::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with(['#', ';'])) {
        let (setting, value) = line.split_once('=').unwrap_or((line, "true"));
        let (setting, value) = (setting.trim(), value.trim());
        if !NPMRC_SETTINGS.contains(&setting) || value.contains('$') {
            // What follows can be a token, and its name an address.
            let name = setting.rsplit(':').next().unwrap_or_default();
            return Err(left(".npmrc", name));
        }
        kept += &format!("{setting}={value}\n");
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_comes_from_the_registry_is() {
        for range in
            ["1.2.3", "^1.2", ">=1 <2 || 3.x", "*", "latest", "workspace:*", "catalog:", "npm:@a/b@^1", "$react"]
        {
            assert!(FROM_REGISTRY.is_match(range), "{range}");
        }
        for range in [
            "a/b",
            "github:a/b",
            "git+ssh://git@h.example/a.git",
            "https://h.example/a.tgz",
            "file:../a",
            "link:a",
            "npm:a@https://h.example/a.tgz",
            "git@h.example:a/b",
            "runtime:1.2.3",
        ] {
            assert!(!FROM_REGISTRY.is_match(range), "{range}");
        }
    }

    #[test]
    fn only_an_exact_version_of_pnpm_is_followed() {
        assert!(PACKAGE_MANAGER.is_match("pnpm@1.2.3+sha512.0123abc"));
        for tool in ["pnpm@https://h.example/a.tgz", "pnpm@1", "pnpm@^1.2.3", "yarn@1.2.3", "pnpm@1.2.3#a", "./a"] {
            assert!(!PACKAGE_MANAGER.is_match(tool), "{tool}");
        }
    }
}
