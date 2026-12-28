mod common;

use common::{repository, sbomer, text};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Output;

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
fn a_lockfile_with_no_reader_fails_and_is_named() {
    let config = "components:\n  site:\n    - pnpm-lock.yaml\n    - site/deno.lock\n";
    let root = repository(&[("sbomer.yaml", config), ("pnpm-lock.yaml", PNPM_LOCK), ("site/deno.lock", "{}")]);
    assert_fails(&sbom(root.path(), "site"), 1, "site/deno.lock: sbomer cannot read this lockfile yet");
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
