//! Runs the tool of an ecosystem in a copy of what it needs, out of the repository, so that no file of it is read or
//! written but those that sbomer puts there. What runs is the tool, and never what a file of the repository says.

use crate::address;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

/// What a tool gets from the environment: how to find it and how to reach the network. No token is in it.
const PASSED: [&str; 13] = [
    "PATH",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CARGO_HTTP_CAINFO",
    "NODE_EXTRA_CA_CERTS",
];

/// Where the tools keep their own versions, which are not fetched again each time, and where that is by default.
const TOOL_HOMES: [(&str, &str); 2] = [("RUSTUP_HOME", ".rustup"), ("COREPACK_HOME", ".cache/node/corepack")];

/// What a tool would read from a folder above the copy.
const READ_FROM_ABOVE: [&str; 8] = [
    ".cargo",
    ".npmrc",
    ".pnpmfile.cjs",
    "Cargo.toml",
    "package.json",
    "pnpm-workspace.yaml",
    "rust-toolchain",
    "rust-toolchain.toml",
];

pub enum Trouble {
    NotInstalled,
    /// What it said, in one line.
    Failed(String),
}

pub struct Copy {
    files: TempDir,
    home: TempDir,
}

impl Copy {
    pub fn new() -> Result<Self, String> {
        let new = || tempfile::Builder::new().prefix("sbomer-").tempdir();
        let cannot = |error| format!("cannot make a temporary directory: {error}");
        let (files, home) = (new().map_err(cannot)?, new().map_err(cannot)?);
        let above = files.path().ancestors().skip(1);
        let mut read = above.flat_map(|folder| READ_FROM_ABOVE.map(|file| folder.join(file)));
        if let Some(file) = read.find(|file| file.symlink_metadata().is_ok()) {
            return Err(format!("the tool would read {} too: set TMPDIR to another folder", file.display()));
        }
        Ok(Copy { files, home })
    }

    /// `file` is relative to the root of the repository. One that could be out of the copy is refused.
    pub fn write(&self, file: &str, text: &str) -> Result<(), String> {
        if !Path::new(file).components().all(|part| matches!(part, Component::Normal(_))) {
            return Err(format!("`{file}` is not a path inside the repository"));
        }
        let path = self.files.path().join(file);
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all);
        made.and_then(|()| std::fs::write(&path, text)).map_err(|error| format!("cannot copy {file}: {error}"))
    }

    pub fn read(&self, file: &str) -> Result<String, String> {
        std::fs::read_to_string(self.files.path().join(file)).map_err(|error| format!("it left no {file}: {error}"))
    }

    /// Runs it in a folder of the copy, and gives what it prints.
    pub fn run(
        &self,
        folder: &Path,
        program: &str,
        arguments: &[String],
        variables: &[(&str, &str)],
    ) -> Result<String, Trouble> {
        let output = self.output(folder, program, arguments, variables)?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let said = [output.stderr, output.stdout].map(|said| String::from_utf8_lossy(&said).into_owned());
        Err(Trouble::Failed(reason(&said.join("\n"))))
    }

    /// The same, when what it prints counts although it fails.
    pub fn output(
        &self,
        folder: &Path,
        program: &str,
        arguments: &[String],
        variables: &[(&str, &str)],
    ) -> Result<Output, Trouble> {
        let mut tool = Command::new(program);
        tool.args(arguments).current_dir(self.files.path().join(folder)).stdin(Stdio::null()).env_clear();
        tool.envs(PASSED.iter().filter_map(|name| Some((name, std::env::var_os(name)?))));
        tool.envs(TOOL_HOMES.iter().filter_map(|(name, default)| {
            let default = || Some(PathBuf::from(std::env::var_os("HOME")?).join(default).into_os_string());
            Some((name, std::env::var_os(name).or_else(default)?))
        }));
        tool.env("HOME", self.home.path()).env("CARGO_HOME", self.home.path().join("cargo"));
        tool.env("CI", "1")
            .env("COREPACK_ENABLE_DOWNLOAD_PROMPT", "0")
            .env("COREPACK_ENV_FILE", "0")
            .envs(variables.iter().copied());
        tool.output().map_err(|error| match error.kind() {
            ErrorKind::NotFound => Trouble::NotInstalled,
            _ => Trouble::Failed(error.to_string()),
        })
    }
}

/// The line that says what went wrong and the next one, which says why, or the last one.
fn reason(said: &str) -> String {
    const LONGEST: usize = 300;
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let wrong = lines.iter().position(|line| line.to_ascii_lowercase().contains("err"));
    let first = wrong.unwrap_or(lines.len().saturating_sub(1));
    let line = lines.iter().skip(first).take(2).copied().collect::<Vec<_>>().join(": ");
    let line = if line.is_empty() { "it says nothing".to_owned() } else { line };
    address::message(line.chars().filter(|letter| !letter.is_control()).take(LONGEST).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_written_out_of_the_copy() {
        let copy = Copy::new().unwrap();
        for file in ["../a", "a/../../b", "a/../b", "/tmp/a", "./a", ""] {
            assert!(copy.write(file, "").is_err(), "{file}");
        }
        assert!(copy.write("a/b/c", "").is_ok());
    }

    #[test]
    fn the_reason_is_short_with_no_address() {
        assert_eq!(reason("start\nerror: \u{1b}[31mno\n  why\nhelp: a"), "error: [31mno: why");
        assert_eq!(reason("one\ntwo\n"), "two");
        assert!(!reason("error: https://user:s3cret@a.example failed").contains("s3cret"));
    }
}
