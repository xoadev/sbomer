mod common;

use common::{repository, sbomer, text};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};

const PNPM_LOCK: &str = "lockfileVersion: '9.0'
importers:
  .:
    dependencies: {ships: {specifier: 1.0.0, version: 1.0.0}}
    devDependencies: {only-dev: {specifier: 2.0.0, version: 2.0.0}}
packages:
  ships@1.0.0: {resolution: {integrity: sha256-ERERERERERERERERERERERERERERERERERERERERERE=}}
  only-dev@2.0.0: {resolution: {integrity: sha256-ERERERERERERERERERERERERERERERERERERERERERE=}}
snapshots:
  ships@1.0.0: {}
  only-dev@2.0.0: {dependencies: {ships: 1.0.0}}
";

const ONES: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn sbom(root: &Path, component: &str) -> Output {
    sbomer("sbom", root, &[component])
}

#[track_caller]
fn assert_fails(output: &Output, code: i32, reason: &str) {
    assert!(text(&output.stderr).contains(reason), "{}", text(&output.stderr));
    assert_eq!((text(&output.stdout), output.status.code()), ("", Some(code)));
}

#[test]
fn a_component_has_its_packages_its_named_versions_and_its_images() {
    let dockerfile = format!(
        "FROM rust:1.2.3 AS build\nRUN npm i -g pnpm@4.5.6 flutter@7.8.9\nFROM a.example/b/base:1.0.0@sha256:{ONES}\n\
         COPY --from=c/tool:2.0.0 / /\n"
    );
    let root = repository(&[
        (
            "sbomer.yaml",
            "components:\n  server:\n    - pnpm-lock.yaml\n    - base: Dockerfile#base\n    - pnpm: \
             Dockerfile#/pnpm@(\\S+)/\n    - flutter: Dockerfile#/flutter@(\\S+)/\n    - tool: Dockerfile#/tool:(\\S+)/\n",
        ),
        ("pnpm-lock.yaml", PNPM_LOCK),
        ("Dockerfile", &dockerfile),
    ]);
    let output = sbom(root.path(), "server");
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!((&document["bomFormat"], &document["specVersion"]), (&json!("CycloneDX"), &json!("1.6")));

    let base = format!("pkg:oci/base@sha256:{ONES}?repository_url=a.example%2Fb%2Fbase&tag=1.0.0");
    let components: Vec<_> = document["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|component| {
            json!([component["type"], component["purl"], component["scope"], component["hashes"][0]["content"]])
        })
        .collect();
    assert_eq!(
        components,
        [
            json!(["container", "pkg:docker/c/tool@2.0.0", "required", null]),
            json!(["container", "pkg:docker/rust@1.2.3", "excluded", null]),
            json!(["application", "pkg:generic/flutter@7.8.9", "required", null]),
            json!(["application", "pkg:generic/pnpm@4.5.6", "excluded", null]),
            json!(["library", "pkg:npm/only-dev@2.0.0", "excluded", ONES]),
            json!(["library", "pkg:npm/ships@1.0.0", "required", ONES]),
            json!(["container", base, "required", ONES]),
        ]
    );
    let with_relations = [
        json!({"ref": "pkg:npm/only-dev@2.0.0", "dependsOn": ["pkg:npm/ships@1.0.0"]}),
        json!({"ref": "pkg:npm/ships@1.0.0", "dependsOn": []}),
    ];
    assert_eq!(document["dependencies"][0]["ref"], "server");
    assert_eq!(document["dependencies"][0]["dependsOn"].as_array().unwrap().len(), 7);
    assert_eq!(document["dependencies"].as_array().unwrap()[1..], with_relations);
    let unknown: Vec<_> =
        components.iter().filter(|component| component[0] != "library").map(|component| &component[1]).collect();
    assert_eq!(document["compositions"], json!([{"aggregate": "incomplete", "dependencies": unknown}]));
}

#[test]
fn an_image_or_a_version_that_a_variable_leaves_unknown_fails() {
    let config = "components:\n  server:\n    - tool: Dockerfile#/tool@(\\S+)/\n";
    for (dockerfile, variable) in [
        (
            "ARG UNSET\nFROM b:$UNSET\nRUN tool@1.2.3\n",
            "Dockerfile: which image `b:$UNSET` is cannot be known: `$UNSET`",
        ),
        ("FROM b:1.2.3\nCOPY --from=${IMAGE} / /\nRUN tool@1.2.3\n", "Dockerfile: which image `${IMAGE}` is"),
        (
            "ARG V=1.2.3\nFROM b:$V\nCOPY --from=tool:$V / /\nRUN tool@1.2.3\n",
            "`$V` is in a `from`, where Docker replaces no variable",
        ),
        ("FROM b:1.2.3\nRUN tool@$TOOL\n", "Dockerfile: `tool` is `$TOOL`, a variable"),
    ] {
        let root = repository(&[("sbomer.yaml", config), ("Dockerfile", dockerfile)]);
        assert_fails(&sbom(root.path(), "server"), 1, variable);
    }
}

#[test]
fn a_patched_package_is_not_the_published_one() {
    let lockfile = PNPM_LOCK
        .replace("version: 1.0.0}", "version: 1.0.0(patch_hash=ab)}")
        .replace("  ships@1.0.0: {}", "  ships@1.0.0(patch_hash=ab): {}")
        .replace("{ships: 1.0.0}", "{ships: 1.0.0(patch_hash=ab)}");
    let root =
        repository(&[("sbomer.yaml", "components:\n  a:\n    - pnpm-lock.yaml\n"), ("pnpm-lock.yaml", &lockfile)]);
    let output = sbom(root.path(), "a");
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let ships = &document["components"][1];
    assert_eq!((&ships["purl"], &ships["hashes"]), (&json!("pkg:npm/ships@1.0.0"), &Value::Null));
    let published = json!({
        "type": "library", "name": "ships", "version": "1.0.0", "purl": "pkg:npm/ships@1.0.0",
        "hashes": [{"alg": "SHA-256", "content": ONES}],
    });
    assert_eq!(
        ships["pedigree"],
        json!({
            "ancestors": [published],
            "patches": [{"type": "unofficial"}],
            "notes": "Patched by pnpm, with the patch of hash ab",
        })
    );
    assert_eq!(document["components"][0]["pedigree"], Value::Null);
}

#[test]
fn the_sbom_says_the_version_of_the_component_and_when_it_was_made() {
    let root =
        repository(&[("sbomer.yaml", "components:\n  a:\n    - pnpm-lock.yaml\n"), ("pnpm-lock.yaml", PNPM_LOCK)]);
    let run = |epoch: Option<&str>, arguments: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sbomer"));
        command.args(["sbom", "a", "--root"]).arg(root.path()).args(arguments).env_remove("SOURCE_DATE_EPOCH");
        command.envs(epoch.map(|epoch| ("SOURCE_DATE_EPOCH", epoch))).output().unwrap()
    };
    let metadata = |output: Output| serde_json::from_slice::<Value>(&output.stdout).unwrap()["metadata"].clone();

    let fixed = metadata(run(Some("86400"), &["--component-version", "1.2.3"]));
    assert_eq!(
        (&fixed["timestamp"], &fixed["component"]["version"]),
        (&json!("1970-01-02T00:00:00Z"), &json!("1.2.3"))
    );
    let now = metadata(run(None, &[]));
    assert!(now["timestamp"].as_str().unwrap() > "2026", "{now}");
    assert_eq!(now["component"]["version"], Value::Null);
    assert_fails(&run(Some("today"), &[]), 2, "SOURCE_DATE_EPOCH is `today`");
    assert_fails(&run(None, &["--component-version", ""]), 2, "--component-version");
}

#[test]
fn a_lockfile_with_no_reader_fails_and_is_named() {
    let config = "components:\n  site:\n    - pnpm-lock.yaml\n    - site/yarn.lock\n";
    let root = repository(&[("sbomer.yaml", config), ("pnpm-lock.yaml", PNPM_LOCK), ("site/yarn.lock", "{}")]);
    assert_fails(&sbom(root.path(), "site"), 1, "site/yarn.lock: sbomer cannot read this lockfile yet");
}

#[test]
fn a_component_can_have_every_lockfile_and_gradle_s_is_a_warning() {
    let deno = format!(
        r#"{{"version": "5", "specifiers": {{"jsr:@a/b@1": "1.0.0"}}, "jsr": {{"@a/b@1.0.0": {{"integrity": "{ONES}"}}}}}}"#
    );
    let root = repository(&[
        (
            "sbomer.yaml",
            "components:\n  app:\n    - deno.lock\n    - pubspec.lock\n    - .terraform.lock.hcl\n    - \
             verification-metadata.xml\n    - flutter: pubspec.yaml#environment.flutter\n",
        ),
        ("deno.lock", &deno),
        (
            "pubspec.lock",
            "packages:\n  flutter: {dependency: direct main, description: flutter, source: sdk, version: 0.0.0}\nsdks: {}\n",
        ),
        ("pubspec.yaml", "environment:\n  flutter: 7.8.9\n"),
        (".terraform.lock.hcl", "provider \"r.example/a/cloud\" {\n  version = \"1.2.3\"\n}\n"),
        ("verification-metadata.xml", "<verification-metadata/>\n"),
    ]);
    let output = sbom(root.path(), "app");
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(text(&output.stderr).starts_with("sbomer: warning: verification-metadata.xml: it lists what the build"));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let components = document["components"].as_array().unwrap();
    let purls: Vec<_> = components.iter().map(|component| component["purl"].as_str().unwrap()).collect();
    assert_eq!(
        purls,
        [
            "pkg:generic/%40a/b@1.0.0?repository_url=https:%2F%2Fjsr.io",
            "pkg:generic/a/cloud@1.2.3?repository_url=r.example",
            "pkg:generic/flutter@7.8.9",
            "pkg:pub/flutter@7.8.9",
        ]
    );
    let incomplete = &document["compositions"][0];
    assert_eq!((&incomplete["aggregate"], &incomplete["dependencies"][0]), (&json!("incomplete"), &json!("app")));
}

#[test]
fn an_sbom_that_breaks_the_schema_is_not_written() {
    let config = "components:\n  server:\n    - node: Dockerfile#node\n";
    let root = repository(&[("sbomer.yaml", config), ("Dockerfile", "FROM node:1.2.3@sha256:short\n")]);
    assert_fails(&sbom(root.path(), "server"), 1, "not valid CycloneDX, so it is not written:\n/components/0/hashes/0");
}

#[test]
fn a_broken_reference_exits_with_1_and_an_unknown_component_with_2() {
    let config = "components:\n  server:\n    - Cargo.lock\n  app:\n    - pnpm-lock.yaml\n";
    let root = repository(&[("sbomer.yaml", config)]);
    assert_fails(&sbom(root.path(), "server"), 1, "broken reference: Cargo.lock");
    assert_fails(&sbom(root.path(), "web"), 2, "sbomer.yaml has no component `web`, only server, app");
}
