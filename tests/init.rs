mod common;

use common::{git, repository, sbomer, text};
use std::path::Path;
use tempfile::TempDir;

fn tracked(files: &[(&str, &str)]) -> TempDir {
    let root = repository(files);
    git(root.path(), &["init", "--quiet"]);
    git(root.path(), &["remote", "add", "origin", "https://git.example/acme/shop.git"]);
    git(root.path(), &["add", "--all"]);
    root
}

const WRAPPER: &str = "distributionUrl=https\\://services.gradle.org/distributions/gradle-7.8.9-bin.zip\n";

const REPOSITORY: [(&str, &str); 7] = [
    ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.0.1\"\n"),
    ("server/pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
    ("server/Dockerfile", "FROM node:1.2.3 AS build\nFROM gcr.example/base/static:nonroot@sha256:ab\n"),
    ("server/.nvmrc", "v1.2.3\n"),
    ("app/codemagic.yaml", "workflows:\n  ios:\n    environment:\n      vars: {A: b}\n      xcode: 4.5.6\n"),
    ("app/android/gradle/wrapper/gradle-wrapper.properties", WRAPPER),
    ("tools/Dockerfile", "FROM rust:1.0.1-slim\nCOPY --from=node:1.2.3-slim / /\n"),
];

/// `REPOSITORY`, with some files changed or added.
fn with(changes: &[(&str, &str)]) -> TempDir {
    tracked(&[&REPOSITORY, changes].concat())
}

/// Runs `init` and gives what it writes, without `components:`.
#[track_caller]
fn proposed(root: &Path) -> String {
    let output = sbomer("init", root, &[]);
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
    let written = std::fs::read_to_string(root.join("sbomer.yaml")).unwrap();
    assert!(text(&output.stdout).contains(&written));
    assert!(text(&output.stdout).contains("- scripts and Makefiles: "));
    written.strip_prefix("components:\n").unwrap().to_owned()
}

#[track_caller]
fn assert_check(root: &Path, expected: &str) {
    let output = sbomer("check", root, &[]);
    assert_eq!((text(&output.stdout), text(&output.stderr)), (expected, ""));
}

#[test]
fn what_it_writes_leaves_nothing_undeclared_nor_broken() {
    let root = with(&[]);
    let expected = r"  shop:
    - rust: rust-toolchain.toml#toolchain.channel
  app:
    - xcode: app/codemagic.yaml#workflows.ios.environment.xcode
  android:
    - gradle: app/android/gradle/wrapper/gradle-wrapper.properties#/gradle-(\S+)-(?:bin|all)\.zip/
  server:
    - node: server/.nvmrc#/^v?(\d\S*)/
    - node: server/Dockerfile#node
    - static: server/Dockerfile#gcr.example/base/static
    - server/pnpm-lock.yaml
  tools:
    - rust: tools/Dockerfile#rust
    - node: tools/Dockerfile#node
";
    assert_eq!(proposed(root.path()), expected);
    assert_check(root.path(), "no problems\n");
    assert_eq!(proposed(with(&[]).path()), expected);
}

#[test]
fn two_node_versions_are_the_only_problem_even_in_one_dockerfile() {
    let other = with(&[("tools/Dockerfile", "FROM node:1.2.4\n")]);
    proposed(other.path());
    assert_check(
        other.path(),
        "different: node: 1.2.3 in server/.nvmrc:1, 1.2.3 in server/Dockerfile:1, 1.2.4 in tools/Dockerfile:1\n",
    );

    let same = with(&[("tools/Dockerfile", "FROM node:1.2.3-slim AS a\nFROM node:1.2.4-slim AS b\n")]);
    assert!(proposed(same.path()).contains(r#"node: 'tools/Dockerfile#/FROM node:([^\s"''-]+)\-slim AS a/'"#));
    assert_check(
        same.path(),
        "different: node: 1.2.3 in server/.nvmrc:1, 1.2.3 in server/Dockerfile:1, 1.2.3 in tools/Dockerfile:1, \
         1.2.4 in tools/Dockerfile:2\n",
    );
}

#[test]
fn it_never_writes_over_a_file() {
    let root = with(&[]);
    let path = root.path().join("sbomer.yaml");
    proposed(root.path());
    std::fs::write(&path, "mine").unwrap();
    let output = sbomer("init", root.path(), &[]);
    assert_eq!((text(&output.stdout), output.status.code()), ("", Some(2)));
    assert!(text(&output.stderr).contains("init never writes over it"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");

    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("nowhere", &path).unwrap();
    assert_eq!(sbomer("init", root.path(), &[]).status.code(), Some(2));
    assert!(!root.path().join("nowhere").exists());
}

#[test]
fn the_versions_of_the_other_files_are_pointed_at_too() {
    let root = tracked(&[
        (".python-version", "# why\n3.2.1\n"),
        (".tool-versions", "nodejs 1.2.3\n# why\ngolang 6.5.4\n"),
        (
            "compose.yaml",
            "services:\n  db:\n    image: \"postgres:9.8.7-alpine\"\n  web: {build: .}\n  other:\n    image: a/node:1.2.3\n",
        ),
        (
            "gradle/libs.versions.toml",
            "[versions]\nkotlin = \"2.3.4\"\nrich = {strictly = \"1.0.0\"}\n[libraries]\na = {module = \"b:c\", version = \"1.0.0\"}\n",
        ),
    ]);
    let expected = r#"  shop:
    - python: .python-version#/(?m)^([^#\s]\S*)/
    - node: '.tool-versions#/(?m)^nodejs[ \t]+(\S+)/'
    - go: '.tool-versions#/(?m)^golang[ \t]+(\S+)/'
    - postgres: 'compose.yaml#/image: "postgres:([^\s"''-]+)/'
    - node: 'compose.yaml#/image: a/node:([^\s"'']+)/'
    - kotlin: gradle/libs.versions.toml#versions.kotlin
"#;
    assert_eq!(proposed(root.path()), expected);
    assert_check(root.path(), "no problems\n");
    std::fs::remove_file(root.path().join("sbomer.yaml")).unwrap();
    let output = sbomer("init", root.path(), &[]);
    let printed = text(&output.stdout);
    assert!(printed.contains("- gradle/libs.versions.toml: no field points at the version of `rich`\n"), "{printed}");
    assert!(printed.contains("- gradle/libs.versions.toml: the versions written outside `[versions]`"), "{printed}");
}

#[test]
fn a_version_catalog_says_that_it_has_versions_out_of_its_table_only_when_it_does() {
    for (library, is_said) in [
        ("\"b:c:1.0.0\"", true),
        ("{module = \"b:c\", version = \"1.0.0\"}", true),
        ("{module = \"b:c\", version.ref = \"kotlin\"}", false),
    ] {
        let catalog = format!("[versions]\nkotlin = \"2.3.4\"\n[libraries]\na = {library}\n");
        let output = sbomer("init", tracked(&[("gradle/libs.versions.toml", &catalog)]).path(), &[]);
        let note = "- gradle/libs.versions.toml: the versions written outside `[versions]` are not declared\n";
        assert_eq!(text(&output.stdout).contains(note), is_said, "{library}");
    }
}

#[test]
fn what_cannot_be_pointed_at_goes_in_whole_and_is_said() {
    let root = tracked(&[("compose.yaml", "services: {web: {build: .}}\n"), ("a b/.nvmrc", "\n")]);
    let output = sbomer("init", root.path(), &[]);
    let printed = text(&output.stdout);
    assert!(printed.contains("  shop:\n    - compose.yaml\n  'a b':\n    - 'a b/.nvmrc'\n"), "{printed}");
    assert!(printed.contains("- compose.yaml: it goes in whole"), "{printed}");
    assert_check(root.path(), "no problems\n");
}

#[test]
fn two_things_do_not_share_a_name() {
    let root = tracked(&[
        ("Cargo.lock", ""),
        ("shop/yarn.lock", ""),
        ("a/web/yarn.lock", ""),
        ("b/web/Dockerfile", "FROM one.example/base:1.0.0\nFROM two.example/base:2.0.0\n"),
    ]);
    let expected = "  shop:
    - Cargo.lock
  a/web:
    - a/web/yarn.lock
  b/web:
    - one.example/base: b/web/Dockerfile#one.example/base
    - two.example/base: b/web/Dockerfile#two.example/base
  ./shop:
    - shop/yarn.lock
";
    assert_eq!(proposed(root.path()), expected);
    assert_check(root.path(), "no problems\n");
}

#[test]
fn a_name_that_is_not_plainly_text_has_quotes() {
    let names = ["1.5", "2024", "2024-01-02", "NO", "on", "true"];
    let files = names.map(|name| format!("{name}/yarn.lock"));
    let root = tracked(&files.each_ref().map(|file| (file.as_str(), "")));
    let written = proposed(root.path());
    for name in names {
        assert!(written.contains(&format!("  '{name}':\n")), "{written}");
    }
    assert_check(root.path(), "no problems\n");
}

#[test]
fn the_name_of_the_repository_is_never_a_secret_of_its_address() {
    for (address, name) in [
        ("https://user:s3cret@h.example/acme/shop.git", "shop"),
        ("git@h.example:acme/shop.git", "shop"),
        ("https://h.example/shop/?token=s3cret", "shop"),
        ("https://s3cret@h.example", "copy"),
        ("https://user:s3/key9@h.example/shop", "copy"),
        ("/home/s3cret", "copy"),
    ] {
        let parent = repository(&[("copy/yarn.lock", "")]);
        let root = parent.path().join("copy");
        git(&root, &["init", "--quiet"]);
        git(&root, &["remote", "add", "origin", address]);
        git(&root, &["add", "--all"]);
        assert_eq!(proposed(&root), format!("  {name}:\n    - yarn.lock\n"), "{address}");
    }
}

#[test]
fn an_image_is_never_named_as_a_type_of_package() {
    let root = tracked(&[
        ("a/Dockerfile", "FROM composer/composer:1.2.3\n"),
        ("b/compose.yaml", "services:\n  a:\n    image: composer/composer:1.2.3\n"),
        ("c/Dockerfile", "FROM example/composer:4.5.6\n"),
    ]);
    let expected = "  a:
    - docker.io/composer/composer: a/Dockerfile#composer/composer
  b:
    - docker.io/composer/composer: 'b/compose.yaml#/image: composer/composer:([^\\s\"'']+)/'
  c:
    - example/composer: c/Dockerfile#example/composer
";
    assert_eq!(proposed(root.path()), expected);
    assert_check(root.path(), "no problems\n");
    for (component, purl) in [("a", "pkg:docker/composer/composer@1.2.3"), ("c", "pkg:docker/example/composer@4.5.6")] {
        let output = sbomer("sbom", root.path(), &[component]);
        assert!(text(&output.stdout).contains(&format!("\"purl\": \"{purl}\"")), "{}", text(&output.stdout));
    }
}

const ACTION: &str = "runs:
  using: composite
  steps:
    - uses: actions/cache@0123456789abcdef0123456789abcdef01234567 # v1.2.3
    - uses: acme/tools/lint@89abcdef0123456789abcdef0123456789abcdef
    - uses: ./own
    - uses: docker://a.example/tool:4.5.6-slim
";

#[test]
fn what_a_published_action_uses_is_declared_and_checked() {
    let expected = r#"  shop:
    - github/actions/cache: 'action.yml#/uses: actions/cache@([^\s"'']+)/'
    - github/acme/tools: 'action.yml#/uses: acme/tools/lint@([^\s"'']+)/'
    - tool: 'action.yml#/\- uses: docker://a\.example/tool:([^\s"''-]+)/'
"#;
    let root =
        tracked(&[("action.yml", ACTION), (".github/actions/a/action.yml", "runs: {steps: [{uses: a/b@v1}]}\n")]);
    assert_eq!(proposed(root.path()), expected);
    assert_check(root.path(), "no problems\n");
    let output = sbomer("sbom", root.path(), &["shop"]);
    for purl in [
        "pkg:github/actions/cache@0123456789abcdef0123456789abcdef01234567",
        "pkg:github/acme/tools@89abcdef0123456789abcdef0123456789abcdef",
        "pkg:docker/tool@4.5.6-slim?repository_url=a.example",
    ] {
        assert!(text(&output.stdout).contains(&format!("\"purl\": \"{purl}\"")), "{}", text(&output.stdout));
    }

    std::fs::write(root.path().join("action.yml"), format!("{ACTION}    - uses: acme/other@1.2.3\n")).unwrap();
    assert_check(root.path(), "undeclared: github/acme/other: no component names this use of action.yml\n");
    let moving = ACTION.replace("0123456789abcdef0123456789abcdef01234567", "v4");
    std::fs::write(root.path().join("action.yml"), moving).unwrap();
    assert_check(root.path(), "unpinned: github/actions/cache: v4 in action.yml:4\n");

    std::fs::remove_file(root.path().join("sbomer.yaml")).unwrap();
    let output = sbomer("init", root.path(), &[]);
    let note = "- action.yml: a version in an input's default or in a script is declared by hand\n";
    assert!(text(&output.stdout).contains(note));
}

#[test]
fn an_action_used_at_two_versions_has_an_expression_for_each() {
    let uses = |versions: &[&str]| {
        let steps = versions.iter().map(|version| format!("    - uses: actions/cache@{version}\n"));
        format!("runs:\n  steps:\n{}", steps.collect::<String>())
    };
    let root = tracked(&[("action.yml", &uses(&["1.2.3", "1.2.4", "1.2.3"]))]);
    let expected = r#"  shop:
    - github/actions/cache: 'action.yml#/(?s)^(?:.*?uses: actions/cache@){1}([^\s"'']+)/'
    - github/actions/cache: 'action.yml#/(?s)^(?:.*?uses: actions/cache@){2}([^\s"'']+)/'
    - github/actions/cache: 'action.yml#/(?s)^(?:.*?uses: actions/cache@){3}([^\s"'']+)/'
"#;
    assert_eq!(proposed(root.path()).replace(r"\- uses", "uses"), expected);
    assert_check(
        root.path(),
        "different: github/actions/cache: 1.2.3 in action.yml:3, 1.2.4 in action.yml:4, 1.2.3 in action.yml:5\n",
    );
}

#[test]
fn an_action_can_be_used_in_flow_style_and_with_capitals() {
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let action = format!(
        "runs:\n  steps:\n    - {{uses: acme/y@{commit}, with: {{}}}}\n    - {{uses: Acme/X@{commit}}}\n    \
         - {{uses: 'docker://a:1.2.3'}}\n"
    );
    let root = tracked(&[("action.yml", &action)]);
    let written = proposed(root.path());
    assert!(written.contains("github/acme/y: ") && written.contains("github/acme/x: "), "{written}");
    assert_check(root.path(), "no problems\n");
    let listed = sbomer("list", root.path(), &[]);
    assert_eq!(text(&listed.stdout).matches(&format!("{commit}  action.yml")).count(), 2, "{}", text(&listed.stdout));
}

#[test]
fn a_repository_does_not_declare_another_one_whose_name_ends_the_same() {
    let action = "runs:\n  steps:\n    - uses: actions/cache@1.2.3\n    - uses: my-actions/cache@1.2.3\n";
    let config = |name: &str| format!("components:\n  a:\n    - {name}: action.yml#/actions\\/cache@(\\S+)/\n");
    let with = |name: &str| tracked(&[("action.yml", action), ("sbomer.yaml", &config(name))]);
    let undeclared = "undeclared: github/my-actions/cache: no component names this use of action.yml\n";
    assert_check(with("github/actions/cache").path(), undeclared);
    assert_check(with("github/Actions/Cache").path(), undeclared);
    assert_check(with("cache").path(), "no problems\n");

    let root = tracked(&[("action.yml", action)]);
    proposed(root.path());
    assert_check(root.path(), "no problems\n");
}

#[test]
fn a_branch_or_a_short_commit_of_an_action_moves() {
    for version in ["release-2", "0123abc"] {
        let root = tracked(&[("action.yml", &format!("runs:\n  steps:\n    - uses: a/b@{version}\n"))]);
        proposed(root.path());
        assert_check(root.path(), &format!("unpinned: github/a/b: {version} in action.yml:3\n"));
    }
}

#[test]
fn an_action_that_nobody_declares_is_one_problem_and_one_that_uses_nothing_is_none() {
    let files = [("yarn.lock", ""), ("sbomer.yaml", "components:\n  a:\n    - yarn.lock\n")];
    let with = |action: &str| tracked(&[&files[..], &[("a/action.yaml", action)]].concat());
    let message = "undeclared: a/action.yaml: no component names it, and it takes github/actions/cache, \
                   github/acme/tools, a.example/tool\n";
    assert_check(with(ACTION).path(), message);
    assert_check(with("runs: {using: node24, main: a.js}\n").path(), "no problems\n");
    assert_check(tracked(&[&files[..], &[(".github/a/action.yml", ACTION)]].concat()).path(), "no problems\n");
}

#[test]
fn with_nothing_to_declare_it_writes_nothing() {
    let root = tracked(&[("README.md", "")]);
    let output = sbomer("init", root.path(), &[]);
    assert!(text(&output.stderr).contains("git tracks nothing to declare"));
    assert_eq!(output.status.code(), Some(2));
    assert!(!root.path().join("sbomer.yaml").exists());
}
