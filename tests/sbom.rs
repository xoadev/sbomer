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
    assert_eq!(
        text(&output.stderr),
        "sbomer: warning: app: the native libraries of Android are not in the SBOM, which says that it is incomplete: \
         add the sdkDependencies.txt of its build with --add\n"
    );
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

/// Checks that a component of one lockfile gives an SBOM, and that the secret of its addresses is nowhere. The same
/// with an error that names one of them.
#[track_caller]
fn assert_keeps_the_secret(file: &str, lockfile: &str, shown: &[&str], (from, to): (&str, &str)) {
    let config = format!("components:\n  a:\n    - {file}\n");
    let output = sbom(repository(&[("sbomer.yaml", &config), (file, lockfile)]).path(), "a");
    let (stdout, stderr) = (text(&output.stdout), text(&output.stderr));
    assert_eq!((stderr, output.status.code()), ("", Some(0)));
    assert!(!stdout.contains("s3cret"), "{stdout}");
    for address in shown {
        assert!(stdout.contains(address), "{address} in {stdout}");
    }

    let broken = lockfile.replace(from, to);
    assert_ne!(broken, lockfile);
    let output = sbom(repository(&[("sbomer.yaml", &config), (file, &broken)]).path(), "a");
    let stderr = text(&output.stderr);
    assert_eq!((text(&output.stdout), output.status.code()), ("", Some(1)));
    assert!(stderr.starts_with(&format!("sbomer: {file}: ")) && !stderr.contains("s3cret"), "{stderr}");
}

#[test]
fn the_secrets_of_a_pnpm_lockfile_are_not_written() {
    let lockfile = "lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      ball: {specifier: x, version: 'https://user:s3cret@h.example/ball.tgz?token=s3cret'}
      git: {specifier: x, version: 'git+https://s3cret@h.example/git.git#0123abc'}
      local: {specifier: x, version: 'file:/home/s3cret/local'}
packages:
  ball@https://user:s3cret@h.example/ball.tgz?token=s3cret:
    resolution: {tarball: 'https://user:s3cret@h.example/ball.tgz?token=s3cret'}
    version: 1.0.0
  git@git+https://s3cret@h.example/git.git#0123abc:
    resolution: {commit: 0123abc, repo: 'https://s3cret@h.example/git.git', type: git}
  local@file:/home/s3cret/local:
    resolution: {directory: /home/s3cret/local, type: directory}
snapshots:
  ball@https://user:s3cret@h.example/ball.tgz?token=s3cret: {}
  git@git+https://s3cret@h.example/git.git#0123abc: {}
  local@file:/home/s3cret/local: {}
";
    assert_keeps_the_secret(
        "pnpm-lock.yaml",
        lockfile,
        &[
            "pkg:npm/ball@1.0.0?download_url=https:%2F%2Fh.example%2Fball.tgz\"",
            "pkg:npm/git@0123abc?vcs_url=git%2Bhttps:%2F%2Fh.example%2Fgit.git%400123abc\"",
            "pkg:npm/local?download_url=file:%2F%2F.\"",
        ],
        ("  ball@https://user:s3cret@h.example/ball.tgz?token=s3cret: {}\n", ""),
    );
}

#[test]
fn the_secrets_of_a_cargo_lockfile_are_not_written() {
    let lockfile = format!(
        "version = 4\n\n[[package]]\nname = \"forked\"\nversion = \"1.0.0\"\n\
         source = \"git+https://user:s3cret@h.example/forked?branch=s3cret#0123abc\"\n\n\
         [[package]]\nname = \"private\"\nversion = \"2.0.0\"\n\
         source = \"registry+https://user:s3cret@h.example/index?token=s3cret\"\nchecksum = \"{ONES}\"\n"
    );
    assert_keeps_the_secret(
        "Cargo.lock",
        &lockfile,
        &[
            "pkg:cargo/forked@1.0.0?vcs_url=git%2Bhttps:%2F%2Fh.example%2Fforked%400123abc\"",
            &format!("pkg:cargo/private@2.0.0?checksum=sha256:{ONES}&repository_url=https:%2F%2Fh.example%2Findex\""),
        ],
        ("registry+https", "floppy+https"),
    );
}

#[test]
fn the_secrets_of_a_deno_lockfile_are_not_written() {
    let lockfile = format!(
        r#"{{"version": "5", "npm": {{"ball@1.0.0": {{"tarball": "https://user:s3cret@h.example/ball.tgz"}}}}, "remote": {{
  "https://user:s3cret@h.example/std@1.0.0/a.ts?token=s3cret": "{ONES}",
  "https://s3cret@h.example/loose.ts?token=s3cret#s3cret": "{ONES}"
}}}}"#
    );
    let loose = format!(
        "pkg:generic/h.example/loose.ts?checksum=sha256:{ONES}&download_url=https:%2F%2Fh.example%2Floose.ts\""
    );
    assert_keeps_the_secret(
        "deno.lock",
        &lockfile,
        &[
            "pkg:npm/ball@1.0.0?download_url=https:%2F%2Fh.example%2Fball.tgz\"",
            "pkg:generic/h.example/std@1.0.0?download_url=https:%2F%2Fh.example%2Fstd%401.0.0\"",
            &loose,
        ],
        ("{\"tarball\": \"https", "{\"integrity\": \"https"),
    );
}

#[test]
fn the_secrets_of_a_uv_lockfile_are_not_written() {
    let source = |name: &str, source: &str| {
        format!("[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\nsource = {{ {source} }}\n")
    };
    let lockfile = [
        "version = 1\n".to_owned(),
        source("private", "registry = \"https://user:s3cret@h.example/simple?token=s3cret\""),
        source("forked", "git = \"https://s3cret@h.example/forked?rev=s3cret#0123abc\""),
        source("ball", "url = \"https://h.example/ball.whl?token=s3cret\""),
        source("local", "path = \"/home/s3cret/local.whl\""),
    ];
    assert_keeps_the_secret(
        "uv.lock",
        &lockfile.concat(),
        &[
            "pkg:pypi/private@1.0.0?repository_url=https:%2F%2Fh.example%2Fsimple\"",
            "pkg:pypi/forked@1.0.0?vcs_url=git%2Bhttps:%2F%2Fh.example%2Fforked%400123abc\"",
            "pkg:pypi/ball@1.0.0?download_url=https:%2F%2Fh.example%2Fball.whl\"",
            "pkg:pypi/local@1.0.0?download_url=file:%2F%2F.\"",
        ],
        ("https://user:s3cret@h.example", "https://user:s3/cret@h.example"),
    );
}

#[test]
fn the_secrets_of_a_dart_lockfile_are_not_written() {
    let lockfile = format!(
        "packages:
  forked:
    dependency: transitive
    description: {{path: '.', resolved-ref: 0123abc, url: 'https://user:s3cret@h.example/forked.git'}}
    source: git
    version: 1.0.0
  local:
    dependency: transitive
    description: {{path: /home/s3cret/local, relative: false}}
    source: path
    version: 2.0.0
  private:
    dependency: transitive
    description: {{name: private, sha256: '{ONES}', url: 'https://h.example/pub?token=s3cret'}}
    source: hosted
    version: 3.0.0
"
    );
    assert_keeps_the_secret(
        "pubspec.lock",
        &lockfile,
        &[
            "pkg:pub/forked@1.0.0?vcs_url=git%2Bhttps:%2F%2Fh.example%2Fforked.git%400123abc\"",
            "pkg:pub/local@2.0.0?download_url=file:%2F%2F.\"",
            &format!("pkg:pub/private@3.0.0?checksum=sha256:{ONES}&repository_url=https:%2F%2Fh.example%2Fpub\""),
        ],
        ("source: hosted", "source: 'https://user:s3cret@h.example'"),
    );
}

#[test]
fn an_address_of_an_unknown_form_is_not_written() {
    let config = "components:\n  a:\n    - deno.lock\n";
    for url in ["https://user:s3/key9@h.example/m.ts", "user:key9@h.example/m.ts", "https:/user:key9@h.example/m.ts"] {
        let lockfile = format!(r#"{{"version": "5", "remote": {{"{url}": "{ONES}"}}}}"#);
        let output = sbom(repository(&[("sbomer.yaml", config), ("deno.lock", &lockfile)]).path(), "a");
        assert_fails(&output, 1, "deno.lock: the address number 1 of `remote`: it has an address of a form");
        assert!(!text(&output.stderr).contains("key9"));
    }
}

#[test]
fn a_named_version_that_is_an_address_has_no_secret_in_any_command() {
    let config = "components:\n  a:\n    - tool: package.json#x\n    - tool: package.json#y\n";
    let manifest = r#"{"x": "git+https://user:s3cret@h.example/r.git", "y": "https://h.example/t.tgz?token=s3cret"}"#;
    let root = repository(&[("sbomer.yaml", config), ("package.json", manifest)]);
    common::git(root.path(), &["init", "--quiet"]);
    common::git(root.path(), &["add", "--all"]);
    for (command, arguments) in
        [("list", vec![]), ("list", vec!["--json"]), ("check", vec![]), ("check", vec!["--json"]), ("sbom", vec!["a"])]
    {
        let output = sbomer(command, root.path(), &arguments);
        let printed = format!("{}{}", text(&output.stdout), text(&output.stderr));
        assert!(printed.contains("h.example") && !printed.contains("s3cret"), "{command}: {printed}");
    }
}

const ANDROID: &str = r#"library {
  maven_library { groupId: "a.b" artifactId: "c" version: "1.2.3" }
  repo_index { }
}
module_dependencies { module_name: "base" dependency_index: 0 }
repositories { maven_repo { url: "https://user:s3cret@h.example/maven" } }
"#;

#[test]
fn what_the_build_leaves_is_added_from_anywhere() {
    let config = "components:\n  app:\n    - verification-metadata.xml\n    - xcode: ci.yaml#xcode\n";
    let root = repository(&[("sbomer.yaml", config), ("verification-metadata.xml", ""), ("ci.yaml", "xcode: 4.5.6\n")]);
    let swift = r#"{"pins": [{"identity": "s", "kind": "remoteSourceControl", "location": "https://h.example/a/s",
        "state": {"revision": "0123", "version": "7.8.9"}}], "version": 3}"#;
    let build = repository(&[("sdkDependencies.txt", ANDROID), ("Package.resolved", swift)]);
    let added = |file: &str| build.path().join(file).to_str().unwrap().to_owned();
    let (android, ios) = (added("sdkDependencies.txt"), added("Package.resolved"));

    let warned = |arguments: &[&str]| {
        let output = sbomer("sbom", root.path(), &[&["app"], arguments].concat());
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        let is_incomplete = document["compositions"][0]["dependencies"][0] == "app";
        assert!(!text(&output.stdout).contains("s3cret"));
        let platforms = ["Android", "iOS"].map(|platform| text(&output.stderr).contains(platform));
        (document["components"].as_array().unwrap().len(), is_incomplete, platforms)
    };
    assert_eq!(warned(&[]), (1, true, [true, true]));
    assert_eq!(warned(&["--add", &android]), (2, true, [false, true]));
    assert_eq!(warned(&["--add", &android, "--add", &ios]), (3, true, [false, false]));

    std::fs::write(&android, "module_dependencies { module_name: \"base\" }\n").unwrap();
    std::fs::write(&ios, r#"{"pins": [], "version": 3}"#).unwrap();
    assert_eq!(warned(&["--add", &android, "--add", &ios]), (1, true, [true, true]));
}

#[test]
fn a_named_gradle_is_enough_to_warn_of_android() {
    let config = "components:\n  app:\n    - gradle: a.sh#GRADLE\n";
    let root = repository(&[("sbomer.yaml", config), ("a.sh", "GRADLE=1.2.3\n"), ("sdkDependencies.txt", ANDROID)]);
    assert!(
        text(&sbom(root.path(), "app").stderr)
            .contains("the native libraries of Android, if it is an Android app, are not")
    );
    let android = root.path().join("sdkDependencies.txt");
    let output = sbomer("sbom", root.path(), &["app", "--add", android.to_str().unwrap()]);
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["compositions"][0]["dependencies"], json!(["pkg:generic/gradle@1.2.3"]));
}

#[test]
fn what_ends_in_the_image_through_another_stage_is_said() {
    let dockerfile = "FROM alpine:1.2.3 AS ssh\nRUN apk add openssh\nFROM base:4.5.6\nCOPY --from=ssh /ssh /ssh\n";
    let config = "components:\n  server:\n    - base: Dockerfile#base\n";
    let output = sbom(repository(&[("sbomer.yaml", config), ("Dockerfile", dockerfile)]).path(), "server");
    let warning = "sbomer: warning: Dockerfile:2: what `apk add` installs is not in the SBOM, which says that it is \
                   incomplete: add the lib/apk/db/installed of its stage with --add\n";
    assert_eq!((text(&output.stderr), output.status.code()), (warning, Some(0)));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let components = document["components"].as_array().unwrap();
    let scopes: Vec<_> = components.iter().map(|component| json!([component["name"], component["scope"]])).collect();
    assert_eq!(scopes, [json!(["alpine", "required"]), json!(["base", "required"])]);
    assert_eq!(document["compositions"][0]["dependencies"][0], "server");
}

#[test]
fn the_list_of_alpine_takes_away_only_the_warning_of_what_it_has() {
    let dockerfile = "FROM alpine:1.2.3 AS ssh\nRUN apk add openssh\nFROM debian:4.5.6 AS deb\nRUN apt-get install x\n\
                      FROM alpine:1.2.3\nCOPY --from=ssh /ssh /ssh\nCOPY --from=deb /x /x\n";
    let config = "components:\n  a:\n    - alpine: Dockerfile#alpine\n";
    let installed = "P:alpine-release\nV:1.2.3-r0\n\nP:openssh\nV:9.9_p2-r0\nA:x86_64\nL:custom\nD:musl\n\nP:musl\nV:1.2.5-r0\nA:x86_64\nL:MIT\n\n";
    let list = "ssh/lib/apk/db/installed";
    let root = repository(&[
        ("sbomer.yaml", config),
        ("Dockerfile", dockerfile),
        (list, installed),
        ("empty/lib/apk/db/installed", ""),
    ]);
    let added = |file: &str| sbomer("sbom", root.path(), &["a", "--add", root.path().join(file).to_str().unwrap()]);

    let output = added(list);
    let warning = "sbomer: warning: Dockerfile:4: what `apt-get install` installs is not in the SBOM, which says that it \
                   is incomplete\n";
    assert_eq!((text(&output.stderr), output.status.code()), (warning, Some(0)));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let found = |name: &str| {
        let mut components = document["components"].as_array().unwrap().iter();
        components.find(|component| component["name"] == name).unwrap().clone()
    };
    let openssh = found("openssh");
    assert_eq!(openssh["purl"], "pkg:apk/alpine/openssh@9.9_p2-r0?arch=x86_64&distro=alpine-1.2.3");
    assert_eq!(
        (&openssh["scope"], &openssh["licenses"]),
        (&json!("required"), &json!([{"license": {"name": "custom"}}]))
    );
    assert_eq!(found("musl")["licenses"], json!([{"expression": "MIT"}]));
    assert_eq!(document["compositions"][0]["dependencies"][0], "a");

    assert_fails(&added("empty/lib/apk/db/installed"), 1, "empty/lib/apk/db/installed: it has no packages");
}

#[test]
fn the_warning_of_an_apk_add_needs_a_list_with_all_that_it_names() {
    let run = |packages: &str, lists: &[&str]| {
        let dockerfile = format!("FROM alpine:1.2.3\nRUN apk add {packages}\n");
        let lists: Vec<_> = lists
            .iter()
            .enumerate()
            .map(|(index, names)| {
                let list = names.split(' ').map(|name| format!("P:{name}\nV:1-r0\n\n")).collect::<String>();
                (format!("{index}/lib/apk/db/installed"), format!("P:alpine-release\nV:1.2.3-r0\np:cmd:x=1\n\n{list}"))
            })
            .collect();
        let config = "components:\n  a:\n    - alpine: Dockerfile#alpine\n";
        let mut files = vec![("sbomer.yaml", config), ("Dockerfile", dockerfile.as_str())];
        files.extend(lists.iter().map(|(file, list)| (file.as_str(), list.as_str())));
        let root = repository(&files);
        let added = lists.iter().map(|(file, _)| root.path().join(file).to_str().unwrap().to_owned());
        let added: Vec<_> = added.flat_map(|file| ["--add".to_owned(), file]).collect();
        let arguments: Vec<_> = ["a"].into_iter().chain(added.iter().map(String::as_str)).collect();
        let output = sbomer("sbom", root.path(), &arguments);
        assert_eq!(output.status.code(), Some(0));
        text(&output.stderr).to_owned()
    };
    assert_eq!(run("openssh curl=1-r0 cmd:x", &["other", "openssh curl"]), "");
    for lists in [&["other"][..], &["openssh", "openssh"], &["openssh", "curl"]] {
        assert!(run("openssh curl", lists).ends_with("since no list has openssh curl\n"), "{lists:?}");
    }
    assert!(
        run("openssh $MORE", &["openssh"])
            .ends_with("what $MORE is cannot be known, and no list takes this warning away\n")
    );

    let alone = repository(&[("sbomer.yaml", "components:\n  a: []\n"), ("lib/apk/db/installed", "P:musl\nV:1-r0\n")]);
    let list = alone.path().join("lib/apk/db/installed");
    let output = sbomer("sbom", alone.path(), &["a", "--add", list.to_str().unwrap()]);
    assert!(text(&output.stderr).contains("nothing in it says which distribution it is of"));
}

/// The purl, scope, hashes and references of each component.
fn summary(output: &Output) -> Vec<Value> {
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let components = document["components"].as_array().unwrap().iter();
    components
        .map(|found| json!([found["purl"], found["scope"], found["hashes"], found["externalReferences"]]))
        .collect()
}

#[test]
fn what_built_a_component_is_there_once_and_what_ships_wins() {
    let hashes = json!([{"alg": "SHA-256", "content": ONES}]);
    let tool = |name: &str, version: &str, purl: Option<&str>| {
        let url = format!("https://user:s3cret@h.example/{name}-{version}.zip?token=s3cret#s3cret");
        let reference = json!({"type": "distribution", "url": url, "hashes": hashes});
        let mut tool = json!({"type": "application", "name": name, "version": version, "hashes": hashes});
        tool["externalReferences"] = json!([reference]);
        if let Some(purl) = purl {
            tool["purl"] = json!(purl);
        }
        tool
    };
    let node = "pkg:generic/node@4.5.6?download_url=https://user:s3cret@h.example/node.zip";
    let mut jq = tool("jq", "1.2.3", None);
    jq["components"] = json!([tool("ships", "1.0.0", Some("pkg:npm/ships@1.0.0"))]);
    let components = [jq, tool("node", "4.5.6", Some(node)), tool("deno", "7.8.9", None)];
    let runner = json!({"bomFormat": "CycloneDX", "specVersion": "1.5", "components": components}).to_string();
    let config = "components:\n  a:\n    - pnpm-lock.yaml\n    - node: v.sh#NODE\n    - deno: v.sh#DENO\n";
    let versions = "NODE=4.5.6\nDENO=7.8.8\n";
    let files = [("sbomer.yaml", config), ("v.sh", versions), ("pnpm-lock.yaml", PNPM_LOCK), ("x/a.json", &runner)];
    let root = repository(&files);
    let runner = root.path().join("x/a.json");
    let runner = ["a", "--built-with", runner.to_str().unwrap()];
    let output = sbomer("sbom", root.path(), &runner);
    assert!(!text(&output.stdout).contains("s3cret"));
    let from = |file: &str| json!([{"type": "distribution", "url": format!("https://h.example/{file}.zip"), "hashes": hashes}]);
    let deno = json!(["pkg:generic/deno@7.8.8", "required", null, null]);
    let only_dev = json!(["pkg:npm/only-dev@2.0.0", "excluded", hashes, null]);
    assert_eq!(
        summary(&output),
        [
            deno.clone(),
            json!(["pkg:generic/deno@7.8.9", "excluded", null, from("deno-7.8.9")]),
            json!(["pkg:generic/jq@1.2.3", "excluded", null, from("jq-1.2.3")]),
            json!(["pkg:generic/node@4.5.6", "required", null, from("node-4.5.6")]),
            only_dev.clone(),
            json!(["pkg:npm/ships@1.0.0", "required", hashes, from("ships-1.0.0")]),
        ]
    );
    let node = json!(["pkg:generic/node@4.5.6", "required", null, null]);
    let ships = json!(["pkg:npm/ships@1.0.0", "required", hashes, null]);
    assert_eq!(summary(&sbom(root.path(), "a")), [deno, node, only_dev, ships]);
}

#[test]
fn no_path_of_the_machine_that_builds_is_written() {
    let root = repository(&[("sbomer.yaml", "components:\n  a: []\n")]);
    let built_with = |component: Value| {
        let file = root.path().join("x.json");
        let document =
            json!({"bomFormat": "CycloneDX", "specVersion": "1.6", "components": [{"name": "b"}, component]});
        std::fs::write(&file, document.to_string()).unwrap();
        sbomer("sbom", root.path(), &["a", "--built-with", file.to_str().unwrap()])
    };
    for path in ["/home/s3cret/bin/jq", "~/s3cret/jq", "C:\\Users\\s3cret\\jq", "file:///home/s3cret/jq"] {
        let output = built_with(json!({"name": path, "version": "1.2.3"}));
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        let found = &document["components"][1];
        let purl = json!("pkg:generic/jq@1.2.3");
        assert_eq!([&found["name"], &found["purl"], &found["bom-ref"]], [&json!("jq"), &purl, &purl], "{path}");
        assert!(!text(&output.stdout).contains("s3cret"), "{path}");

        let encoded = path.replace('/', "%2F").replace('\\', "%5C");
        for component in [
            json!({"name": "jq", "group": path}),
            json!({"name": "jq", "version": path}),
            json!({"name": "jq", "purl": format!("pkg:generic/{path}@1.2.3")}),
            json!({"name": "jq", "purl": format!("pkg:generic/{encoded}@1.2.3")}),
            json!({"name": "jq", "purl": format!("pkg:generic/{encoded}/jq@1.2.3")}),
            json!({"name": "jq", "purl": format!("pkg:generic/jq@{encoded}")}),
        ] {
            let output = built_with(component.clone());
            assert_fails(&output, 1, "x.json: /components/1: its `");
            assert!(!text(&output.stderr).contains("s3cret"), "{component}");
        }
        let qualified =
            built_with(json!({"name": "jq", "purl": format!("pkg:deb/debian/jq@1.2.3?file_name={encoded}")}));
        assert_eq!(qualified.status.code(), Some(0));
        assert!(!text(&qualified.stdout).contains("s3cret"), "{path}");
    }
    assert_fails(&built_with(json!({"name": "/"})), 1, "x.json: /components/1: it has no `name`");
}

#[test]
fn an_sbom_of_sbomer_can_be_what_built_another_one() {
    let deno = format!(
        r#"{{"version": "5", "npm": {{"ball@1.0.0": {{"tarball": "https://h.example/b.tgz?token=1"}}}}, "remote": {{
  "https://h.example/std@1.0.0/a.ts": "{ONES}", "https://h.example/loose.ts?x=1": "{ONES}"}}}}"#
    );
    let cargo = "version = 4\n\n[[package]]\nname = \"own\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"forked\"\n\
                 version = \"1.0.0\"\nsource = \"git+ssh://git@h.example/forked#0123abc\"\n";
    let dockerfile = format!("FROM localhost:5000/tool:1.0.0@sha256:{ONES}\nCOPY --from=a/b:2.0.0 / /\n");
    let config = "components:\n  tools:\n    - deno.lock\n    - Cargo.lock\n    - pnpm-lock.yaml\n    - tool: Dockerfile#tool\n    \
                  - jq: v.sh#JQ\n  a:\n    - jq: v.sh#JQ\n";
    let files = [
        ("sbomer.yaml", config),
        ("deno.lock", &deno),
        ("Cargo.lock", cargo),
        ("pnpm-lock.yaml", PNPM_LOCK),
        ("Dockerfile", &dockerfile),
        ("v.sh", "JQ=1.2.3\n"),
    ];
    let root = repository(&files);
    let tools = sbom(root.path(), "tools");
    let file = root.path().join("tools.cdx.json");
    std::fs::write(&file, &tools.stdout).unwrap();
    let built = |component: &str| sbomer("sbom", root.path(), &[component, "--built-with", file.to_str().unwrap()]);

    let purls = |components: &[Value]| components.iter().map(|found| found[0].clone()).collect::<Vec<_>>();
    let (tools, both) = (summary(&tools), summary(&built("tools")));
    assert_eq!(purls(&tools), purls(&both));
    let scopes = |components: &[Value]| components.iter().map(|found| found[1].clone()).collect::<Vec<_>>();
    assert_eq!(scopes(&tools), scopes(&both));

    let of_another = summary(&built("a"));
    assert_eq!(of_another.len(), tools.len());
    let required: Vec<_> = of_another.iter().filter(|found| found[1] == "required").map(|found| &found[0]).collect();
    assert_eq!(required, ["pkg:generic/jq@1.2.3"]);
}

#[test]
fn a_file_that_is_not_an_sbom_fails_and_is_named() {
    let root = repository(&[("sbomer.yaml", "components:\n  a: []\n"), ("x.json", "{}")]);
    for (file, reason) in
        [("x.json", "x.json: it is not an SBOM in CycloneDX JSON"), ("y.json", "y.json: No such file")]
    {
        let path = root.path().join(file);
        assert_fails(&sbomer("sbom", root.path(), &["a", "--built-with", path.to_str().unwrap()]), 1, reason);
    }
}

#[test]
fn a_file_to_add_that_is_not_there_or_not_known_fails_and_is_named() {
    let root = repository(&[
        ("sbomer.yaml", "components:\n  app: []\n"),
        ("other.txt", ""),
        ("x/sdkDependencies.txt", "library {"),
    ]);
    for (file, reason) in [
        ("sdkDependencies.txt", "sdkDependencies.txt: No such file"),
        ("other.txt", "other.txt: sbomer cannot read this lockfile yet"),
        ("x/sdkDependencies.txt", "x/sdkDependencies.txt: it is cut short"),
    ] {
        let path = root.path().join(file);
        assert_fails(&sbomer("sbom", root.path(), &["app", "--add", path.to_str().unwrap()]), 1, reason);
    }
}

#[test]
fn a_name_can_say_the_type_of_its_package() {
    for (name, kind, package, purl, scope) in [
        ("npm/leaflet", "library", "leaflet", "pkg:npm/leaflet@1.2.3", "required"),
        ("npm/@a/b", "library", "@a/b", "pkg:npm/%40a/b@1.2.3", "required"),
        ("npm/playwright", "library", "playwright", "pkg:npm/playwright@1.2.3", "excluded"),
        ("maven/a.b/c", "library", "a.b/c", "pkg:maven/a.b/c@1.2.3", "required"),
        ("github/acme/tool", "library", "acme/tool", "pkg:github/acme/tool@1.2.3", "required"),
        ("golang/h.example/a/b", "library", "h.example/a/b", "pkg:golang/h.example/a/b@1.2.3", "required"),
        ("pypi/A.b__c", "library", "A.b__c", "pkg:pypi/a-b-c@1.2.3", "required"),
        ("leaflet", "application", "leaflet", "pkg:generic/leaflet@1.2.3", "required"),
        ("acme/tool", "application", "acme/tool", "pkg:generic/acme/tool@1.2.3", "required"),
    ] {
        let config = format!("components:\n  a:\n    - {name}: a.sh#A\n");
        let output = sbom(repository(&[("sbomer.yaml", &config), ("a.sh", "A=1.2.3\n")]).path(), "a");
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        let found = &document["components"][0];
        assert_eq!(
            [&found["type"], &found["name"], &found["purl"], &found["scope"]],
            [&json!(kind), &json!(package), &json!(purl), &json!(scope)]
        );
    }
}

#[test]
fn a_typed_name_and_a_lockfile_are_the_same_package() {
    let config = "components:\n  a:\n    - pnpm-lock.yaml\n    - npm/only-dev: a.sh#A\n";
    let root = repository(&[("sbomer.yaml", config), ("a.sh", "A=2.0.0\n"), ("pnpm-lock.yaml", PNPM_LOCK)]);
    let document: Value = serde_json::from_slice(&sbom(root.path(), "a").stdout).unwrap();
    let components = document["components"].as_array().unwrap();
    assert_eq!((components.len(), &components[0]["scope"]), (2, &json!("required")));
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
