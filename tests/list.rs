mod common;

use common::{repository, sbomer, text};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const CONFIG: &str = r"components:
  server:
    - server/pnpm-lock.yaml
    - node: server/Dockerfile#node
    - pnpm: server/Dockerfile#/pnpm@(\S+)/
  app:
    - app/pubspec.lock
    - flutter: app/pubspec.yaml#environment.flutter
  dev:
    - node: tools/Dockerfile#node
    - pnpm: tools/setup.sh#PNPM_VERSION
";

fn example() -> TempDir {
    repository(&[
        ("sbomer.yaml", CONFIG),
        ("server/pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
        ("server/Dockerfile", "FROM node:1.2.3 AS build\nRUN npm i -g pnpm@4.5.6\nFROM node:1.2.3-slim\n"),
        ("app/pubspec.lock", "packages: {}\n"),
        ("app/pubspec.yaml", "name: app\nenvironment:\n  flutter: 7.8.9\n"),
        ("tools/Dockerfile", "FROM node:1.2.3\n"),
        ("tools/setup.sh", "#!/bin/sh\nPNPM_VERSION=4.5.6\n"),
    ])
}

fn list(root: &Path, arguments: &[&str]) -> Output {
    sbomer("list", root, arguments)
}

#[test]
fn prints_each_component_with_its_versions_and_files() {
    let output = list(example().path(), &[]);
    let expected = "\
server
  server/pnpm-lock.yaml
  node     1.2.3       server/Dockerfile:1
  node     1.2.3-slim  server/Dockerfile:3
  pnpm     4.5.6       server/Dockerfile:2

app
  app/pubspec.lock
  flutter  7.8.9       app/pubspec.yaml:3

dev
  node     1.2.3       tools/Dockerfile:1
  pnpm     4.5.6       tools/setup.sh:2
";
    assert_eq!(text(&output.stdout), expected);
    assert_eq!(text(&output.stderr), "");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn json_gives_the_same() {
    let output = list(example().path(), &["--json"]);
    let listing: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listing["format"], 1);
    assert_eq!(listing["problems"], json!([]));
    let summary: Vec<Value> = listing["components"].as_array().unwrap().iter().map(summary).collect();
    assert_eq!(
        summary,
        [
            json!([
                "server",
                ["server/pnpm-lock.yaml"],
                [
                    ["node", "1.2.3", "server/Dockerfile", 1],
                    ["node", "1.2.3-slim", "server/Dockerfile", 3],
                    ["pnpm", "4.5.6", "server/Dockerfile", 2],
                ]
            ]),
            json!(["app", ["app/pubspec.lock"], [["flutter", "7.8.9", "app/pubspec.yaml", 3]]]),
            json!(["dev", [], [["node", "1.2.3", "tools/Dockerfile", 1], ["pnpm", "4.5.6", "tools/setup.sh", 2],]]),
        ]
    );
    assert_eq!(
        listing["components"][2]["versions"][1]["positions"],
        json!([{"line": 2, "column": 14, "start": 23, "end": 28, "text": "4.5.6"}])
    );
}

fn summary(component: &Value) -> Value {
    let versions =
        component["versions"].as_array().unwrap().iter().map(|version| {
            json!([version["name"], version["version"], version["file"], version["positions"][0]["line"]])
        });
    json!([component["name"], component["lockfiles"], versions.collect::<Vec<_>>()])
}

#[test]
fn a_broken_reference_exits_with_1_and_the_rest_is_still_listed() {
    let root = example();
    std::fs::remove_file(root.path().join("server/pnpm-lock.yaml")).unwrap();
    std::fs::write(root.path().join("tools/setup.sh"), "").unwrap();
    let output = list(root.path(), &[]);
    assert_eq!(
        text(&output.stderr),
        "broken reference: server/pnpm-lock.yaml: server/pnpm-lock.yaml (sbomer.yaml:3): the file does not exist\n\
         broken reference: pnpm: tools/setup.sh#PNPM_VERSION (sbomer.yaml:11): the file does not set `PNPM_VERSION`\n"
    );
    assert!(text(&output.stdout).contains("tools/Dockerfile:1"));
    assert_eq!(output.status.code(), Some(1));

    let output = list(root.path(), &["--json"]);
    let listing: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listing["problems"][1]["kind"], "broken-reference");
    assert_eq!(listing["problems"][1]["name"], "pnpm");
    assert_eq!(listing["problems"][1]["files"], json!(["tools/setup.sh"]));
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn no_sbomer_yaml_a_wrong_one_and_wrong_usage_exit_with_2() {
    let empty = repository(&[]);
    let wrong = repository(&[("sbomer.yaml", "components:\n  a:\n    - b: c\n")]);
    for (output, reason) in [
        (list(empty.path(), &[]), "sbomer.yaml: the file does not exist"),
        (list(wrong.path(), &[]), "sbomer.yaml: line 3: `b: c` does not say where the version is"),
        (list(wrong.path(), &["--unknown"]), "--unknown"),
    ] {
        assert!(text(&output.stderr).contains(reason), "{}", text(&output.stderr));
        assert_eq!(output.status.code(), Some(2));
    }
}

#[test]
fn a_reader_that_leaves_early_is_not_an_error() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    let root = example();
    let mut child = command
        .args(["list", "--root"])
        .arg(root.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
}
