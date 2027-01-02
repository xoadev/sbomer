//! `Cargo.lock`. Cargo runs what its configuration names, which does not go to the copy, and nothing of a package.

use super::lockfile::{Job, Updated, WAIT_IN_DAYS, lowered, read, tool_failed};
use crate::number::Number;
use crate::pattern::pattern;
use crate::registry::Stop;
use crate::tool::Copy;
use crate::tracked;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;
use toml::{Table, Value};

/// The first with `registry.global-min-publish-age`. An older one ignores it.
const OLDEST: &str = "1.100.0";

/// What of its configuration decides which packages there are, and is not what sbomer can keep.
const DECISIVE: [&str; 7] = ["include", "patch", "paths", "registries", "registry", "resolver", "source"];

/// What a dependency has when it does not come from crates.io.
const FOREIGN: [&str; 3] = ["git", "registry", "registry-index"];

static CHANNEL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:[0-9]+\.[0-9]+(?:\.[0-9]+)?|stable|beta|nightly(?:-[0-9-]+)?)$"));

pub fn update(job: &Job) -> Result<Updated, Stop> {
    let folder = Path::new(job.file).parent().unwrap_or(Path::new(""));
    let toolchain = settings(job, folder)?;
    let copy = Copy::new()?;
    for file in tracked::files(job.root)? {
        if tracked::name(&file) == "Cargo.toml" {
            let text = job.read(&file)?;
            check_manifest(&file, &text)?;
            copy.write(&file, &text)?;
        } else if Path::new(&file).extension().is_some_and(|extension| extension == "rs") {
            // Cargo looks for the files of each target, and does not read them.
            copy.write(&file, "")?;
        }
    }
    copy.write(job.file, job.text)?;

    let age = if job.now { "0".to_owned() } else { format!("{WAIT_IN_DAYS} days") };
    let mut variables = vec![("CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE", age.as_str())];
    variables.extend(toolchain.as_deref().map(|channel| ("RUSTUP_TOOLCHAIN", channel)));
    let cargo = |arguments: &[String]| {
        copy.run(folder, "cargo", arguments, &variables).map_err(|trouble| tool_failed("cargo", trouble))
    };
    check_version(&cargo(&["--version".to_owned()])?)?;

    let mut kept = BTreeSet::new();
    loop {
        let mut update = vec!["update".to_owned()];
        update.extend(specs(job, &kept));
        if update.len() > 1 || (job.names.is_empty() && kept.is_empty()) {
            cargo(&update)?;
        }
        let text = copy.read(job.file)?;
        // Cargo goes back to an older version when the one that there is has not waited enough.
        let lowered = lowered(job.before, &read(job.file, &text)?.versions);
        if lowered.is_empty() {
            break;
        }
        if lowered.iter().all(|name| kept.contains(name)) {
            return Err(Stop::Left(format!("Cargo goes back to an older {}", Vec::from_iter(lowered).join(", "))));
        }
        kept.extend(lowered);
        copy.write(job.file, job.text)?;
    }
    cargo(&["update", "--workspace", "--locked"].map(str::to_owned))?;
    Ok(Updated { text: copy.read(job.file)? })
}

/// The packages to move, as Cargo names them: none means all.
fn specs(job: &Job, kept: &BTreeSet<String>) -> Vec<String> {
    if job.names.is_empty() && job.held.is_empty() && kept.is_empty() {
        return Vec::new();
    }
    let wanted = job.before.iter().filter(|(name, _)| job.wants(name) && !kept.contains(*name));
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

fn check_manifest(file: &str, text: &str) -> Result<(), Stop> {
    match foreign(&Value::Table(table(file, text)?)) {
        Some(name) => Err(Stop::Left(format!("in {file}, `{name}` does not come from crates.io"))),
        None => Ok(()),
    }
}

/// A dependency that does not come from crates.io, in any table of them.
fn foreign(value: &Value) -> Option<String> {
    let table = value.as_table()?;
    table.iter().find_map(|(key, value)| {
        let inside = value.as_table()?;
        let is_foreign = |dependency: &Value| {
            dependency.as_table().is_some_and(|dependency| FOREIGN.iter().any(|key| dependency.contains_key(*key)))
        };
        let dependencies =
            || inside.iter().find(|(_, dependency)| is_foreign(dependency)).map(|(name, _)| name.clone());
        match key.as_str() {
            "dependencies" | "dev-dependencies" | "build-dependencies" | "replace" => dependencies(),
            "patch" => inside.values().find_map(|source| {
                let patched = source.as_table()?.iter().find(|(_, dependency)| is_foreign(dependency))?;
                Some(patched.0.clone())
            }),
            "workspace" | "target" => foreign(value),
            // Each platform inside `target`.
            _ if inside.keys().any(|key| key.ends_with("dependencies")) => foreign(value),
            _ => None,
        }
    })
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
    fn a_dependency_out_of_crates_io_is_found_wherever_it_is() {
        for table in [
            "[dependencies]\na = {git = \"https://h.example/a\"}",
            "[workspace.dependencies]\na = {version = \"1\", registry = \"b\"}",
            "[target.'cfg(unix)'.build-dependencies.a]\ngit = \"ext::evil\"",
            "[patch.crates-io]\na = {git = \"https://h.example/a\"}",
        ] {
            assert!(check_manifest("Cargo.toml", table).is_err(), "{table}");
        }
        let usual = "[dependencies]\ngit = \"1\"\na = {path = \"../a\"}\n[features]\ngit = []\n[package.metadata.a]\ngit = \"b\"";
        assert!(check_manifest("Cargo.toml", usual).is_ok());
    }
}
