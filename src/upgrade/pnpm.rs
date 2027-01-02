//! `pnpm-lock.yaml`. pnpm runs code that its configuration names, so the copy only has the settings that are known not to
//! be that, written again by sbomer, and a lockfile with any other is left.

use super::lockfile::{Job, Updated, WAIT_IN_DAYS, tool_failed};
use crate::number::Number;
use crate::pattern::pattern;
use crate::registry::Stop;
use crate::tool::{Copy, Trouble};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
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

static PACKAGE_MANAGER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^pnpm@[0-9]+\.[0-9]+\.[0-9]+(?:\+sha[0-9]+\.[0-9a-f]+)?$"));
/// A range or a tag, of the registry: it has no `:` nor `/`, which every address, folder and repository has.
static FROM_REGISTRY: LazyLock<Regex> = LazyLock::new(|| {
    let range = r"[\w\s.*+^~<>=|-]*";
    let name = r"(?:@[\w.-]+/)?[\w.-]+";
    pattern(&format!(r"^(?:(?:workspace:|catalog:)?{range}|npm:{name}(?:@{range})?|\${name})$"))
});

pub fn update(job: &Job) -> Result<Updated, Stop> {
    if job.text.lines().any(|line| line.starts_with("pnpmfileChecksum:")) {
        return Err(Stop::Left("it is made with a .pnpmfile.cjs, whose code sbomer does not run".to_owned()));
    }
    let copy = Copy::new()?;
    let folder = Path::new(job.file).parent().unwrap_or(Path::new(""));
    let beside = |file: &str| folder.join(file).to_string_lossy().into_owned();
    let mut settings = workspace(job, folder)?;
    for importer in importers(job)? {
        let is_root = importer == ".";
        let importer = if is_root { folder.to_owned() } else { folder.join(importer) };
        let file = importer.join("package.json").to_string_lossy().into_owned();
        let (manifest, own) = manifest(&file, &job.read(&file)?)?;
        copy.write(&file, &manifest)?;
        // pnpm only looks at those of the root.
        for (setting, value) in own.into_iter().filter(|_| is_root) {
            settings.entry(setting).or_insert(value);
        }
    }
    check_settings(&settings)?;
    // Without it, pnpm could take what has not waited.
    settings.remove("minimumReleaseAgeStrict");
    if job.exists(&beside(".npmrc")) {
        copy.write(&beside(".npmrc"), &npmrc(&job.read(&beside(".npmrc"))?)?)?;
    }
    copy.write(job.file, job.text)?;
    let age = WAIT_IN_DAYS * 24 * 60;
    let age = match settings.remove("minimumReleaseAge") {
        None => age,
        Some(own) => own.as_u64().ok_or_else(|| left(WORKSPACE_FILE, "minimumReleaseAge"))?.max(age),
    };
    let excluded = excluded(job, settings.remove("minimumReleaseAgeExclude").as_ref())?;
    settings.entry("packages").or_insert_with(|| Value::from(vec!["."]));
    // JSON is YAML too.
    copy.write(&beside(WORKSPACE_FILE), &Value::Object(settings).to_string())?;

    let pnpm = |arguments: Vec<String>| copy.run(folder, "pnpm", &arguments, &[]);
    check_version(pnpm(vec!["--version".to_owned()]))?;
    let common = ["--lockfile-only", "--ignore-scripts", "--ignore-pnpmfile", "--config.blockExoticSubdeps=true"];
    let common = || common.map(str::to_owned).into_iter();
    let mut update: Vec<String> =
        ["update", "--recursive", "--depth", "Infinity", "--no-save"].map(str::to_owned).into();
    update.extend(common());
    update.push(format!("--config.minimumReleaseAge={age}"));
    update.extend(excluded.iter().map(|package| format!("--config.minimumReleaseAgeExclude={package}")));
    update.extend(job.selected());
    pnpm(update).map_err(|trouble| tool_failed("pnpm", trouble))?;
    let mut accept: Vec<String> =
        ["install", "--frozen-lockfile", "--config.minimumReleaseAge=0"].map(str::to_owned).into();
    accept.extend(common());
    pnpm(accept).map_err(|trouble| tool_failed("pnpm", trouble))?;
    Ok(Updated {
        text: copy.read(job.file)?,
        unwaited: Box::new(move |name, version| is_excepted(&excluded, name, version)),
    })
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

fn workspace(job: &Job, folder: &Path) -> Result<Map<String, Value>, Stop> {
    let beside = folder.join(WORKSPACE_FILE).to_string_lossy().into_owned();
    if !job.exists(&beside) {
        let mut above = folder.ancestors().skip(1).map(|above| above.join(WORKSPACE_FILE));
        return match above.find(|file| job.exists(&file.to_string_lossy())) {
            Some(file) => Err(Stop::Left(format!("it is inside the workspace of {}", file.display()))),
            None => Ok(Map::new()),
        };
    }
    let settings: Option<Map<String, Value>> = serde_saphyr::from_str(&job.read(&beside)?)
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
