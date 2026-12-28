//! The files git tracks, and which of them carry versions.

use regex::Regex;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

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

static COMPOSE_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:docker-)?compose(?:\.[^/]+)?\.ya?ml$").expect("a fixed expression"));

pub fn is_lockfile(file: &str) -> bool {
    LOCKFILES.contains(&name(file))
}

pub fn is_compose_file(file: &str) -> bool {
    COMPOSE_FILE.is_match(name(file))
}

/// Whether a file has versions, but for the Dockerfiles, whose images say it.
pub fn carries_versions(file: &str) -> bool {
    is_lockfile(file) || TOOL_FILES.contains(&name(file)) || is_compose_file(file)
}

/// The last part of a path.
pub fn name(file: &str) -> &str {
    file.rsplit('/').next().unwrap_or(file)
}

/// What git tells a hook about the repository it runs for, which may not be the one to read.
const GIT_ENVIRONMENT: [&str; 7] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_WORK_TREE",
];

/// The files git tracks under `root`, relative to it and in order. One that is deleted is still tracked until the deletion
/// is staged, and is not here.
pub fn files(root: &Path) -> Result<Vec<String>, String> {
    let listed = git(root, &["ls-files", "-z"])?;
    let files: Vec<_> = listed.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect();
    if files.is_empty() {
        return Err(format!("git tracks no file in {}, so there is nothing to check", root.display()));
    }
    let is_deleted =
        |file: &String| root.join(file).symlink_metadata().is_err_and(|error| error.kind() == ErrorKind::NotFound);
    Ok(files.into_iter().filter(|file| !is_deleted(file)).collect())
}

/// What a git command says of the repository of `root`.
pub fn git(root: &Path, arguments: &[&str]) -> Result<String, String> {
    let mut git = Command::new("git");
    git.arg("-C").arg(root).args(arguments);
    for variable in GIT_ENVIRONMENT {
        git.env_remove(variable);
    }
    let output =
        git.output().map_err(|error| format!("cannot run git, which says what files the repository has: {error}"))?;
    if !output.status.success() {
        let command = arguments.first().copied().unwrap_or_default();
        return Err(format!("git {command}: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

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
