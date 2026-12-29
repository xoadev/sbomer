mod common;

use common::{git, repository, sbomer, text};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const CONFIG: &str = r"components:
  server:
    - server/pnpm-lock.yaml
    - node: server/Dockerfile#node
  app:
    - xcode: app/codemagic.yaml#workflows.ios.environment.xcode
  dev:
    - node: tools/Dockerfile#node
";

const CODEMAGIC: &str = "app/codemagic.yaml";

/// Every version agrees and is pinned.
const SOUND: [(&str, &str); 5] = [
    ("sbomer.yaml", CONFIG),
    ("server/pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
    ("server/Dockerfile", "FROM node:1.2.3 AS build\nFROM node:1.2.3-slim\n"),
    (CODEMAGIC, "workflows:\n  ios:\n    environment:\n      xcode: 4.5.6\n"),
    ("tools/Dockerfile", "FROM node:1.2.3\n"),
];

/// `SOUND`, with some files changed or added, all of them tracked.
fn with(changes: &[(&str, &str)]) -> TempDir {
    let root = repository(&[&SOUND, changes].concat());
    git(root.path(), &["init", "--quiet"]);
    git(root.path(), &["add", "--all"]);
    root
}

/// The kind, the name, the files and the versions of each problem.
#[track_caller]
fn assert_problems(root: &Path, expected: &[Value]) {
    let output = sbomer("check", root, &["--json"]);
    let found: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(found["format"], 1);
    let problems = found["problems"].as_array().unwrap();
    let summary: Vec<_> = problems
        .iter()
        .map(|problem| json!([problem["kind"], problem["name"], problem["files"], problem["versions"]]))
        .collect();
    assert_eq!(summary, expected);
    assert_eq!(output.status.code(), Some(i32::from(!expected.is_empty())));

    let printed = sbomer("check", root, &[]);
    assert_eq!(printed.status.code(), output.status.code());
    let lines: Vec<_> = text(&printed.stdout).lines().collect();
    assert_eq!(lines.len(), expected.len().max(1), "{lines:?}");
    for (line, problem) in lines.iter().zip(problems) {
        assert!(line.contains(problem["files"][0].as_str().unwrap()), "{line}");
    }
}

#[test]
fn a_sound_repository_has_no_problems() {
    assert_problems(with(&[]).path(), &[]);
}

#[test]
fn two_node_versions_and_a_latest_are_two_problems() {
    let root = with(&[
        ("tools/Dockerfile", "FROM node:1.2.4\n"),
        (CODEMAGIC, "workflows:\n  ios:\n    environment:\n      xcode: latest\n"),
    ]);
    assert_problems(
        root.path(),
        &[
            json!(["different", "node", ["server/Dockerfile", "tools/Dockerfile"], ["1.2.3", "1.2.3-slim", "1.2.4"]]),
            json!(["unpinned", "xcode", [CODEMAGIC], ["latest"]]),
        ],
    );
    let output = sbomer("check", root.path(), &[]);
    assert_eq!(
        text(&output.stdout),
        "different: node: 1.2.3 in server/Dockerfile:1, 1.2.3-slim in server/Dockerfile:2, 1.2.4 in tools/Dockerfile:1\n\
         unpinned: xcode: latest in app/codemagic.yaml:4\n"
    );
}

#[test]
fn a_pre_release_is_a_different_version() {
    let root = with(&[("tools/Dockerfile", "FROM node:1.2.3-rc.1-slim\n")]);
    let versions = json!(["1.2.3", "1.2.3-slim", "1.2.3-rc.1-slim"]);
    assert_problems(root.path(), &[json!(["different", "node", ["server/Dockerfile", "tools/Dockerfile"], versions])]);
}

#[test]
fn a_name_with_a_type_and_one_without_it_are_two() {
    let config = format!("{CONFIG}    - leaflet: a.sh#A\n    - npm/leaflet: a.sh#B\n");
    let root = with(&[("sbomer.yaml", &config), ("a.sh", "A=1.2.3\nB=1.2.4\n")]);
    assert_problems(root.path(), &[]);
}

#[test]
fn only_the_major_and_a_range_are_unpinned() {
    for version in ["4", "^4.5.6"] {
        let root = with(&[(CODEMAGIC, &format!("workflows: {{ios: {{environment: {{xcode: {version}}}}}}}\n"))]);
        assert_problems(root.path(), &[json!(["unpinned", "xcode", [CODEMAGIC], [version]])]);
    }
}

#[test]
fn an_image_with_a_digest_is_pinned_and_one_without_a_tag_is_not() {
    let config = "components:\n  server:\n    - server/pnpm-lock.yaml\n    - base: server/Dockerfile#base\n  app:\n    \
                  - xcode: app/codemagic.yaml#workflows.ios.environment.xcode\n  dev:\n    - node: tools/Dockerfile#node\n";
    for version in [":nonroot@sha256:ab", ":4@sha256:ab", "@sha256:ab"] {
        let pinned = with(&[("sbomer.yaml", config), ("server/Dockerfile", &format!("FROM a.b/base{version}\n"))]);
        assert_problems(pinned.path(), &[]);
    }
    let untagged = with(&[("sbomer.yaml", config), ("server/Dockerfile", "FROM a.b/base\n")]);
    assert_problems(untagged.path(), &[json!(["unpinned", "base", ["server/Dockerfile"], [""]])]);
}

#[test]
fn a_broken_reference_is_the_only_problem_of_its_file() {
    let root = with(&[("tools/Dockerfile", "FROM deno:1.2.3\n")]);
    assert_problems(root.path(), &[json!(["broken-reference", "node", ["tools/Dockerfile"], []])]);
}

#[test]
fn a_file_that_nobody_declares_is_one_problem() {
    for (file, contents) in [
        ("site/deno.lock", "{}"),
        ("site/Dockerfile", "FROM node:7.8.9\nFROM deno:7.8.9\n"),
        ("site/.nvmrc", "1.2.3\n"),
        ("site/compose.yaml", "services: {}\n"),
    ] {
        let root = with(&[(file, contents)]);
        assert_problems(root.path(), &[json!(["undeclared", file, [file], []])]);
    }
}

#[test]
fn an_image_that_nobody_declares_in_a_declared_dockerfile() {
    let dockerfile = ("tools/Dockerfile", "FROM node:1.2.3\nCOPY --from=ghcr.io/a/tool:7.8.9 /tool /tool\n");
    let undeclared = json!(["undeclared", "ghcr.io/a/tool", ["tools/Dockerfile"], ["7.8.9"]]);
    assert_problems(with(&[dockerfile]).path(), &[undeclared]);
    let declared = format!("{CONFIG}    - tool: tools/Dockerfile#/tool:(\\S+)/\n");
    let declared = ("sbomer.yaml", declared.as_str());
    assert_problems(with(&[dockerfile, declared]).path(), &[]);

    let around = "FROM alpine:7.8.8\nFROM a/tool:7.8.9\nFROM node:1.2.3\nFROM deno:7.8.7\n";
    let undeclared = [("alpine", "7.8.8"), ("deno", "7.8.7")]
        .map(|(name, version)| json!(["undeclared", name, ["tools/Dockerfile"], [version]]));
    assert_problems(with(&[("tools/Dockerfile", around), declared]).path(), &undeclared);
}

#[test]
fn what_carries_no_versions_or_git_does_not_track_is_not_a_problem() {
    let root = with(&[("site/Dockerfile", "FROM scratch\n"), (".github/workflows/a.yml", "on: push\n")]);
    std::fs::write(root.path().join("site/yarn.lock"), "").unwrap();
    assert_problems(root.path(), &[]);
}

#[test]
fn an_exception_hides_a_difference_until_it_expires_or_is_not_needed() {
    let config = |until: &str| format!("{CONFIG}exceptions:\n  - {{name: node, until: {until}, reason: why}}\n");
    let differs = ("tools/Dockerfile", "FROM node:1.2.4\n");
    let hidden = with(&[("sbomer.yaml", &config("9999-12-31")), differs]);
    assert_problems(hidden.path(), &[]);

    let expired = with(&[("sbomer.yaml", &config("2000-01-01")), differs]);
    let difference =
        json!(["different", "node", ["server/Dockerfile", "tools/Dockerfile"], ["1.2.3", "1.2.3-slim", "1.2.4"]]);
    assert_problems(expired.path(), &[json!(["expired-exception", "node", ["sbomer.yaml"], []]), difference]);

    let unused = with(&[("sbomer.yaml", &config("9999-12-31"))]);
    assert_problems(unused.path(), &[json!(["unused-exception", "node", ["sbomer.yaml"], []])]);

    let broken = with(&[("sbomer.yaml", &config("9999-12-31")), ("tools/Dockerfile", "FROM deno:1.2.3\n")]);
    assert_problems(broken.path(), &[json!(["broken-reference", "node", ["tools/Dockerfile"], []])]);
}

#[test]
fn two_digests_of_the_same_tag_are_different() {
    let root = with(&[
        ("server/Dockerfile", "FROM node:1.2.3@sha256:aa\n"),
        ("tools/Dockerfile", "FROM node:1.2.3@sha256:bb\n"),
    ]);
    let versions = json!(["1.2.3@sha256:aa", "1.2.3@sha256:bb"]);
    assert_problems(root.path(), &[json!(["different", "node", ["server/Dockerfile", "tools/Dockerfile"], versions])]);
}

#[test]
fn a_dockerfile_that_cannot_be_read_is_a_problem_and_the_rest_is_still_checked() {
    let root = with(&[("site/yarn.lock", ""), ("deleted/Dockerfile", "FROM node:1.2.3\n")]);
    std::fs::create_dir(root.path().join("a")).unwrap();
    std::fs::write(root.path().join("a/Dockerfile"), b"FROM node:1.2.3 # \xff\n").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", root.path().join("a/out.Dockerfile")).unwrap();
    git(root.path(), &["add", "--all"]);
    std::fs::remove_file(root.path().join("deleted/Dockerfile")).unwrap();
    let undeclared =
        ["a/Dockerfile", "a/out.Dockerfile", "site/yarn.lock"].map(|file| json!(["undeclared", file, [file], []]));
    assert_problems(root.path(), &undeclared);
}

#[test]
fn the_repository_of_a_git_hook_is_not_the_one_it_reads() {
    let (hook, root) = (with(&[]), with(&[("site/yarn.lock", "")]));
    let output = Command::new(env!("CARGO_BIN_EXE_sbomer"))
        .args(["check", "--root"])
        .arg(root.path())
        .env("GIT_DIR", hook.path().join(".git"))
        .env("GIT_WORK_TREE", hook.path())
        .env("GIT_INDEX_FILE", hook.path().join(".git/index"))
        .output()
        .unwrap();
    assert!(text(&output.stdout).starts_with("undeclared: site/yarn.lock"), "{}", text(&output.stdout));
}

#[test]
fn a_directory_with_nothing_tracked_exits_with_2() {
    let root = repository(&SOUND);
    git(root.path(), &["init", "--quiet"]);
    let output = sbomer("check", root.path(), &[]);
    assert!(text(&output.stderr).contains("git tracks no file in"), "{}", text(&output.stderr));
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_directory_that_is_not_a_git_repository_exits_with_2() {
    let output = sbomer("check", repository(&SOUND).path(), &[]);
    assert!(text(&output.stderr).contains("not a git repository"), "{}", text(&output.stderr));
    assert_eq!(output.status.code(), Some(2));
}
