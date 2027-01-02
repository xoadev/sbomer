mod common;

use common::registries::{Registries, digest};
use common::{git, repository, text};
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const RUNTIME: &str = r"components:
  server:
    - node: server/Dockerfile#node
  tools:
    - node: tools/Dockerfile#node
    - node: tools/setup.sh#NODE_VERSION
";

/// A runtime in two Dockerfiles and a script, and its versions.
fn runtime() -> (TempDir, Registries) {
    let server = format!(
        "# ñ\r\nFROM node:1.2.3-slim@{} AS build # 1.2.3\r\nFROM node:1.2.3\r\nRUN a 1.2.3",
        digest("1.2.3-slim")
    );
    let root = repository(&[
        ("sbomer.yaml", RUNTIME),
        ("server/Dockerfile", &server),
        ("tools/Dockerfile", "ARG NODE=1.2.3\nFROM node:${NODE}-slim\n"),
        ("tools/setup.sh", "#!/bin/sh\nexport NODE_VERSION='1.2.3' # 1.2.3\n"),
    ]);
    let registries = Registries::new();
    registries.docker(
        "library/node",
        &[
            ("latest", Some(9)),
            ("1.2.3", Some(99)),
            ("1.2.3-slim", Some(99)),
            ("1.10.0", Some(9)),
            ("1.10.0-slim", Some(8)),
            ("1.11.0", Some(8)),
        ],
    );
    (root, registries)
}

fn files(root: &Path, names: &[&str]) -> Vec<String> {
    names.iter().map(|name| std::fs::read_to_string(root.join(name)).unwrap()).collect()
}

/// A repository with one script, `a.sh`, which has each name in a variable of its own: `A0`, `A1`…
fn script(versions: &[(&str, &str)], more: &str) -> TempDir {
    let names = versions.iter().enumerate();
    let names: String = names.map(|(index, (name, _))| format!("    - {name}: a.sh#A{index}\n")).collect();
    let values = versions.iter().enumerate();
    let values: String = values.map(|(index, (_, version))| format!("A{index}={version}\n")).collect();
    repository(&[("sbomer.yaml", &format!("components:\n  a:\n{names}{more}")), ("a.sh", &values)])
}

fn rows(output: &Output) -> Vec<Value> {
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    document["names"].as_array().unwrap().clone()
}

fn statuses(output: &Output) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    rows(output).iter().map(|row| (text(&row["name"]), text(&row["status"]))).collect()
}

#[test]
fn a_runtime_in_two_dockerfiles_and_a_script_moves_at_once() {
    let (root, registries) = runtime();
    let root = root.path();
    let names = ["server/Dockerfile", "tools/Dockerfile", "tools/setup.sh"];
    let before = files(root, &names);
    let output = registries.sbomer("upgrade", root, &[]);
    assert_eq!(
        text(&output.stdout),
        "upgraded: node: 1.2.3 -> 1.10.0 in server/Dockerfile:2,3, tools/Dockerfile:1, tools/setup.sh:2 \
         (1.11.0 has no image node:1.11.0-slim)\n"
    );
    assert_eq!((text(&output.stderr), output.status.code()), ("", Some(0)));
    let old = format!("1.2.3-slim@{}", digest("1.2.3-slim"));
    let new = format!("1.10.0-slim@{}", digest("1.10.0-slim"));
    let expected = [
        before[0].replace(&old, &new).replace("FROM node:1.2.3\r", "FROM node:1.10.0\r"),
        before[1].replace("1.2.3", "1.10.0"),
        before[2].replace("'1.2.3'", "'1.10.0'"),
    ];
    assert_eq!(files(root, &names), expected);
    git(root, &["init", "--quiet"]);
    git(root, &["add", "."]);
    let check = registries.sbomer("check", root, &[]);
    assert_eq!(text(&check.stdout), "no problems\n");
    let again = registries.sbomer("upgrade", root, &[]);
    assert_eq!(text(&again.stdout), "left: node: 1.10.0: 1.11.0 has no image node:1.11.0-slim\n");
}

#[test]
fn a_dry_run_says_what_the_real_one_does_and_writes_nothing() {
    for arguments in [&[][..], &["--json"]] {
        let (root, registries) = runtime();
        let names = ["server/Dockerfile", "tools/Dockerfile", "tools/setup.sh", "sbomer.yaml"];
        let before = files(root.path(), &names);
        let dry = registries.sbomer("upgrade", root.path(), &[arguments, &["--dry-run"]].concat());
        assert_eq!(files(root.path(), &names), before);
        let real = registries.sbomer("upgrade", root.path(), arguments);
        assert_ne!(files(root.path(), &names), before);
        assert_eq!((text(&dry.stdout), dry.status.code()), (text(&real.stdout), real.status.code()));
    }
}

#[test]
fn json_says_what_is_written_in_each_place() {
    let (root, registries) = runtime();
    let places = rows(&registries.sbomer("upgrade", root.path(), &["--json"]))[0]["places"].clone();
    for place in places.as_array().unwrap() {
        let text = files(root.path(), &[place["file"].as_str().unwrap()]).remove(0);
        let line = usize::try_from(place["line"].as_u64().unwrap()).unwrap();
        assert!(text.lines().nth(line - 1).unwrap().contains(place["to"].as_str().unwrap()), "{place}");
    }
    assert_eq!(places.as_array().unwrap().len(), 4);
}

#[test]
fn no_registry_gives_a_version_that_is_new_has_no_date_or_is_a_pre_release() {
    let releases = [
        ("1.2.3", Some(99)),
        ("1.3.0", Some(8)),
        ("1.4.0", None),
        ("1.5.0", Some(6)),
        ("1.6.0-rc.1", Some(30)),
        ("1.7.0-alpha.0.1.0", Some(30)),
    ];
    let registries = Registries::new();
    registries.npm("@acme%2ftool", "1.5.0", &releases);
    registries.cargo("to/ol/tool", &releases);
    registries.pypi("acme-tool", &releases);
    registries.github("acme/tool", &releases);
    registries.docker("acme/tool", &releases);
    for (name, more) in [
        ("npm/@acme/tool", ""),
        ("cargo/tool", ""),
        ("pypi/Acme_Tool", ""),
        ("github/acme/tool", ""),
        ("tool", "sources:\n  tool: docker/acme/tool\n"),
    ] {
        let root = script(&[(name, "1.2.3")], more);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        let said = text(&output.stdout);
        assert!(said.starts_with(&format!("upgraded: {name}: 1.2.3 -> 1.3.0 in a.sh:1 (1.5.0 is from ")), "{said}");
        assert_eq!(files(root.path(), &["a.sh"]), ["A0=1.3.0\n"]);
        let again = registries.sbomer("upgrade", root.path(), &[]);
        assert!(text(&again.stdout).contains("less than a week ago"), "{name}");
    }
}

#[test]
fn what_its_authors_took_back_or_mark_is_not_taken() {
    let registries = Registries::new();
    let old = "2020-01-01T00:00:00Z";
    registries.answers(
        "registry.npmjs.org/tool",
        "200 OK",
        format!(
            r#"{{"dist-tags": {{"latest": "1.3.0"}}, "versions": {{"1.2.3": {{}}, "1.2.9": {{"deprecated": "why"}},
                "1.3.0": {{"deprecated": true}}, "1.4.0": {{}}}},
                "time": {{"1.2.3": "{old}", "1.2.9": "{old}", "1.3.0": "{old}", "1.4.0": "{old}"}}}}"#
        ),
    );
    let line = |version, yanked| format!("{{\"vers\": \"{version}\", \"yanked\": {yanked}, \"pubtime\": \"{old}\"}}\n");
    registries.answers("index.crates.io/3/b/bit", "200 OK", line("1.2.3", false) + &line("1.3.0", true));
    let file = |yanked| format!("[{{\"upload_time_iso_8601\": \"{old}\", \"yanked\": {yanked}}}]");
    let releases = format!("{{\"releases\": {{\"1.2.3\": {}, \"1.3.0\": {}}}}}", file(false), file(true));
    registries.answers("pypi.org/pypi/tool/json", "200 OK", releases);
    let release = |tag, mark| {
        format!("{{\"tag_name\": \"{tag}\", \"draft\": false, \"prerelease\": {mark}, \"published_at\": \"{old}\"}}")
    };
    registries.answers(
        "api.github.com/repos/acme/tool/releases?per_page=100",
        "200 OK",
        format!("[{}, {}, {}]", release("tool-v1.3.0", true), release("other-v1.4.0", false), release("v1.2.3", false)),
    );
    let names = ["npm/tool", "cargo/bit", "pypi/tool", "github/acme/tool"];
    let root = script(&names.map(|name| (name, "1.2.3")), "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let expected: String = names.iter().map(|name| format!("up to date: {name}: 1.2.3\n")).collect();
    assert_eq!(text(&output.stdout), expected);
}

#[test]
fn a_major_is_told_apart_and_can_be_left_out() {
    let registries = Registries::new();
    registries.npm("one", "2.0.0", &[("1.2.3", Some(99)), ("1.3.0", Some(50)), ("2.0.0", Some(20))]);
    registries.npm("two", "0.2.0", &[("0.1.0", Some(99)), ("0.2.0", Some(50))]);
    let versions = [("npm/one", "1.2.3"), ("npm/two", "0.1.0")];
    let root = script(&versions, "");
    let output = registries.sbomer("upgrade", root.path(), &["--no-major"]);
    assert_eq!(
        text(&output.stdout),
        "upgraded: npm/one: 1.2.3 -> 1.3.0 in a.sh:1 (2.0.0 is another major version)\n\
         left: npm/two: 0.1.0: 0.2.0 is another major version\n"
    );
    let output = registries.sbomer("upgrade", root.path(), &["npm/one", "--json"]);
    let rows = rows(&output);
    assert_eq!((rows.len(), &rows[0]["major"], &rows[0]["to"]), (1, &Value::Bool(true), &Value::from("2.0.0")));
    assert_eq!(files(root.path(), &["a.sh"]), ["A0=2.0.0\nA1=0.1.0\n"]);
}

#[test]
fn a_registry_that_fails_changes_nothing_for_its_name_and_shows_in_the_exit_code() {
    let registries = Registries::new();
    registries.npm("good", "1.3.0", &[("1.3.0", Some(9))]);
    registries.answers("registry.npmjs.org/down", "500 Internal Server Error", "");
    registries.answers(
        "registry.npmjs.org/strange",
        "200 OK",
        "{\"versions\": \"\u{1b}[31mhttps://user:key@a.example\"}",
    );
    registries.answers("registry.npmjs.org/busy", "429 Too Many Requests", "");
    registries.answers("registry.npmjs.org/away", "302 Found\r\nLocation: https://b.example/away", "");
    registries.answers("registry.npmjs.org/plain", "302 Found\r\nLocation: http://registry.npmjs.org/good", "");
    registries.answers("registry.npmjs.org/round", "302 Found\r\nLocation: https://registry.npmjs.org/round", "");
    let bad = ["down", "strange", "busy", "away", "plain", "round", "none"].map(|name| format!("npm/{name}"));
    let mut versions = vec![("npm/good", "1.2.3")];
    versions.extend(bad.iter().map(|name| (name.as_str(), "1.2.3")));
    let root = script(&versions, "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert_eq!(said.lines().filter(|line| line.starts_with("failed: npm/")).count(), bad.len(), "{said}");
    assert!(!said.contains('\u{1b}') && !said.contains("key"), "{said}");
    assert!(!registries.asked().iter().any(|address| address.starts_with("b.example")));
    assert_eq!(output.status.code(), Some(1));
    let expected = ["A0=1.3.0\n".to_owned(), (1..=bad.len()).map(|index| format!("A{index}=1.2.3\n")).collect()];
    assert_eq!(files(root.path(), &["a.sh"]), [expected.concat()]);
}

#[test]
fn a_repository_that_changed_its_name_is_followed() {
    let registries = Registries::new();
    registries.github("acme/new", &[("v1.3.0", Some(9))]);
    registries.answers(
        "api.github.com/repos/acme/old/releases?per_page=100",
        "301 Moved Permanently\r\nLocation: https://api.github.com/repos/acme/new/releases?per_page=100",
        "",
    );
    let root = script(&[("github/acme/old", "v1.2.3")], "");
    registries.sbomer("upgrade", root.path(), &[]);
    assert_eq!(files(root.path(), &["a.sh"]), ["A0=v1.3.0\n"]);
}

#[test]
fn a_digest_that_is_not_one_is_not_written() {
    let registries = Registries::new();
    registries.docker("library/tool", &[("1.3.0", Some(9))]);
    let pushed = r#"{"digest": "sha256:ab\nRUN evil", "tag_last_pushed": "2020-01-01T00:00:00Z"}"#;
    registries.answers("hub.docker.com/v2/repositories/library/tool/tags/1.3.0", "200 OK", pushed);
    let root = repository(&[
        ("sbomer.yaml", "components:\n  a:\n    - tool: Dockerfile#tool\n"),
        ("Dockerfile", "FROM tool:1.2.3@sha256:ab\n"),
    ]);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert_eq!(statuses(&output_json(&registries, &root)), [("tool".to_owned(), "failed".to_owned())]);
    assert!(!text(&output.stdout).contains("evil"));
    assert_eq!(files(root.path(), &["Dockerfile"]), ["FROM tool:1.2.3@sha256:ab\n"]);
}

fn output_json(registries: &Registries, root: &TempDir) -> Output {
    registries.sbomer("upgrade", root.path(), &["--json", "--dry-run"])
}

#[test]
fn a_name_that_tries_to_get_out_is_never_asked_for() {
    for name in [
        "npm/..",
        "npm/a@b.example",
        "npm/a?b",
        "npm/-a",
        "npm/a%2fb",
        "github/../a",
        "github/a/..",
        "github/-a/b",
        "github/a/b?c",
        "cargo/../a",
        "pypi/a#b",
    ] {
        let registries = Registries::new();
        let root = script(&[(&format!("'{name}'"), "1.2.3")], "");
        let output = registries.sbomer("upgrade", root.path(), &[]);
        assert!(matches!(output.status.code(), Some(1 | 2)), "{name}: {}", text(&output.stdout));
        assert_eq!(registries.asked(), [""; 0], "{name}");
    }
    let registries = Registries::new();
    let root = repository(&[
        ("sbomer.yaml", "components:\n  a:\n    - tool: 'Dockerfile#/:([\\d.]+)/'\n"),
        ("Dockerfile", "FROM ../../a:1.2.3\n"),
    ]);
    assert_eq!(statuses(&output_json(&registries, &root))[0].1, "left");
    assert_eq!(registries.asked(), [""; 0]);
}

#[test]
fn every_name_is_accounted_for() {
    let config = "components:
  a:
    - Cargo.lock
    - lost.lock
    - node: a.sh#NODE
    - cargo/leaf: a.sh#LEAF
    - editor: a.sh#EDITOR
    - maven/acme/tool: a.sh#MAVEN
    - npm/moves: a.sh#MOVES
    - npm/newest: a.sh#NEWEST
    - npm/range: a.sh#RANGE
    - npm/behind: a.sh#BEHIND
    - npm/short: a.sh#SHORT
    - npm/down: a.sh#DOWN
    - npm/broken: a.sh#BROKEN
    - one: a.sh#SHARED
    - two: a.sh#SHARED
    - split: Dockerfile#split
    - own: Dockerfile#own
  b:
    - npm/moves: a.sh#MOVES
exceptions:
  - {name: node, until: 2020-01-01, reason: why}
";
    let script = "NODE=1.2.3\nLEAF=1.0.0\nEDITOR=1.2.3\nMAVEN=1.2.3\nMOVES=1.2.3\nNEWEST=1.2.3\nRANGE=^1.2.3\n\
                  BEHIND=3.2.1\nSHORT=1.2\nDOWN=1.2.3\nSHARED=1.2.3\n";
    let lockfile = "version = 4\n\n[[package]]\nname = \"leaf\"\nversion = \"1.0.0\"\n\
                    source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    let dockerfile = format!("ARG V=1.2.3\nFROM split:${{V}}@{}\nFROM h.example/own:1.2.3\n", digest("a"));
    let root =
        repository(&[("sbomer.yaml", config), ("a.sh", script), ("Cargo.lock", lockfile), ("Dockerfile", &dockerfile)]);
    let registries = Registries::new();
    for name in ["moves", "behind", "short"] {
        registries.npm(name, "1.3.0", &[("1.2.3", Some(99)), ("1.3.0", Some(9))]);
    }
    registries.npm("newest", "1.2.3", &[("1.2.3", Some(99))]);
    let output = registries.sbomer("upgrade", root.path(), &["--json"]);
    let statuses = statuses(&output);
    let expected = [
        ("node", "left"),
        ("cargo/leaf", "left"),
        ("editor", "left"),
        ("maven/acme/tool", "left"),
        ("npm/moves", "upgraded"),
        ("npm/newest", "up-to-date"),
        ("npm/range", "left"),
        ("npm/behind", "left"),
        ("npm/short", "left"),
        ("npm/down", "failed"),
        ("npm/broken", "failed"),
        ("one", "left"),
        ("two", "left"),
        ("split", "left"),
        ("own", "left"),
        ("lost.lock", "failed"),
    ];
    assert_eq!(statuses, expected.map(|(name, status)| (name.to_owned(), status.to_owned())));
    let unexplained =
        |row: &&Value| row["reason"].is_null() && ["left", "failed"].contains(&row["status"].as_str().unwrap());
    assert!(!rows(&output).iter().any(|row| unexplained(&row)));
    assert_eq!(files(root.path(), &["a.sh", "Dockerfile"]), [script.replace("MOVES=1.2.3", "MOVES=1.3.0"), dockerfile]);
}

#[test]
fn places_that_differ_end_with_the_same_version() {
    let registries = Registries::new();
    registries.npm("tool", "1.3.0", &[("1.2.3", Some(99)), ("1.3.0", Some(9))]);
    let root = script(&[("npm/tool", "1.2.3"), ("npm/tool", "1.3.0")], "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert_eq!(text(&output.stdout), "upgraded: npm/tool: 1.2.3, 1.3.0 -> 1.3.0 in a.sh:1,2\n");
    assert_eq!(files(root.path(), &["a.sh"]), ["A0=1.3.0\nA1=1.3.0\n"]);
}

#[test]
fn a_file_that_cannot_be_written_leaves_the_others_as_they_were() {
    let (root, registries) = runtime();
    let names = ["server/Dockerfile", "tools/Dockerfile", "tools/setup.sh"];
    let before = files(root.path(), &names);
    std::fs::set_permissions(root.path().join(names[2]), std::fs::Permissions::from_mode(0o444)).unwrap();
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stderr).contains("setup.sh, so nothing is changed"), "{}", text(&output.stderr));
    assert!(!text(&output.stderr).contains("put back"));
    assert_eq!((text(&output.stdout), output.status.code()), ("", Some(2)));
    assert_eq!(files(root.path(), &names), before);
}

#[test]
fn a_name_that_is_not_there_or_a_machine_without_curl_is_an_error() {
    let (root, registries) = runtime();
    let output = registries.sbomer("upgrade", root.path(), &["nod"]);
    assert!(text(&output.stderr).contains("no version named `nod`, only node"));
    assert_eq!(output.status.code(), Some(2));
    let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    let output = sbomer.env("PATH", "").arg("upgrade").arg("--root").arg(root.path()).output().unwrap();
    assert!(text(&output.stderr).contains("curl, which is not in the PATH"), "{}", text(&output.stderr));
    assert_eq!(output.status.code(), Some(2));
}

/// `curl` is the only way out that sbomer has, and here it leaves a file when it is run.
#[test]
fn only_upgrade_opens_the_network() {
    let (root, _registries) = runtime();
    let root = root.path();
    git(root, &["init", "--quiet"]);
    git(root, &["add", "."]);
    let bin = tempfile::tempdir().unwrap();
    let (curl, was_run) = (bin.path().join("curl"), bin.path().join("was-run"));
    std::fs::write(&curl, format!("#!/bin/sh\n: >'{}'\nexit 1\n", was_run.display())).unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
    let run = |arguments: &[&str]| {
        let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
        sbomer.env("PATH", &path).args(arguments).arg("--root").arg(root).output().unwrap().status.code()
    };
    let codes: HashMap<_, _> =
        [&["list"][..], &["check"], &["sbom", "server"]].map(|command| (command[0], run(command))).into();
    assert_eq!(codes, HashMap::from([("list", Some(0)), ("check", Some(0)), ("sbom", Some(0))]));
    std::fs::remove_file(root.join("sbomer.yaml")).unwrap();
    assert_eq!(run(&["init"]), Some(0));
    assert!(!was_run.exists());
    run(&["upgrade"]);
    assert!(was_run.exists());
}

/// A registry where each of these tools of npm has 1.2.3 and 1.3.0.
fn with_tools(names: &[&str]) -> Registries {
    let registries = Registries::new();
    for name in names {
        registries.npm(name, "1.3.0", &[("1.2.3", Some(99)), ("1.3.0", Some(9))]);
    }
    registries
}

#[test]
fn two_names_of_a_dockerfile_move_in_any_order() {
    let registries = with_tools(&["pnpm"]);
    for image in ["library/one", "library/two"] {
        registries.docker(image, &[("1.3.0", Some(9)), ("1.3.0-slim", Some(9))]);
    }
    let names = ["one: Dockerfile#one", "two: Dockerfile#two", "pnpm: 'Dockerfile#/pnpm@(.*)/'"];
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let references: String = order.iter().map(|index| format!("    - {}\n", names[*index])).collect();
        let root = repository(&[
            ("sbomer.yaml", &format!("components:\n  a:\n{references}")),
            ("Dockerfile", "FROM one:1.2.3-slim@sha256:ab\nRUN npm i -g pnpm@1.2.3\nFROM two:1.2.3\n"),
        ]);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        let digest = digest("1.3.0-slim");
        let expected = format!("FROM one:1.3.0-slim@{digest}\nRUN npm i -g pnpm@1.3.0\nFROM two:1.3.0\n");
        assert_eq!(files(root.path(), &["Dockerfile"]), [expected], "{}", text(&output.stdout));
    }
}

#[test]
fn a_number_beside_what_would_no_longer_be_true_is_left() {
    let registries = with_tools(&["tool"]);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let hash = format!("{commit}0123456789abcdef01234567");
    for (file, line) in [
        ("compose.yaml", format!("image: tool:1.2.3@sha256:{hash}")),
        ("compose.yaml", "image: tool:1.2.3-slim".to_owned()),
        ("compose.yaml", "image: tool:1.2.3${VARIANT}".to_owned()),
        ("package.json", "\"packageManager\": \"tool@1.2.3+sha512.0123abc\"".to_owned()),
        ("a.txt", format!("uses: acme/tool@{commit} # v1.2.3")),
        ("a.txt", format!("tool==1.2.3 --hash=sha256:{hash}")),
        ("a.txt", format!("tool==1.2.3 \\\n    --hash=sha256:{hash}")),
        ("a.txt", format!("ADD --checksum=sha256:{hash} \\\n  https://h.example/tool-1.2.3.tar.gz /a")),
        ("a.txt", format!("curl https://h.example/tool-1.2.3.tar.gz; echo {hash}")),
        ("a.txt", format!("RUN curl -O a-1.2.3.tar.gz \\\n # why\n && echo \"{hash}  a\" \\\n | sha256sum -c")),
        ("a.txt", format!("RUN echo {hash} >a \\\n  && true \\\n  && curl -O a-1.2.3.tar.gz")),
        ("a.txt", "rev: 0123abc # v1.2.3".to_owned()),
        ("a.txt", "uses: acme/tool@0123456 # v1.2.3".to_owned()),
        ("a.txt", "tool 1.2.3.4".to_owned()),
        ("a.txt", "tool 0.1.2.3".to_owned()),
        ("a.txt", "tool 1.2.3rc1".to_owned()),
    ] {
        let config = format!("components:\n  a:\n    - npm/tool: '{file}#/(1\\.\\d+\\.\\d+)/'\n");
        let root = repository(&[("sbomer.yaml", &config), (file, &line)]);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        assert!(text(&output.stdout).contains("which would not move with it"), "{line}: {}", text(&output.stdout));
        assert_eq!(files(root.path(), &[file]), [line]);
    }
    for (line, moved) in [
        ("https://h.example/v1.2.3/tool.tar.gz", "https://h.example/v1.3.0/tool.tar.gz"),
        ("RUN get tool@1.2.3 \\\n && echo 1", "RUN get tool@1.3.0 \\\n && echo 1"),
        ("tool-1.2.3.tar.gz", "tool-1.3.0.tar.gz"),
        (
            "rev: 0123abc\ntool 1.2.3 20270101 defaced\nrev: 0123abc",
            "rev: 0123abc\ntool 1.3.0 20270101 defaced\nrev: 0123abc",
        ),
    ] {
        let config = "components:\n  a:\n    - npm/tool: 'a.txt#/(1\\.\\d+\\.\\d+)/'\n";
        let root = repository(&[("sbomer.yaml", config), ("a.txt", line)]);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        assert_eq!(files(root.path(), &["a.txt"]), [moved], "{}", text(&output.stdout));
    }
}

#[test]
fn a_dockerfile_under_another_name_is_still_one() {
    let registries = with_tools(&[]);
    registries.docker("library/tool", &[("1.3.0-slim", Some(9))]);
    let places = ["link.txt#/tool:(\\S+)/", "Dockerfile#tool"];
    for places in [&places[..], &places[..1], &[places[1], places[0]]] {
        let references: String = places.iter().map(|place| format!("    - tool: '{place}'\n")).collect();
        let root = repository(&[
            ("sbomer.yaml", &format!("components:\n  a:\n{references}")),
            ("Dockerfile", "FROM tool:1.2.3-slim@sha256:ab\n"),
        ]);
        std::os::unix::fs::symlink("Dockerfile", root.path().join("link.txt")).unwrap();
        let output = registries.sbomer("upgrade", root.path(), &[]);
        let expected = format!("FROM tool:1.3.0-slim@{}\n", digest("1.3.0-slim"));
        assert_eq!(files(root.path(), &["Dockerfile"]), [expected], "{}", text(&output.stdout));
    }
}

#[test]
fn a_package_of_npm_without_a_latest_that_is_a_number_is_left() {
    let registries = Registries::new();
    registries.npm("one", "2.0.0-rc.1", &[("1.2.3", Some(99)), ("1.3.0", Some(9))]);
    let old = "2020-01-01T00:00:00Z";
    let none =
        format!(r#"{{"dist-tags": {{"next": "1.3.0"}}, "versions": {{"1.3.0": {{}}}}, "time": {{"1.3.0": "{old}"}}}}"#);
    registries.answers("registry.npmjs.org/two", "200 OK", none);
    let root = script(&[("npm/one", "1.2.3"), ("npm/two", "1.2.3")], "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert_eq!(said.matches("has no `latest` that is only numbers").count(), 2, "{said}");
    assert_eq!((said.matches("left: ").count(), output.status.code()), (2, Some(0)));
}

#[test]
fn an_answer_too_long_is_not_read_whole_however_it_is_compressed() {
    let registries = with_tools(&["tool"]);
    let gzip = Command::new("sh").args(["-c", "head -c 100000000 /dev/zero | gzip"]).output().unwrap().stdout;
    registries.answers("registry.npmjs.org/long", "200 OK\r\nContent-Encoding: gzip", gzip);
    let root = script(&[("npm/long", "1.2.3"), ("npm/tool", "1.2.3")], "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stdout).contains("failed: npm/long: 1.2.3: registry.npmjs.org answers too much"));
    assert_eq!(files(root.path(), &["a.sh"]), ["A0=1.2.3\nA1=1.3.0\n"]);
}

#[test]
fn what_a_lockfile_that_cannot_be_read_may_have_is_left() {
    let registries = with_tools(&["tool", "other"]);
    registries.pypi("tool", &[("1.3.0", Some(9))]);
    for (lockfile, bytes, statuses_of_npm) in [
        ("bun.lockb", &b"\xff\xfe\x00"[..], ["left", "left"]),
        ("package-lock.json", b"{\"packages\": {\"node_modules/tool\": {}}}", ["left", "upgraded"]),
    ] {
        let names = [("npm/tool", "1.2.3"), ("npm/other", "1.2.3"), ("pypi/tool", "1.2.3")];
        let root = script(&names, &format!("    - {lockfile}\n"));
        std::fs::write(root.path().join(lockfile), bytes).unwrap();
        let output = registries.sbomer("upgrade", root.path(), &["--json"]);
        let of_npm: Vec<_> = statuses(&output).into_iter().take(2).map(|(_, status)| status).collect();
        assert_eq!(of_npm, statuses_of_npm, "{lockfile}");
        let reason = rows(&output)[0]["reason"].as_str().unwrap().to_owned();
        assert!(reason.contains(&format!("may be in {lockfile}, which sbomer cannot read")), "{reason}");
        assert_eq!(output.status.code(), Some(0));
    }
}

#[test]
fn two_references_of_a_name_that_overlap_leave_it() {
    let registries = with_tools(&["tool", "other"]);
    let config = "components:
  a:
    - npm/tool: 'a.txt#/tool (1.2.3)/'
    - npm/tool: 'a.txt#/tool 1.(2.3)/'
    - npm/other: 'a.txt#/other (.*)/'
";
    let root = repository(&[("sbomer.yaml", config), ("a.txt", "tool 1.2.3\nother 1.2.3\n")]);
    let output = registries.sbomer("upgrade", root.path(), &["--json"]);
    let expected = [("npm/tool", "left"), ("npm/other", "upgraded")];
    assert_eq!(statuses(&output), expected.map(|(name, status)| (name.to_owned(), status.to_owned())));
}

#[test]
fn the_same_numbers_with_another_zero_are_the_same_version() {
    let registries = Registries::new();
    registries.npm("tool", "24.4", &[("24.4", Some(9))]);
    let root = script(&[("npm/tool", "24.04")], "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert_eq!(text(&output.stdout), "up to date: npm/tool: 24.04\n");
}

#[test]
fn a_version_written_in_two_ways_is_not_chosen_at_random() {
    let registries = Registries::new();
    let releases =
        [("24.04", Some(99)), ("24.4", Some(99)), ("25.04", Some(50)), ("26.04", Some(9)), ("26.4", Some(9))];
    registries.npm("tool", "26.04", &releases);
    registries.npm("other", "24.4", &[("23.10", Some(99)), ("24.4", Some(99))]);
    for (versions, said) in [
        (
            &["24.04"][..],
            "upgraded to another major: npm/tool: 24.04 -> 25.04 in a.sh:1 (26.4 is written in two ways in its registry)",
        ),
        (&["24.04", "24.4"], "left: npm/tool: 24.04, 24.4: it has the same version written in two ways"),
    ] {
        let versions: Vec<_> = versions.iter().map(|version| ("npm/tool", *version)).collect();
        let root = script(&versions, "");
        for _ in 0..8 {
            let output = registries.sbomer("upgrade", root.path(), &["--dry-run"]);
            assert_eq!(text(&output.stdout), format!("{said}\n"));
        }
    }
    let root = script(&[("npm/other", "24.04"), ("npm/other", "23.10")], "");
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let expected = "left: npm/other: 24.04, 23.10: its places differ, and no source has 24.04 written like that\n";
    assert_eq!(text(&output.stdout), expected);
}

#[test]
fn a_file_that_changes_meanwhile_is_not_written_over() {
    let (root, registries) = runtime();
    let script = root.path().join("tools/setup.sh");
    registries.when_asked(&format!("echo '# mine' >>'{}'", script.display()));
    let names = ["server/Dockerfile", "tools/Dockerfile"];
    let before = files(root.path(), &names);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stderr).contains("setup.sh has changed meanwhile"), "{}", text(&output.stderr));
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(files(root.path(), &names), before);
    assert!(files(root.path(), &["tools/setup.sh"])[0].contains("'1.2.3' # 1.2.3\n# mine\n"));
}

#[test]
fn a_list_of_tags_that_is_not_whole_fails() {
    let (root, registries) = runtime();
    registries.answers(
        "registry-1.docker.io/v2/library/node/tags/list",
        "200 OK\r\nLink: </v2/library/node/tags/list?last=1.10.0&n=100>; rel=\"next\"",
        r#"{"tags": ["1.10.0", "1.10.0-slim"]}"#,
    );
    let output = registries.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stdout).contains("failed: node: "), "{}", text(&output.stdout));
    assert!(text(&output.stdout).contains("not its whole list of tags"));
}

#[test]
fn an_image_whose_next_version_may_not_be_out_is_left() {
    let registries = Registries::new();
    registries.docker("library/ubuntu", &[("26.04", Some(99)), ("26.10", Some(9))]);
    registries.docker("acme/ubuntu", &[("26.04", Some(99)), ("26.10", Some(9))]);
    let config = "components:
  a:
    - ubuntu: Dockerfile#ubuntu
    - system: a.sh#SYSTEM
    - whole: a.sh#WHOLE
    - other: a.sh#OTHER
sources:
  system: docker/ubuntu
  whole: docker/library/ubuntu
  other: docker/acme/ubuntu
";
    let root = repository(&[
        ("sbomer.yaml", config),
        ("Dockerfile", "FROM docker.io/library/ubuntu:26.04\n"),
        ("a.sh", "SYSTEM=26.04\nWHOLE=26.04\nOTHER=26.04\n"),
    ]);
    let output = registries.sbomer("upgrade", root.path(), &["--no-major"]);
    let said = text(&output.stdout);
    for name in ["ubuntu", "system", "whole"] {
        assert!(
            said.contains(&format!("left: {name}: 26.04: Docker Hub has its versions before they are out")),
            "{said}"
        );
    }
    assert!(said.contains("upgraded: other: 26.04 -> 26.10"), "{said}");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn a_package_is_found_in_a_lockfile_whatever_the_form_of_its_name() {
    let registries = Registries::new();
    registries.pypi("acme-tool", &[("1.3.0", Some(9))]);
    registries.cargo("le/af/leaf", &[("1.3.0", Some(9))]);
    let cargo_lock = "version = 4\n\n[[package]]\nname = \"Leaf\"\nversion = \"1.2.3\"\n\
                      source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    for (name, lockfile, text_of_it) in [
        ("pypi/Acme_Tool", "poetry.lock", "[[package]]\nname = \"Acme_Tool\"\n"),
        ("pypi/acme-tool", "poetry.lock", "[[package]]\nname = \"acme.tool\"\n"),
        ("cargo/leaf", "Cargo.lock", cargo_lock),
    ] {
        let root = script(&[(name, "1.2.3")], &format!("    - {lockfile}\n"));
        std::fs::write(root.path().join(lockfile), text_of_it).unwrap();
        let output = registries.sbomer("upgrade", root.path(), &[]);
        assert!(text(&output.stdout).starts_with(&format!("left: {name}: ")), "{}", text(&output.stdout));
    }
}

#[test]
fn flutter_moves_to_a_version_of_its_stable_channel() {
    let registries = Registries::new();
    registries.flutter(&[
        ("stable", ("3.9.0", Some(2))),
        ("beta", ("3.8.0", Some(20))),
        ("stable", ("3.7.0", None)),
        ("stable", ("3.6.1", Some(9))),
        ("stable", ("3.5.0", Some(99))),
    ]);
    let config = "components:\n  app:\n    - flutter: pubspec.yaml#environment.flutter\n    - flutter: a.sh#FLUTTER\n";
    let pubspec = "environment:\n  sdk: ^3.5.0\n  flutter: 3.5.0 # why\n";
    let root = repository(&[("sbomer.yaml", config), ("pubspec.yaml", pubspec), ("a.sh", "FLUTTER=3.5.0\n")]);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.starts_with("upgraded: flutter: 3.5.0 -> 3.6.1 in pubspec.yaml:3, a.sh:1 (3.9.0 is from "), "{said}");
    let expected = [&pubspec.replace("flutter: 3.5.0", "flutter: 3.6.1"), "FLUTTER=3.6.1\n"];
    assert_eq!(files(root.path(), &["pubspec.yaml", "a.sh"]), expected);
}
