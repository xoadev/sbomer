use crate::config::{Config, Exception, FILE, Field, Reference, Target};
use crate::dockerfile::{self, Image};
use crate::problem::{Kind, Problem};
use crate::reference::{self, Version};
use crate::{JSON_FORMAT, Outcome};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;
use time::{Date, OffsetDateTime};

const LOCKFILES: [&str; 25] = [
    ".terraform.lock.hcl",
    "Cargo.lock",
    "Gemfile.lock",
    "Package.resolved",
    "Pipfile.lock",
    "Podfile.lock",
    "bun.lock",
    "bun.lockb",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "go.sum",
    "gradle.lockfile",
    "mix.lock",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "packages.lock.json",
    "pdm.lock",
    "pixi.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "pubspec.lock",
    "pylock.toml",
    "uv.lock",
    "yarn.lock",
];

const TOOL_FILES: [&str; 8] = [
    ".node-version",
    ".nvmrc",
    ".python-version",
    ".tool-versions",
    "codemagic.yaml",
    "gradle-wrapper.properties",
    "libs.versions.toml",
    "rust-toolchain.toml",
];

static COMPOSE_FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:docker-)?compose(?:\.[^/]+)?\.ya?ml$"));
static MOVING_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:latest|stable|lts)\b"));
/// Up to four digits: a longer number is a date or a build, which does not move.
static ONLY_MAJOR: LazyLock<Regex> = LazyLock::new(|| pattern(r"^v?\d{1,4}(?:-\D*)?$"));
static RANGE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[~^<>!(\[]|[*|,\s]|\.[xX+](?:\.|$)"));

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("a fixed expression")
}

/// A reference that is not broken, and what it reads.
struct Reading<'config> {
    reference: &'config Reference,
    versions: Vec<Version>,
}

pub fn run(root: &Path, config: &Config, json: bool) -> Result<Outcome, String> {
    let problems = problems(root, config, OffsetDateTime::now_utc().date())?;
    let stdout = if json {
        let document = json!({ "format": JSON_FORMAT, "problems": problems });
        serde_json::to_string_pretty(&document).expect("problems are only text") + "\n"
    } else if problems.is_empty() {
        "no problems\n".to_owned()
    } else {
        problems.iter().map(|problem| format!("{problem}\n")).collect()
    };
    Ok(Outcome { stdout, stderr: String::new(), problems: !problems.is_empty() })
}

fn problems(root: &Path, config: &Config, today: Date) -> Result<Vec<Problem>, String> {
    let mut problems = Vec::new();
    let mut readings = Vec::new();
    let mut broken = Vec::new();
    for reference in config.references() {
        match reference::read(root, reference) {
            Ok(versions) => readings.push(Reading { reference, versions }),
            Err(reason) => {
                problems.push(Problem::broken(reference, &reason));
                broken.push(reference);
            }
        }
    }
    let mut different = different(&readings);
    problems.extend(exceptions(&config.exceptions, &mut different, &broken, today));
    problems.extend(different.into_values());
    problems.extend(unpinned(&readings));
    problems.extend(undeclared(root, config, &readings, &broken)?);
    Ok(problems)
}

/// What two references to the same name are compared by.
fn comparable<'version>(reference: &Reference, version: &'version Version) -> &'version str {
    if is_image(reference) { reference::without_variant(&version.text) } else { &version.text }
}

fn is_image(reference: &Reference) -> bool {
    matches!(reference.target, Target::Version { field: Field::Image(_), .. })
}

/// Each name that has different versions.
fn different<'config>(readings: &[Reading<'config>]) -> IndexMap<&'config str, Problem> {
    let mut by_name: IndexMap<&str, Vec<(&Reference, &Version)>> = IndexMap::new();
    for Reading { reference, versions } in readings {
        by_name.entry(reference.name()).or_default().extend(versions.iter().map(|version| (*reference, version)));
    }
    by_name.retain(|_, found| {
        found.iter().map(|(reference, version)| comparable(reference, version)).collect::<IndexSet<_>>().len() > 1
    });
    let problem = |(name, found): (&'config str, Vec<(&Reference, &Version)>)| {
        let places: Vec<_> = found.iter().map(|(reference, version)| place(&reference.file, version)).collect();
        let problem = Problem {
            kind: Kind::Different,
            name: name.to_owned(),
            files: unique(found.iter().map(|(reference, _)| reference.file.clone())),
            versions: unique(found.iter().map(|(_, version)| version.text.clone())),
            message: places.join(", "),
        };
        (name, problem)
    };
    by_name.into_iter().map(problem).collect()
}

fn place(file: &str, version: &Version) -> String {
    let text = if version.text.is_empty() { "no version" } else { &version.text };
    format!("{text} in {file}:{}", version.positions[0].line)
}

fn unique(values: impl Iterator<Item = String>) -> Vec<String> {
    values.collect::<IndexSet<_>>().into_iter().collect()
}

/// Takes out of `different` what an exception hides. One that has expired hides nothing.
fn exceptions(
    exceptions: &[Exception],
    different: &mut IndexMap<&str, Problem>,
    broken: &[&Reference],
    today: Date,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    for Exception { name, until, reason, line } in exceptions {
        let is_broken = broken.iter().any(|reference| reference.name() == name);
        let (kind, message) = if !different.contains_key(name.as_str()) {
            if is_broken {
                continue;
            }
            (Kind::UnusedException, format!("its versions do not differ: remove it ({FILE}:{line})"))
        } else if *until < today {
            (Kind::ExpiredException, format!("it lasted until {until} ({FILE}:{line}): {reason}"))
        } else {
            different.shift_remove(name.as_str());
            continue;
        };
        problems.push(Problem {
            kind,
            name: name.clone(),
            files: vec![FILE.to_owned()],
            versions: Vec::new(),
            message,
        });
    }
    problems
}

fn unpinned(readings: &[Reading]) -> Vec<Problem> {
    let mut problems = Vec::new();
    for Reading { reference, versions } in readings {
        for version in versions.iter().filter(|version| {
            let has_digest = is_image(reference) && version.text.contains("sha256:");
            !has_digest && !is_pinned(comparable(reference, version))
        }) {
            problems.push(Problem {
                kind: Kind::Unpinned,
                name: reference.name().to_owned(),
                files: vec![reference.file.clone()],
                versions: vec![version.text.clone()],
                message: place(&reference.file, version),
            });
        }
    }
    problems
}

/// Whether a version always means the same thing. One with no digit at all is a name, which moves (`latest`, `edge`).
fn is_pinned(version: &str) -> bool {
    let is_name = !version.contains(|character: char| character.is_ascii_digit()) || MOVING_NAME.is_match(version);
    let is_variable = version.contains('$');
    !(is_name || is_variable || ONLY_MAJOR.is_match(version) || RANGE.is_match(version))
}

/// What git tracks and carries versions, and no component names.
fn undeclared(
    root: &Path,
    config: &Config,
    readings: &[Reading],
    broken: &[&Reference],
) -> Result<Vec<Problem>, String> {
    let mut problems = Vec::new();
    for file in tracked_files(root)? {
        let is_declared = config.references().any(|reference| reference.file == file);
        if dockerfile::is_dockerfile(&file) {
            // A deleted file is still tracked until the deletion is staged, and a link out is not the repository's.
            let Ok(path) = reference::inside(root, &file) else { continue };
            let text = std::fs::read_to_string(path).map_err(|error| format!("{file}: {error}"))?;
            let images = dockerfile::images(&text);
            if !is_declared && !images.is_empty() {
                let names = unique(images.iter().map(|image| image.name.clone())).join(", ");
                problems.push(undeclared_file(&file, &format!("no component names it, and it takes {names}")));
            } else if !broken.iter().any(|reference| reference.file == file) {
                problems.extend(undeclared_images(&file, &images, readings));
            }
        } else if !is_declared && carries_versions(&file) && root.join(&file).exists() {
            problems.push(undeclared_file(&file, "no component names it"));
        }
    }
    Ok(problems)
}

fn undeclared_file(file: &str, message: &str) -> Problem {
    Problem {
        kind: Kind::Undeclared,
        name: file.to_owned(),
        files: vec![file.to_owned()],
        versions: Vec::new(),
        message: message.to_owned(),
    }
}

fn undeclared_images(file: &str, images: &[Image], readings: &[Reading]) -> Vec<Problem> {
    let mut by_name: IndexMap<&str, Vec<&Image>> = IndexMap::new();
    for image in images.iter().filter(|image| !readings.iter().any(|reading| declares(reading, file, images, image))) {
        by_name.entry(&image.name).or_default().push(image);
    }
    let problem = |(name, found): (&str, Vec<&Image>)| Problem {
        kind: Kind::Undeclared,
        name: name.to_owned(),
        files: vec![file.to_owned()],
        versions: unique(found.iter().map(|image| image.version.clone())),
        message: format!("no component names this image of {file}"),
    };
    by_name.into_iter().map(problem).collect()
}

/// Whether a reference reads the version of an image, by its name or with an expression.
fn declares(reading: &Reading, file: &str, images: &[Image], image: &Image) -> bool {
    if reading.reference.file != file {
        return false;
    }
    if let Target::Version { field: Field::Image(name), .. } = &reading.reference.target {
        return dockerfile::named(images, name).contains(&image);
    }
    let mut positions = reading.versions.iter().flat_map(|version| &version.positions);
    positions.any(|position| position.start < image.bytes.end && image.bytes.start < position.end)
}

fn carries_versions(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    LOCKFILES.contains(&name) || TOOL_FILES.contains(&name) || COMPOSE_FILE.is_match(name)
}

/// The files git tracks under `root`, relative to it.
fn tracked_files(root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git").arg("-C").arg(root).args(["ls-files", "-z"]).output();
    let output =
        output.map_err(|error| format!("cannot run git, which says what files the repository has: {error}"))?;
    if !output.status.success() {
        return Err(format!("git ls-files: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    let files = output.stdout.split(|byte| *byte == 0).filter(|file| !file.is_empty());
    Ok(files.map(|file| String::from_utf8_lossy(file).into_owned()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn a_version_that_moves_is_not_pinned() {
        for version in [
            "",
            "latest",
            "stable",
            "stable-slim",
            "lts",
            "lts/*",
            "lts-26",
            "edge",
            "26",
            "v26",
            "26-rc",
            "^1.2.3",
            "~1.2",
            "~> 1.2",
            ">=1.2.3",
            ">=1.2, <2",
            "1.x",
            "1.2.x",
            "1.2.*",
            "1.2.+",
            "[1.2,2.0)",
            "1.2.3 || 2.0.0",
            "$NODE",
        ] {
            assert!(!is_pinned(version), "{version}");
        }
    }

    #[test]
    fn a_version_that_stays_is_pinned() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for version in ["1.2.3", "v1.2.3", "26.1", "1.2.3+build", "=1.2.3", "20270101", commit] {
            assert!(is_pinned(version), "{version}");
        }
    }

    #[test]
    fn an_exception_still_counts_on_its_last_day() {
        let day = date!(2027 - 06 - 30);
        let exception = [Exception { name: "node".to_owned(), until: day, reason: "why".to_owned(), line: 1 }];
        let kinds = |today: Date| {
            let mut different = IndexMap::from([("node", undeclared_file("a", "b"))]);
            exceptions(&exception, &mut different, &[], today).iter().map(|problem| problem.kind).collect::<Vec<_>>()
        };
        assert_eq!(kinds(day), []);
        assert_eq!(kinds(day.next_day().unwrap()), [Kind::ExpiredException]);
    }

    #[test]
    fn files_that_carry_versions_are_known_by_their_name() {
        for file in ["Cargo.lock", "a/pnpm-lock.yaml", "a/.nvmrc", "compose.yaml", "a/docker-compose.dev.yml"] {
            assert!(carries_versions(file), "{file}");
        }
        for file in ["my-Cargo.lock", "Cargo.toml", "package.json", ".github/workflows/check.yml", "decompose.yaml"] {
            assert!(!carries_versions(file), "{file}");
        }
    }
}
