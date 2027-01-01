// Each file of tests compiles it, and uses what it needs.
#![allow(dead_code, reason = "not every file of tests uses everything")]

pub mod registries;

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

pub fn repository(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (file, text) in files {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
}

pub fn sbomer(command: &str, root: &Path, arguments: &[&str]) -> Output {
    let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    sbomer.arg(command).arg("--root").arg(root).args(arguments).output().unwrap()
}

pub fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

pub fn git(root: &Path, arguments: &[&str]) {
    assert!(Command::new("git").arg("-C").arg(root).args(arguments).status().unwrap().success());
}
