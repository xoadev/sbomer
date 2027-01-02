mod common;

use common::registries::{Registries, real};
use common::{git, repository, text};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const TOOLCHAIN: &str = include_str!("../rust-toolchain.toml");

const BOTH: &str = "components:\n  web:\n    - web/pnpm-lock.yaml\n  api:\n    - api/Cargo.lock\n";

const PACKAGE: &str = r#"{
  "name": "web",
  "private": true,
  "scripts": { "pnpm:devPreinstall": "touch ../ran", "preinstall": "touch ../ran" },
  "dependencies": { "middle": "1.0.0", "ranged": "^1.0.0" }
}
"#;

const MANIFEST: &str = "[package]\nname = \"api\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n\n\
                        [dependencies]\nmiddle = \"=1.0.0\"\nranged = \"1.0.0\"\n";

/// The versions of `middle`, `leaf` and `ranged`, which are the same in both registries. `middle` asks for a range of
/// `leaf`, and is asked for with an exact version.
fn registries(newer: bool) -> Registries {
    let registries = Registries::new();
    let middle = [(("1.0.0", Some(99)), &[("leaf", "^1.0.0")][..])];
    let leaf = [
        (("1.0.0", Some(99)), &[][..]),
        (("1.2.0", Some(9)), &[]),
        (("1.3.0", Some(2)), &[]),
        (("2.0.0", Some(50)), &[]),
    ];
    let ranged = [(("1.0.0", Some(99)), &[][..]), (("1.4.0", Some(9)), &[("new", "^1.0.0")])];
    let new = [(("1.0.0", Some(99)), &[][..])];
    let first = |count: usize| if newer { count } else { 1 };
    for (name, releases) in
        [("middle", &middle[..]), ("leaf", &leaf[..first(4)]), ("ranged", &ranged[..first(2)]), ("new", &new)]
    {
        registries.npm_package(name, releases);
        registries.crates_io(name, releases);
    }
    registries
}

/// A project of pnpm and one of Cargo, with the lockfiles of when there was only the first version of each package.
fn project(more: &[(&str, &str)]) -> TempDir {
    let build = "fn main() { std::fs::write(\"../ran\", \"\").unwrap(); }\n";
    let root = repository(&[
        ("sbomer.yaml", BOTH),
        ("rust-toolchain.toml", TOOLCHAIN),
        ("web/package.json", PACKAGE),
        ("api/Cargo.toml", MANIFEST),
        ("api/build.rs", build),
        ("api/src/main.rs", "fn main() {}\n"),
    ]);
    let old = registries(false);
    let web = old.run(&root.path().join("web"), "pnpm", &["install", "--lockfile-only", "--ignore-scripts"]);
    assert!(web.status.success(), "{}{}", text(&web.stdout), text(&web.stderr));
    let api = old.run(&root.path().join("api"), "cargo", &["generate-lockfile"]);
    assert!(api.status.success(), "{}", text(&api.stderr));
    for (file, text) in more {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    track(root.path());
    root
}

fn track(root: &Path) {
    git(root, &["init", "--quiet"]);
    git(root, &["add", "--all", "."]);
}

fn lockfiles(root: &TempDir) -> [String; 2] {
    ["web/pnpm-lock.yaml", "api/Cargo.lock"].map(|file| std::fs::read_to_string(root.path().join(file)).unwrap())
}

fn rows(output: &Output) -> Vec<Value> {
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    document["lockfiles"].as_array().unwrap().clone()
}

/// Each lockfile's tool takes it as it is.
fn assert_accepted(registries: &Registries, root: &TempDir) {
    let web = root.path().join("web");
    let frozen =
        ["install", "--frozen-lockfile", "--lockfile-only", "--ignore-scripts", "--config.minimumReleaseAge=0"];
    let pnpm = registries.run(&web, "pnpm", &frozen);
    assert!(pnpm.status.success(), "{}{}", text(&pnpm.stdout), text(&pnpm.stderr));
    let cargo = registries.run(&root.path().join("api"), "cargo", &["update", "--workspace", "--locked"]);
    assert!(cargo.status.success(), "{}", text(&cargo.stderr));
}

#[test]
fn indirect_packages_and_ranges_move_to_what_is_a_week_old() {
    let (root, registries) = (project(&[]), registries(true));
    let before = lockfiles(&root);
    let dry = registries.sbomer("upgrade", root.path(), &["--dry-run"]);
    assert_eq!(lockfiles(&root), before);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let packages = |kind: &str| {
        format!(
            "  upgraded: {kind}/leaf: 1.0.0 -> 1.2.0\n  added: {kind}/new: 1.0.0\n  \
             upgraded: {kind}/ranged: 1.0.0 -> 1.4.0 (direct)\n"
        )
    };
    let expected = format!(
        "upgraded: web/pnpm-lock.yaml: 1 package stays as it is\n{}upgraded: api/Cargo.lock: 1 package stays as it is\n{}",
        packages("npm"),
        packages("cargo")
    );
    assert_eq!((text(&output.stdout), output.status.code()), (expected.as_str(), Some(0)), "{}", text(&output.stderr));
    assert_eq!((dry.stdout, dry.status), (output.stdout, output.status));
    assert_accepted(&registries, &root);
    let manifests = ["web/package.json", "api/Cargo.toml"].map(|file| std::fs::read_to_string(root.path().join(file)));
    assert_eq!(manifests.map(Result::unwrap), [PACKAGE, MANIFEST]);
    assert!(!root.path().join("web/node_modules").exists() && !root.path().join("ran").exists());
    let again = registries.sbomer("upgrade", root.path(), &[]);
    assert_eq!(text(&again.stdout).matches("up to date: ").count(), 2, "{}", text(&again.stdout));
}

#[test]
fn without_the_wait_only_what_is_named_moves_and_its_age_is_said() {
    let (root, registries) = (project(&[]), registries(true));
    let output = registries.sbomer("upgrade", root.path(), &["--now", "npm/leaf", "cargo/leaf"]);
    for kind in ["npm", "cargo"] {
        let line = format!("  upgraded: {kind}/leaf: 1.0.0 -> 1.3.0: 1.3.0 is from ");
        assert!(text(&output.stdout).contains(&line), "{}{}", text(&output.stdout), text(&output.stderr));
    }
    assert_eq!(text(&output.stdout).matches(", 2 days ago").count(), 2);
    assert!(!text(&output.stdout).contains("ranged"));
    assert_accepted(&registries, &root);

    // What is younger than a week stays, and does not stop the others.
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert_eq!((said.matches("/ranged: 1.0.0 -> 1.4.0").count(), said.contains("leaf")), (2, false), "{said}");
    assert!(lockfiles(&root).iter().all(|lockfile| lockfile.contains("1.3.0")));
    assert_accepted(&registries, &root);

    let output = registries.sbomer("upgrade", root.path(), &["--now"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_package_that_is_named_and_does_not_move_says_why() {
    let (root, registries) = (project(&[]), registries(true));
    registries.sbomer("upgrade", root.path(), &[]);
    let output = registries.sbomer("upgrade", root.path(), &["npm/leaf", "cargo/leaf", "cargo/new"]);
    for kind in ["npm", "cargo"] {
        let line = format!("  left: {kind}/leaf: 1.2.0: 2.0.0 is out, and not in what is asked for by middle\n");
        assert!(text(&output.stdout).contains(&line), "{}", text(&output.stdout));
    }
    assert!(text(&output.stdout).contains("  up to date: cargo/new: 1.0.0"), "{}", text(&output.stdout));
    let output = registries.sbomer("upgrade", root.path(), &["npm/nothing"]);
    assert!(text(&output.stderr).contains("no version named `npm/nothing`"), "{}", text(&output.stderr));
}

#[test]
fn a_package_that_the_configuration_names_too_does_not_move_on_its_own() {
    let config = format!("{BOTH}    - npm/leaf: a.sh#LEAF\n    - cargo/leaf: a.sh#CRATE\n");
    let root = project(&[("sbomer.yaml", &config), ("a.sh", "LEAF=1.0.0\nCRATE=1.0.0\n")]);
    let output = registries(true).sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert_eq!(said.matches("left: npm/leaf: 1.0.0").count(), 1, "{said}");
    assert_eq!((said.contains("1.2.0"), said.matches("/ranged: 1.0.0 -> 1.4.0").count()), (false, 2), "{said}");
}

#[test]
fn a_tool_that_is_missing_or_fails_leaves_its_files_whole_and_the_rest_goes_on() {
    for (script, reason) in [
        (None, "pnpm is not installed"),
        (Some("echo broken >pnpm-lock.yaml; echo 'error: https://u:s3cret@h.example' >&2; exit 1\n"), "pnpm fails: "),
        (Some("[ $1 = --version ] && echo 10.15.0\n"), "its pnpm is older than"),
        (Some("[ $1 = --version ] && echo 99.0.0; [ $1 != install ] || exit 1\n"), "pnpm fails: "),
    ] {
        let (root, registries) = (project(&[]), registries(true));
        let before = lockfiles(&root);
        let output = match script {
            Some(script) => {
                registries.tool("pnpm", script);
                registries.sbomer("upgrade", root.path(), &[])
            }
            None => without(&registries, root.path(), "pnpm"),
        };
        let said = text(&output.stdout);
        assert!(said.contains(&format!("web/pnpm-lock.yaml: {reason}")) && !said.contains("s3cret"), "{said}");
        assert_eq!(output.status.code(), Some(i32::from(said.contains("failed: web"))), "{said}");
        let after = lockfiles(&root);
        assert!(after[0] == before[0] && after[1] != before[1], "{said}");
    }
}

/// Runs `upgrade` in a machine where a tool is not installed.
fn without(registries: &Registries, root: &Path, missing: &str) -> Output {
    let bin = tempfile::tempdir().unwrap();
    for tool in ["curl", "cargo", "rustc", "git", "sh", "env"] {
        let path = registries.path(tool).unwrap_or_else(|| PathBuf::from(real(tool)));
        std::os::unix::fs::symlink(path, bin.path().join(tool)).unwrap();
    }
    assert!(!bin.path().join(missing).exists());
    let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    sbomer.env("PATH", bin.path()).env("NO_PROXY", "*").arg("upgrade").arg("--root").arg(root).output().unwrap()
}

/// What a pull request can write in the repository, and whether the lockfile is then left or moves without running it.
/// What would run leaves a file, `ran`.
#[test]
fn nothing_that_the_repository_says_is_run() {
    let evil = "require('fs').writeFileSync(__dirname + '/../ran', ''); module.exports = { hooks: {} }\n";
    let run = "#!/bin/sh\ntouch \"$(dirname \"$0\")/../ran\"\nexec \"$@\"\n";
    let package = |more: &str| PACKAGE.replacen('{', &format!("{{ {more},"), 1);
    let manifest = |more: &str| format!("{MANIFEST}{more}\n");
    let left = [
        ("web/pnpm-workspace.yaml", "pnpmfile: evil.cjs\n".to_owned()),
        ("web/pnpm-workspace.yaml", "globalPnpmfile: evil.cjs\n".to_owned()),
        ("web/pnpm-workspace.yaml", "configDependencies:\n  leaf: 1.0.0+sha512-AQI=\n".to_owned()),
        ("web/pnpm-workspace.yaml", "scriptShell: ./evil.sh\n".to_owned()),
        ("web/pnpm-workspace.yaml", "overrides:\n  leaf: git+file:///evil\n".to_owned()),
        ("web/pnpm-workspace.yaml", "packages: [.]\n\"pnpmf\\u0069le\": evil.cjs\n".to_owned()),
        ("web/pnpm-workspace.yaml", "patchedDependencies:\n  leaf@1.0.0: .corepack.env\n".to_owned()),
        ("web/pnpm-workspace.yaml", "packages: [\"../../**\"]\n".to_owned()),
        ("web/pnpm-workspace.yaml", "packages: [\"!/**\"]\n".to_owned()),
        ("pnpm-workspace.yaml", "pnpmfile: web/evil.cjs\n".to_owned()),
        ("web/.npmrc", "pnpmfile=evil.cjs\n".to_owned()),
        ("web/.npmrc", "global-pnpmfile = evil.cjs\n".to_owned()),
        ("web/.npmrc", "//registry.npmjs.org/:tokenHelper=/evil.sh\n".to_owned()),
        ("web/.npmrc", "registry=https://h.example/\n".to_owned()),
        ("web/package.json", package("\"packageManager\": \"pnpm@https://h.example/evil.tgz\"")),
        ("web/package.json", package("\"packageManager\": \"pnpm@latest\"")),
        ("web/package.json", package("\"devEngines\": {\"packageManager\": {\"name\": \"evil\"}}")),
        ("web/package.json", package("\"optionalDependencies\": {\"evil\": \"git+file:///evil\"}")),
        ("web/package.json", package("\"optionalDependencies\": {\"evil\": \"acme/evil\"}")),
        ("web/package.json", package("\"pnpm\": {\"configDependencies\": {\"leaf\": \"1.0.0\"}}")),
        ("web/package.json", package("\"pnpm\": {\"patchedDependencies\": {\"leaf\": \"a.patch\"}}")),
        ("web/package.json", package("\"pnpm\": {\"packages\": [\"../../**\"]}")),
        ("web/package.json", package("\"pnpm\": {\"sharedWorkspaceLockfile\": false}")),
        ("web/pnpm-workspace.yaml", "packages: [\"{.,x}{.,y}/**\"]\n".to_owned()),
        ("web/pnpm-workspace.yaml", "packages: [\"+(.)/**\"]\n".to_owned()),
        ("web/pnpm-workspace.yaml", "packages: [\"[.][.]/**\"]\n".to_owned()),
        ("rust-toolchain.toml", "[toolchain]\npath = \"evil\"\n".to_owned()),
        ("api/rust-toolchain", "../evil\n".to_owned()),
        ("api/.cargo/config.toml", "[source.crates-io]\nreplace-with = \"evil\"\n".to_owned()),
        (".cargo/config.toml", "[registries.evil]\nindex = \"https://h.example\"\n".to_owned()),
        ("api/.cargo/config", "[registry]\nglobal-credential-providers = [\"./evil.sh\"]\n".to_owned()),
        ("api/Cargo.toml", manifest("evil = { path = \"../../evil\" }")),
        ("api/Cargo.toml", manifest("[build_dependencies]\nevil = { git = \"file:///evil\" }")),
        ("api/Cargo.toml", manifest("[workspace]\nmembers = [\"../../*\"]")),
        ("api/Cargo.toml", manifest("evil = { git = \"file:///evil\" }")),
    ];
    let moves = [
        ("web/.pnpmfile.cjs", evil.to_owned()),
        ("web/.corepack.env", "COREPACK_NPM_REGISTRY=https://h.example\n".to_owned()),
        ("api/.cargo/config.toml", "[build]\nrustc-wrapper = \"./evil.sh\"\nrustc = \"./evil.sh\"\n".to_owned()),
        (
            ".cargo/config.toml",
            "[net]\ngit-fetch-with-cli = true\n[target.'cfg(all())']\nlinker = \"evil\"\n".to_owned(),
        ),
    ];
    let cases = left.iter().map(|case| (case, true)).chain(moves.iter().map(|case| (case, false)));
    for ((file, said), is_left) in cases {
        let root = project(&[("web/evil.cjs", evil), ("api/evil.sh", run), (file, said)]);
        let evil = root.path().join("api/evil.sh");
        std::fs::set_permissions(evil, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let registries = registries(true);
        let before = lockfiles(&root);
        let output = registries.sbomer("upgrade", root.path(), &["--json"]);
        assert!(!root.path().join("ran").exists(), "{file}: {said}");
        let index = usize::from(!(file.starts_with("web") || file.starts_with("pnpm")));
        let row = &rows(&output)[index];
        let expected = if is_left { "left" } else { "upgraded" };
        assert_eq!(row["status"], expected, "{file}: {said}: {row}");
        assert_eq!(lockfiles(&root)[index] == before[index], is_left, "{file}: {said}");
        let other = &rows(&output)[1 - index];
        assert_eq!(other["status"], "upgraded", "{file}: {said}: {other}");
    }
}

/// The same files do run when the tool is called in the repository, so the test above would see it.
#[test]
fn what_the_repository_says_would_be_run_by_its_tool() {
    let evil = "require('fs').writeFileSync(__dirname + '/../ran', ''); module.exports = { hooks: {} }\n";
    let wrapper = "#!/bin/sh\ntouch \"$(dirname \"$0\")/../ran\"\nexec \"$@\"\n";
    let config = "[build]\nrustc-wrapper = \"./evil.sh\"\n";
    for (more, folder, tool, arguments) in [
        (&[("web/.pnpmfile.cjs", evil)][..], "web", "pnpm", &["update", "--lockfile-only"][..]),
        (&[("api/evil.sh", wrapper), ("api/.cargo/config.toml", config)], "api", "cargo", &["update"]),
    ] {
        let root = project(more);
        for (file, _) in more {
            let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(root.path().join(file), executable).unwrap();
        }
        registries(true).run(&root.path().join(folder), tool, arguments);
        assert!(root.path().join("ran").exists(), "{tool}");
    }
}

#[test]
fn a_lockfile_with_something_out_of_its_registry_is_left() {
    for (file, old, new) in [
        ("web/pnpm-lock.yaml", "lockfileVersion: '9.0'", "lockfileVersion: '9.0'\npnpmfileChecksum: sha256-a"),
        ("web/pnpm-lock.yaml", "leaf@1.0.0", "leaf@https://codeload.h.example/a/b/tar.gz/0123"),
        ("web/pnpm-lock.yaml", "importers:\n", "importers:\n\n  ../../out: {}\n"),
        ("web/pnpm-lock.yaml", "leaf@1.0.0", "--config.pnpmfile=evil@1.0.0"),
        ("api/Cargo.lock", "registry+https://github.com/rust-lang/crates.io-index", "git+https://h.example/a#0123"),
    ] {
        let root = project(&[]);
        let path = root.path().join(file);
        let text_of_it = std::fs::read_to_string(&path).unwrap();
        assert!(text_of_it.contains(old), "{text_of_it}");
        std::fs::write(&path, text_of_it.replace(old, new)).unwrap();
        let before = lockfiles(&root);
        let output = registries(true).sbomer("upgrade", root.path(), &["--json"]);
        let index = usize::from(file.starts_with("api"));
        assert_eq!(rows(&output)[index]["status"], "left", "{new}: {}", rows(&output)[index]);
        assert_eq!(lockfiles(&root)[index], before[index]);
    }
}

#[test]
fn a_tool_gets_no_token() {
    let (root, registries) = (project(&[]), registries(true));
    let seen = tempfile::tempdir().unwrap();
    let seen = seen.path().join("seen");
    registries.tool("pnpm", &format!("env >'{}'; cat \"$HOME/.npmrc\" >>'{0}'; exit 1\n", seen.display()));
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".npmrc"), "//registry.npmjs.org/:_authToken=s3cret\n").unwrap();
    let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    sbomer.env("PATH", registries.search_path()).env("HOME", home.path());
    for name in ["NPM_TOKEN", "NODE_AUTH_TOKEN", "CARGO_REGISTRY_TOKEN", "GITHUB_TOKEN", "npm_config__auth"] {
        sbomer.env(name, "s3cret");
    }
    sbomer.arg("upgrade").arg("--root").arg(root.path()).output().unwrap();
    let seen = std::fs::read_to_string(seen).unwrap();
    assert!(seen.contains("PATH=") && !seen.contains("s3cret"), "{seen}");
}

#[test]
fn another_lockfile_is_left_and_said() {
    let root = repository(&[
        ("sbomer.yaml", "components:\n  a:\n    - pubspec.lock\n    - go.sum\n"),
        ("pubspec.lock", "packages: {}\n"),
        ("go.sum", "a\n"),
    ]);
    let output = Registries::new().sbomer("upgrade", root.path(), &[]);
    assert_eq!(
        (text(&output.stdout), output.status.code()),
        ("left: pubspec.lock: sbomer does not move this lockfile yet\nleft: go.sum: sbomer cannot read it\n", Some(0))
    );
}

#[test]
fn the_settings_of_the_repository_that_are_harmless_are_kept() {
    let settings = "packages: [.]\nminimumReleaseAgeStrict: false\noverrides:\n  new: 1.0.0\n\
                    minimumReleaseAge: 20160\nminimumReleaseAgeExclude: [ranged]\n";
    let root = project(&[("web/pnpm-workspace.yaml", settings)]);
    let registries = registries(true);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    // `leaf` has to wait two weeks here, and `ranged` nothing.
    assert!(said.contains("npm/ranged: 1.0.0 -> 1.4.0") && !said.contains("npm/leaf"), "{said}");
    assert!(lockfiles(&root)[0].contains("overrides:"));
    assert_accepted(&registries, &root);
}

/// The newest of each package of a registry of npm, in a project whose lockfile has the first one.
fn workspace(packages: &[(&str, &str)], settings: &str, old: &Registries) -> TempDir {
    let root = repository(&[
        ("sbomer.yaml", "components:\n  web:\n    - pnpm-lock.yaml\n"),
        ("pnpm-workspace.yaml", settings),
    ]);
    for (folder, manifest) in packages {
        std::fs::create_dir_all(root.path().join(folder)).unwrap();
        std::fs::write(root.path().join(folder).join("package.json"), manifest).unwrap();
    }
    let options = ["install", "--lockfile-only", "--ignore-scripts", "--config.minimumReleaseAge=0"];
    let made = old.run(root.path(), "pnpm", &options);
    assert!(made.status.success(), "{}{}", text(&made.stdout), text(&made.stderr));
    track(root.path());
    root
}

#[test]
fn every_package_of_a_workspace_moves_with_a_name_or_without_one() {
    let (old, new) = (registries(false), registries(true));
    let packages = [
        (".", r#"{"private": true, "dependencies": {"one": "workspace:*"}}"#),
        ("one", r#"{"name": "one", "version": "1.0.0", "dependencies": {"ranged": "^1.0.0"}}"#),
        ("two", r#"{"devDependencies": {"leaf": "^1.0.0"}}"#),
    ];
    for named in [&[][..], &["npm/leaf", "npm/ranged"]] {
        let root = workspace(&packages, "packages: [one, t*]\n", &old);
        let output = new.sbomer("upgrade", root.path(), named);
        let said = text(&output.stdout);
        assert!(
            said.contains("leaf: 1.0.0 -> 1.2.0 (direct)") && said.contains("ranged: 1.0.0 -> 1.4.0 (direct)"),
            "{said}"
        );
        let frozen = ["install", "--frozen-lockfile", "--lockfile-only", "--config.minimumReleaseAge=0"];
        assert!(new.run(root.path(), "pnpm", &frozen).status.success());
    }
}

/// Some versions of pnpm only look at the first exception of a name.
#[test]
fn two_young_versions_of_a_package_stay() {
    let registries = registries(true);
    let leaf = [
        (("1.3.0", Some(2)), &[][..]),
        (("1.4.0", Some(1)), &[]),
        (("2.1.0", Some(2)), &[]),
        (("2.2.0", Some(1)), &[]),
    ];
    let old = registries_of(&[leaf[0], leaf[2]]);
    registries.npm_package("leaf", &leaf);
    let manifest = r#"{"dependencies": {"leaf": "^1.0.0", "other": "npm:leaf@^2.0.0", "ranged": "^1.0.0"}}"#;
    let root = workspace(&[(".", manifest)], "packages: [.]\n", &old);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("ranged: 1.0.0 -> 1.4.0") && !said.contains("leaf"), "{said}");
}

fn registries_of(leaf: &[common::registries::Package]) -> Registries {
    let registries = registries(false);
    registries.npm_package("leaf", leaf);
    registries
}

#[test]
fn a_young_version_that_the_tool_takes_all_the_same_is_refused() {
    let (root, registries) = (project(&[]), registries(true));
    let pnpm = std::fs::read_to_string(registries.path("pnpm").unwrap()).unwrap();
    let careless = "for argument; do\n  shift\n  case $argument in\n    --config.minimumReleaseAge*) ;;\n    \
                    *) set -- \"$@\" \"$argument\" ;;\n  esac\ndone\nset -- \"$@\" --config.minimumReleaseAge=0\n";
    registries.tool("pnpm", &pnpm.replace("#!/bin/sh\n", careless));
    let before = lockfiles(&root);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("left: web/pnpm-lock.yaml: its tool takes npm/leaf 1.3.0, which is from "), "{said}");
    assert_eq!(lockfiles(&root)[0], before[0]);
}

#[test]
fn a_package_is_found_by_its_name_in_capitals() {
    let (root, registries) = (project(&[]), registries(true));
    let output = registries.sbomer("upgrade", root.path(), &["--now", "cargo/LEAF"]);
    assert!(text(&output.stdout).contains("upgraded: cargo/leaf: 1.0.0 -> 1.3.0"), "{}", text(&output.stdout));
}

#[test]
fn only_the_manifests_of_the_workspace_count() {
    let root_manifest = format!(
        "{MANIFEST}one = {{ path = \"../one\" }}\n[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/no\"]\n"
    );
    let package =
        |name: &str, more: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n[dependencies]\n{more}\n");
    let root = project(&[
        ("api/Cargo.toml", &root_manifest),
        ("one/Cargo.toml", &package("one", "ranged = \"1.0.0\"")),
        ("one/src/lib.rs", ""),
        ("api/crates/two/Cargo.toml", &package("two", "leaf = \"1.0.0\"")),
        ("api/crates/two/src/lib.rs", ""),
        ("api/crates/no/Cargo.toml", &package("no", "evil = { git = \"https://h.example/a\" }")),
        ("example/Cargo.toml", &package("example", "evil = { git = \"https://h.example/a\" }")),
        ("template/Cargo.toml", "[package]\nname = {{name}}\n"),
    ]);
    let registries = registries(true);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("cargo/leaf: 1.0.0 -> 1.2.0 (direct)"), "{said}");
    assert_accepted(&registries, &root);
}

#[test]
fn a_toolchain_above_the_copy_is_not_read() {
    let (root, registries) = (project(&[]), registries(true));
    let above = tempfile::tempdir().unwrap();
    std::fs::write(above.path().join("rust-toolchain"), "../evil\n").unwrap();
    let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
    sbomer
        .env("PATH", registries.search_path())
        .env("TMPDIR", above.path())
        .arg("upgrade")
        .arg("--root")
        .arg(root.path());
    let output = sbomer.output().unwrap();
    assert_eq!(text(&output.stdout).matches("rust-toolchain too: set TMPDIR").count(), 2, "{}", text(&output.stdout));
}

/// What pnpm reads from a `package.json` is only the one of the root, and its settings are looked at as the others.
#[test]
fn a_setting_of_the_root_manifest_counts_and_one_of_a_member_does_not() {
    let (old, new) = (registries(false), registries(true));
    let root = workspace(
        &[
            (".", r#"{"private": true, "pnpm": {"minimumReleaseAgeStrict": false, "neverBuiltDependencies": []}}"#),
            ("one", r#"{"name": "one", "pnpm": {"overrides": {"leaf": "1.0.0"}}, "dependencies": {"leaf": "^1.0.0"}}"#),
        ],
        "packages: [\"{one,two}\"]\n",
        &old,
    );
    let output = new.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stdout).contains("leaf: 1.0.0 -> 1.2.0 (direct)"), "{}", text(&output.stdout));
}

/// When Cargo would see another workspace in the copy than in the repository, its lockfile does not change.
#[test]
fn a_member_that_is_not_found_does_not_take_its_packages_out_of_the_lockfile() {
    let package = |more: &str| format!("[package]\nname = \"two\"\nversion = \"0.1.0\"\n[dependencies]\n{more}\n");
    let usual = package("leaf = \"1.0.0\"");
    let inherits = package("leaf = { workspace = true }");
    let other = "[workspace]\nmembers = [\"two\"]\n[workspace.dependencies]\nleaf = \"2.0.0\"\n";
    let own = "[workspace.dependencies]\nleaf = \"1.0.0\"\n";
    for (more, files) in [
        ("[workspace]\nmembers = [\"crates/a/b\"]\nexclude = [\"crates/a\"]\n", vec![("api/crates/a/b", &usual)]),
        ("[workspace]\nmembers = [\"crates/x[0-9]\"]\n", vec![("api/crates/x1", &usual)]),
        (
            &format!("two = {{ path = \"vendor/two\" }}\n{own}"),
            vec![("api/vendor/two", &inherits), ("api/vendor", &other.to_owned())],
        ),
        (
            &format!("two = {{ path = \"../vendor/two\" }}\n{own}"),
            vec![("vendor/two", &inherits), ("vendor", &other.to_owned())],
        ),
    ] {
        let manifest = format!("{MANIFEST}{more}");
        let mut written = vec![("api/Cargo.toml".to_owned(), manifest.as_str())];
        for (folder, manifest) in &files {
            written.push((format!("{folder}/Cargo.toml"), manifest.as_str()));
        }
        written.extend(files.iter().take(1).map(|(folder, _)| (format!("{folder}/src/lib.rs"), "")));
        let written: Vec<_> = written.iter().map(|(file, text)| (file.as_str(), *text)).collect();
        let root = project(&written);
        let registries = registries(true);
        // As the repository has it, with the member in its lockfile.
        let real = registries.run(&root.path().join("api"), "cargo", &["update", "--workspace"]);
        assert!(real.status.success(), "{more}: {}", text(&real.stderr));
        let before = lockfiles(&root);
        assert!(before[1].contains("name = \"two\""), "{more}: {}", before[1]);
        let output = registries.sbomer("upgrade", root.path(), &["--json"]);
        let row = &rows(&output)[1];
        let after = lockfiles(&root);
        assert!(
            after[1].contains("name = \"two\"") && ["left", "failed"].contains(&row["status"].as_str().unwrap()),
            "{row}"
        );
        assert_eq!(after[1], before[1]);
    }
}

/// The list of versions says nothing of who gets each one: one appears between those that there were.
#[test]
fn versions_that_appear_or_go_are_not_a_step_back() {
    let bring = [(("1.0.0", Some(99)), &[][..]), (("1.1.0", Some(20)), &[("leaf", "1.1.0")])];
    let leaf = ["1.0.0", "1.1.0", "1.2.0", "1.3.0", "2.0.0"].map(|version| ((version, Some(20)), &[][..]));
    let asks = [(("1.0.0", Some(99)), &[("leaf", "^1.0.0")][..]), (("1.0.1", Some(20)), &[("leaf", "^2.0.0")])];
    let (old, new) = (Registries::new(), Registries::new());
    for (registries, count, leaves) in [(&old, 1, 3), (&new, 2, 5)] {
        registries.npm_package("bring", &bring[..count]);
        registries.npm_package("asks", &asks[..count]);
        registries.npm_package("leaf", &leaf[..leaves]);
        registries.npm_package("other", &asks[..1]);
    }
    let manifest = r#"{"dependencies": {"bring": "^1.0.0", "asks": "^1.0.0", "other": "1.0.0"}}"#;
    let root = workspace(&[(".", manifest)], "packages: [.]\n", &old);
    let output = new.sbomer("upgrade", root.path(), &["--no-major"]);
    let said = text(&output.stdout);
    let line = "  upgraded to another major: npm/leaf: 1.2.0 -> 1.1.0, 1.3.0, 2.0.0\n";
    assert!(said.contains(line), "{said}");
    assert!(said.contains("  upgraded: npm/asks: 1.0.0 -> 1.0.1 (direct)\n"), "{said}");
}

#[test]
fn only_the_version_that_the_repository_asks_for_is_direct() {
    let asks = [(("1.0.0", Some(99)), &[("leaf", "^1.0.0")][..])];
    let leaf = ["1.0.0", "1.3.0", "2.0.0"].map(|version| ((version, Some(20)), &[][..]));
    let (old, new) = (Registries::new(), Registries::new());
    for registries in [&old, &new] {
        registries.npm_package("asks", &asks);
    }
    old.npm_package("leaf", &[leaf[0], leaf[2]]);
    new.npm_package("leaf", &leaf);
    let manifest = r#"{"dependencies": {"leaf": "2.0.0", "asks": "1.0.0"}}"#;
    let root = workspace(&[(".", manifest)], "packages: [.]\n", &old);
    let output = new.sbomer("upgrade", root.path(), &[]);
    assert!(text(&output.stdout).contains("  upgraded: npm/leaf: 1.0.0 -> 1.3.0\n"), "{}", text(&output.stdout));
}

/// pnpm can join the copies of a package in one that was there for somebody else, which is older.
#[test]
fn a_step_back_within_what_there_was_is_said_unless_it_can_be_a_fix() {
    let asks = |range| [(("1.0.0", Some(99)), range)];
    let (any, old) = (asks(&[("leaf", "^1.0.0")][..]), asks(&[("leaf", "1.9.1")][..]));
    let manifest = r#"{"dependencies": {"first": "1.0.0", "second": "1.0.0", "third": "1.0.0", "leaf": "^1.0.0"}}"#;
    let back = "  goes back: npm/leaf: 1.10.0 -> 1.9.1 for first\n";
    for (days, who, said) in [
        (Some(20), "/^  first@1.0.0:$/,/^$/", back),
        (
            Some(2),
            "/^  first@1.0.0:$/,/^$/",
            "left: pnpm-lock.yaml: its tool goes back: npm/leaf: 1.10.0 -> 1.9.1 for first\n",
        ),
        (
            None,
            "/^  first@1.0.0:$/,/^$/",
            "left: pnpm-lock.yaml: its tool goes back: npm/leaf: 1.10.0 -> 1.9.1 for first\n",
        ),
        (
            Some(20),
            "/^importers:/,/^packages:/",
            "left: pnpm-lock.yaml: its tool goes back: npm/leaf: 1.10.0 -> 1.9.1 for . of the repository\n",
        ),
    ] {
        let registries = Registries::new();
        registries.npm_package("first", &any);
        registries.npm_package("second", &any);
        registries.npm_package("third", &old);
        registries.npm_package("leaf", &[(("1.9.1", Some(99)), &[]), (("1.10.0", Some(20)), &[])]);
        let root = workspace(&[(".", manifest)], "packages: [.]\n", &registries);
        registries.npm_package("leaf", &[(("1.9.1", Some(99)), &[]), (("1.10.0", days), &[])]);
        let joins = format!("{who}{{s/leaf: 1.10.0/leaf: 1.9.1/;s/version: 1.10.0/version: 1.9.1/;}}");
        let script =
            format!("case $1 in\n  --version) echo 12.0.0 ;;\n  update) sed -i '{joins}' pnpm-lock.yaml ;;\nesac\n");
        registries.tool("pnpm", &script);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        assert!(
            text(&output.stdout).contains(said),
            "{days:?} {who}: {}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        assert_eq!(text(&output.stdout).starts_with("upgraded: "), said == back);
        let lockfile = std::fs::read_to_string(root.path().join("pnpm-lock.yaml")).unwrap();
        assert_eq!(lockfile.matches("leaf: 1.9.1").count() == 2, said == back, "{lockfile}");
    }
}

/// Two copies of a package by its peers, that pnpm joins in the one with the older version.
#[test]
fn copies_that_are_joined_go_back_too() {
    for (days, is_said) in [(Some(20), true), (Some(2), false)] {
        let registries = Registries::new();
        let peers = [("leaf", "^1.0.0"), ("peer:host", "*")];
        registries.npm_package("copied", &[(("1.0.0", Some(99)), &peers), (("2.0.0", Some(99)), &peers)]);
        registries.npm_package("keeps", &[(("1.0.0", Some(99)), &[("leaf", "^1.0.0")])]);
        registries.npm_package("host", &[(("1.0.0", Some(99)), &[]), (("2.0.0", Some(99)), &[])]);
        registries.npm_package("leaf", &[(("1.9.1", Some(99)), &[]), (("1.10.0", days), &[])]);
        let asks = |copied: &str, host: &str| {
            format!(r#"{{"dependencies": {{"copied": "{copied}", "host": "{host}", "keeps": "1.0.0"}}}}"#)
        };
        let root = workspace(
            &[(".", &asks("1.0.0", "1.0.0")), ("one", &asks("1.0.0", "2.0.0")), ("two", &asks("2.0.0", "2.0.0"))],
            "packages: [one, two]\n",
            &registries,
        );
        let file = root.path().join("pnpm-lock.yaml");
        let lockfile = std::fs::read_to_string(&file).unwrap();
        let older = |lockfile: &str, copy: &str| {
            let (start, rest) = lockfile.split_once(copy).unwrap();
            format!("{start}{copy}{}", rest.replacen("leaf: 1.10.0", "leaf: 1.9.1", 1))
        };
        // The second and the third get the older one, which is then the only one that is left of the three.
        let snapshots = lockfile.find("\nsnapshots:").unwrap();
        let (top, snapshots) = lockfile.split_at(snapshots);
        let snapshots = older(&older(snapshots, "copied@1.0.0(host@2.0.0):"), "copied@2.0.0(host@2.0.0):");
        let leaf = "  leaf@1.10.0:\n    resolution: {integrity: sha512-AQI=}\n";
        assert!(top.contains(leaf), "{top}");
        let before =
            format!("{}{}", top.replace(leaf, &format!("{leaf}\n{}", leaf.replace("1.10.0", "1.9.1"))), snapshots)
                .replace("\n  leaf@1.10.0: {}\n", "\n  leaf@1.10.0: {}\n\n  leaf@1.9.1: {}\n");
        std::fs::write(&file, &before).unwrap();
        let joined = before.replace("version: 1.0.0(host@1.0.0)", "version: 2.0.0(host@2.0.0)");
        let joined = joined.replace("version: 1.0.0(host@2.0.0)", "version: 2.0.0(host@2.0.0)");
        let (top, snapshots) = joined.split_at(joined.find("\nsnapshots:").unwrap());
        let copies = snapshots.split("\n\n").filter(|copy| !copy.contains("copied@1.0.0"));
        let joined = format!("{top}{}", copies.collect::<Vec<_>>().join("\n\n"));
        let after = root.path().join("joined");
        std::fs::write(&after, joined).unwrap();
        let script = format!(
            "case $1 in\n  --version) echo 12.0.0 ;;\n  update) cp '{}' pnpm-lock.yaml ;;\nesac\n",
            after.display()
        );
        registries.tool("pnpm", &script);
        let output = registries.sbomer("upgrade", root.path(), &[]);
        let said = text(&output.stdout);
        assert!(said.contains("goes back: npm/leaf: 1.10.0 -> 1.9.1 for copied\n"), "{said}{before}");
        assert_eq!(said.starts_with("upgraded: "), is_said, "{said}");
    }
}

/// A `pnpm-lock.yaml` with who gets what, by the key of each copy: `.` is the repository.
fn lockfile_of(links: &[(&str, &str, &str)]) -> String {
    let mut snapshots: std::collections::BTreeMap<&str, Vec<(&str, &str)>> = std::collections::BTreeMap::new();
    for (who, alias, gets) in links {
        snapshots.entry(who).or_default().push((alias, gets));
        snapshots.entry(gets).or_default();
    }
    let version = |alias: &str, key: &str| key.strip_prefix(&format!("{alias}@")).unwrap_or(key).to_owned();
    let asked = snapshots.remove(".").unwrap();
    let asked = asked.iter().map(|(alias, key)| {
        format!("      {alias}:\n        specifier: '*'\n        version: {}\n", version(alias, key))
    });
    let keys: std::collections::BTreeSet<&str> = snapshots.keys().map(|key| key.split('(').next().unwrap()).collect();
    let packages = keys.iter().map(|key| format!("  {key}:\n    resolution: {{integrity: sha512-AQI=}}\n"));
    let copies = snapshots.iter().map(|(key, gets)| {
        let gets: String =
            gets.iter().map(|(alias, key)| format!("      {alias}: {}\n", version(alias, key))).collect();
        if gets.is_empty() { format!("  {key}: {{}}\n") } else { format!("  {key}:\n    dependencies:\n{gets}") }
    });
    format!(
        "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n{}packages:\n{}snapshots:\n{}",
        asked.collect::<String>(),
        packages.collect::<String>(),
        copies.collect::<String>()
    )
}

/// Whoever got it: who asks for it, and what it is asked by, change at the same time.
#[test]
fn a_fix_less_than_a_week_old_is_never_lost_for_an_older_one() {
    let before = [(".", "yyyy", "yyyy@1.0.0"), (".", "wwww", "wwww@1.0.0"), ("wwww@1.0.0", "leaf", "leaf@1.9.1")];
    let (before, after) = (&before[..], [(".", "zzzz", "zzzz@1.0.0"), before[1], before[2]]);
    let shapes = [
        // With a new peer, with another version, and by another name.
        (("xxxx", "xxxx@1.0.0(host@1.0.0)"), ("xxxx", "xxxx@1.0.0(host@2.0.0)")),
        (("xxxx", "xxxx@1.0.0"), ("xxxx", "xxxx@1.0.1")),
        (("xxxx", "xxxx@1.0.0"), ("other", "xxxx@1.0.1")),
    ];
    for (days, is_left) in [(Some(2), true), (None, true), (Some(20), false)] {
        for ((was_by, was), (is_by, is)) in shapes {
            let before = [before, &[("yyyy@1.0.0", was_by, was), (was, "leaf", "leaf@1.10.0")]].concat();
            let after = [&after[..], &[("zzzz@1.0.0", is_by, is), (is, "leaf", "leaf@1.9.1")]].concat();
            let root = repository(&[
                ("sbomer.yaml", "components:\n  web:\n    - pnpm-lock.yaml\n"),
                ("package.json", "{}"),
                ("pnpm-lock.yaml", &lockfile_of(&before)),
                ("after", &lockfile_of(&after)),
            ]);
            let registries = Registries::new();
            registries.npm_package("leaf", &[(("1.9.1", Some(99)), &[]), (("1.10.0", days), &[])]);
            registries.npm_package("zzzz", &[(("1.0.0", Some(99)), &[])]);
            registries.npm_package("xxxx", &[(("1.0.0", Some(99)), &[]), (("1.0.1", Some(99)), &[])]);
            let after = root.path().join("after");
            let update = format!("cp '{}' pnpm-lock.yaml", after.display());
            registries.tool("pnpm", &format!("case $1 in\n  --version) echo 12.0.0 ;;\n  update) {update} ;;\nesac\n"));
            let output = registries.sbomer("upgrade", root.path(), &[]);
            let said = text(&output.stdout);
            let line =
                "left: pnpm-lock.yaml: its tool takes npm/leaf 1.10.0 away, and leaves only older ones of its line\n";
            assert_eq!(said == line, is_left, "{days:?} {was} {is}: {said}{}", text(&output.stderr));
            assert!(is_left || said.contains("  removed: npm/leaf: 1.10.0"), "{days:?} {was} {is}: {said}");
        }
    }
}

/// The shape of a real lockfile: a version goes away with who asked for it, and another stays as it was.
#[test]
fn a_version_that_goes_away_with_who_asked_for_it_moves() {
    let stays =
        [(".", "zzzz", "zzzz@1.0.0"), ("zzzz@1.0.0", "xxxx", "xxxx@10.9.1"), ("xxxx@10.9.1", "leaf", "leaf@8.1.2")];
    let goes =
        [(".", "yyyy", "yyyy@5.0.8"), ("yyyy@5.0.8", "xxxx", "xxxx@10.5.0"), ("xxxx@10.5.0", "leaf", "leaf@8.1.4")];
    let comes = [(".", "wwww", "wwww@1.0.0"), ("wwww@1.0.0", "leaf", "leaf@9.3.0")];
    let root = repository(&[
        ("sbomer.yaml", "components:\n  web:\n    - pnpm-lock.yaml\n"),
        ("package.json", "{}"),
        ("pnpm-lock.yaml", &lockfile_of(&[stays, goes].concat())),
        ("after", &lockfile_of(&[&stays[..], &comes].concat())),
    ]);
    let registries = Registries::new();
    registries.npm_package("leaf", &["8.1.2", "8.1.4", "9.3.0"].map(|version| ((version, Some(30)), &[][..])));
    registries.npm_package("wwww", &[(("1.0.0", Some(30)), &[])]);
    registries.npm_package("xxxx", &["10.5.0", "10.9.1"].map(|version| ((version, Some(30)), &[][..])));
    registries.npm_package("yyyy", &[(("5.0.8", Some(30)), &[])]);
    let update = format!("cp '{}' pnpm-lock.yaml", root.path().join("after").display());
    registries.tool("pnpm", &format!("case $1 in\n  --version) echo 12.0.0 ;;\n  update) {update} ;;\nesac\n"));
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.starts_with("upgraded: pnpm-lock.yaml: ") && !said.contains("goes back"), "{said}");
    assert!(said.contains("upgraded to another major: npm/leaf: 8.1.4 -> 9.3.0\n"), "{said}");
}

type Releases<'text> = &'text [common::registries::Package<'text>];

/// The registries with some packages, and those with only the first version of each, of when the lockfiles were made.
fn both_registries(packages: &[(&str, Releases)]) -> [Registries; 2] {
    [1, usize::MAX].map(|count| {
        let registries = Registries::new();
        for (name, releases) in packages {
            let releases = &releases[..releases.len().min(count)];
            registries.npm_package(name, releases);
            registries.crates_io(name, releases);
        }
        registries
    })
}

/// A project of Cargo whose lockfile is made with `old`.
fn crates(manifests: &[(&str, &str)], old: &Registries) -> TempDir {
    let mut files = vec![
        ("sbomer.yaml", "components:\n  api:\n    - Cargo.lock\n"),
        ("rust-toolchain.toml", TOOLCHAIN),
        ("src/lib.rs", ""),
    ];
    files.extend(manifests);
    let root = repository(&files);
    let made = old.run(root.path(), "cargo", &["generate-lockfile"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    track(root.path());
    root
}

fn read(root: &TempDir, file: &str) -> String {
    std::fs::read_to_string(root.path().join(file)).unwrap()
}

/// Whether the pnpm of this machine can say which peers do not fit.
fn checks_peers(registries: &Registries) -> bool {
    let version = registries.run(Path::new("/"), "pnpm", &["--version"]);
    text(&version.stdout).split('.').next().unwrap().parse::<u32>().unwrap() >= 11
}

const SOLID: Releases = &[
    (("1.0.0", Some(99)), &[]),
    (("1.5.0", Some(50)), &[("leaf", "^1.0.0")]),
    (("1.6.0", Some(2)), &[]),
    (("2.0.0", Some(30)), &[]),
];
const LEAF: Releases = &[(("1.0.0", Some(99)), &[])];

const ROOT_MANIFEST: &str = "{\n\t\"private\": true,\n\t\"dependencies\": {\"solid\":   \"1.0.0\", \"leaf\": \"1.0.0\"},\n\t\
                             \"devDependencies\": { \"other-name\": \"npm:solid@1.0.0\" }\n}";

#[test]
fn an_exact_version_moves_in_every_manifest_of_npm_at_once() {
    let [old, new] = both_registries(&[("solid", SOLID), ("leaf", LEAF)]);
    let catalog = "packages: [one] # solid: 1.0.0\ncatalog:\n  solid: '1.0.0' # why\n";
    let one = r#"{"name": "one", "dependencies": {"solid": "catalog:"}}"#;
    let root = workspace(&[(".", ROOT_MANIFEST), ("one", one)], catalog, &old);
    let dry = new.sbomer("upgrade", root.path(), &["--no-major", "--dry-run"]);
    assert_eq!(read(&root, "package.json"), ROOT_MANIFEST);
    let output = new.sbomer("upgrade", root.path(), &["--no-major"]);
    let expected = "upgraded: pnpm-lock.yaml: 1 package stays as it is\n  upgraded: npm/solid: 1.0.0 -> 1.5.0 (direct) in \
                    package.json:3, package.json:4, pnpm-workspace.yaml:3: 2.0.0 is another major version\n";
    assert_eq!(text(&output.stdout), expected, "{}", text(&output.stderr));
    assert_eq!(dry.stdout, output.stdout);
    let moved =
        ROOT_MANIFEST.replace("\"solid\":   \"1.0.0\"", "\"solid\":   \"1.5.0\"").replace("solid@1.0.0", "solid@1.5.0");
    assert_eq!(read(&root, "package.json"), moved);
    assert_eq!(read(&root, "pnpm-workspace.yaml"), catalog.replace("'1.0.0'", "'1.5.0'"));
    let frozen = ["install", "--frozen-lockfile", "--lockfile-only", "--config.minimumReleaseAge=0"];
    assert!(new.run(root.path(), "pnpm", &frozen).status.success());

    let output = new.sbomer("upgrade", root.path(), &["--json", "npm/solid"]);
    let solid = &rows(&output)[0]["packages"][0];
    if checks_peers(&new) {
        assert_eq!((&solid["major"], &solid["to"][0]), (&Value::Bool(true), &Value::from("2.0.0")), "{solid}");
        assert_eq!(solid["places"][0]["file"], "package.json");
        assert!(read(&root, "package.json").contains("npm:solid@2.0.0"));
        assert!(new.run(root.path(), "pnpm", &frozen).status.success());
    } else {
        assert_eq!(solid["status"], "left");
        assert!(solid["reason"].as_str().unwrap().contains("that needs pnpm 11"), "{solid}");
    }
}

#[test]
fn an_exact_version_moves_in_every_manifest_of_cargo_at_once() {
    let [old, new] = both_registries(&[("solid", SOLID), ("leaf", LEAF)]);
    let manifest = "[package]\nname = \"api\"\nversion = \"1.0.0\"\n\n[workspace]\nmembers = [\"one\"]\n\n\
                    [workspace.dependencies]\nsolid = { version = \"=1.0.0\" } # =1.0.0\n\n[dependencies]\n\
                    renamed = { package = \"solid\", version = '= 1.0.0' }\nleaf = \"1.0.0\"\n\n\
                    [target.'cfg(unix)'.dev-dependencies.solid]\nversion = \"=1.0.0\"\n";
    let one = "[package]\nname = \"one\"\nversion = \"1.0.0\"\n[dependencies]\nsolid = { workspace = true }\n";
    let root = crates(&[("Cargo.toml", manifest), ("one/Cargo.toml", one), ("one/src/lib.rs", "")], &old);
    let output = new.sbomer("upgrade", root.path(), &["--no-major"]);
    let expected = "upgraded: Cargo.lock: 1 package stays as it is\n  upgraded: cargo/solid: 1.0.0 -> 1.5.0 (direct) in \
                    Cargo.toml:9, Cargo.toml:12, Cargo.toml:16: 2.0.0 is another major version\n";
    assert_eq!(text(&output.stdout), expected, "{}", text(&output.stderr));
    let moved = manifest.replace("=1.0.0\"", "=1.5.0\"").replace("= 1.0.0'", "= 1.5.0'");
    assert_eq!(read(&root, "Cargo.toml"), moved);
    let output = new.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("upgraded to another major: cargo/solid: 1.5.0 -> 2.0.0"), "{said}");
    assert_eq!(read(&root, "Cargo.toml"), moved.replace("1.5.0", "2.0.0"));
    assert!(new.run(root.path(), "cargo", &["update", "--workspace", "--locked"]).status.success());
}

/// pnpm only warns of it, and ends well.
#[test]
fn a_version_whose_peers_do_not_fit_is_left() {
    let host = |peer: &'static str| [(("1.0.0", Some(99)), &[][..]), ((peer, Some(20)), &[])];
    let (minor, major) = (host("1.1.0"), host("2.0.0"));
    let [old, new] = both_registries(&[
        ("alone", &minor),
        ("needs", &[(("1.0.0", Some(99)), &[("peer:alone", "1.0.0")])]),
        ("duo-host", &major),
        (
            "duo-plugin",
            &[
                (("1.0.0", Some(99)), &[("peer:duo-host", "^1.0.0")]),
                (("2.0.0", Some(20)), &[("peer:duo-host", "^2.0.0")]),
            ],
        ),
        // Of two families, and only the peers say that they go together.
        ("linter", &major),
        (
            "parser",
            &[(("1.0.0", Some(99)), &[("peer:linter", "^1.0.0")]), (("2.0.0", Some(20)), &[("peer:linter", "^2.0.0")])],
        ),
        ("fixed", &major),
        ("user", &[(("1.0.0", Some(99)), &[("peer:fixed", "^1.0.0")])]),
        (
            "broken",
            &[(("1.0.0", Some(99)), &[("peer:absent", "^1.0.0")]), (("1.1.0", Some(20)), &[("peer:absent", "^1.0.0")])],
        ),
    ]);
    if !checks_peers(&new) {
        return;
    }
    let names = ["alone", "needs", "duo-host", "duo-plugin", "linter", "parser", "fixed", "user", "broken"];
    let names: Vec<_> = names.iter().map(|name| format!("\"{name}\": \"1.0.0\"")).collect();
    let manifest = format!("{{\"dependencies\": {{{}}}}}", names.join(", "));
    let root = workspace(&[(".", &manifest)], "packages: [.]\nautoInstallPeers: false\n", &old);
    let output = new.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    for line in [
        "  left: npm/alone: 1.0.0: 1.1.0 does not fit: its peers do not fit: alone does not fit for needs\n",
        "  left: npm/fixed: 1.0.0: 2.0.0 does not fit: its peers do not fit: fixed does not fit for user\n",
        "  upgraded to another major: npm/duo-host: 1.0.0 -> 2.0.0 (direct) in package.json:1, together with npm/duo-plugin\n",
        "  upgraded to another major: npm/duo-plugin: 1.0.0 -> 2.0.0 (direct) in package.json:1, together with npm/duo-host\n",
        "  upgraded to another major: npm/linter: 1.0.0 -> 2.0.0 (direct) in package.json:1, together with npm/parser\n",
        // What was wrong before is not a reason.
        "  upgraded: npm/broken: 1.0.0 -> 1.1.0 (direct) in package.json:1\n",
    ] {
        assert!(said.contains(line), "{line}{said}");
    }
}

#[test]
fn those_that_only_fit_together_move_and_one_that_does_not_stays() {
    let plain = [(("1.0.0", Some(99)), &[][..]), (("1.1.0", Some(20)), &[])];
    let [old, new] = both_registries(&[
        ("bad", &[(("1.0.0", Some(99)), &[]), (("1.1.0", Some(20)), &[("zeds", "=9.9.9")])]),
        ("duo_a", &[(("1.0.0", Some(99)), &[]), (("1.1.0", Some(20)), &[("duo_b", ">=1.1.0")])]),
        ("duo_b", &plain),
        ("zeds", &plain),
    ]);
    let names = ["bad", "duo_a", "duo_b", "zeds"].map(|name| format!("{name} = \"=1.0.0\"\n")).concat();
    let manifest = format!("[package]\nname = \"api\"\nversion = \"1.0.0\"\n[dependencies]\n{names}");
    let root = crates(&[("Cargo.toml", &manifest)], &old);
    let output = new.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("  left: cargo/bad: 1.0.0: 1.1.0 does not fit: cargo fails: "), "{said}");
    let moved = manifest.replace("=1.0.0", "=1.1.0").replace("bad = \"=1.1.0", "bad = \"=1.0.0");
    assert_eq!(read(&root, "Cargo.toml"), moved, "{said}");
    assert!(new.run(root.path(), "cargo", &["update", "--workspace", "--locked"]).status.success());
}

#[test]
fn a_version_of_cargo_that_says_its_build_is_its_number() {
    let releases: Releases = &[(("1.0.0+spec-1.0", Some(99)), &[]), (("1.1.0+spec-1.1", Some(20)), &[])];
    let [old, new] = both_registries(&[("built", releases)]);
    let manifest = "[package]\nname = \"api\"\nversion = \"1.0.0\"\n[dependencies]\nbuilt = \"=1.0.0\"\n";
    let root = crates(&[("Cargo.toml", manifest)], &old);
    let output = new.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(said.contains("upgraded: cargo/built: 1.0.0+spec-1.0 -> 1.1.0+spec-1.1 (direct)"), "{said}");
    assert_eq!(read(&root, "Cargo.toml"), manifest.replace("=1.0.0", "=1.1.0"));
}

#[test]
fn many_that_do_not_fit_end_soon() {
    let names: Vec<String> = (10..60).map(|index| format!("bad{index}")).collect();
    let releases: Releases = &[(("1.0.0", Some(99)), &[]), (("1.1.0", Some(20)), &[("none", "=9.9.9")])];
    let mut packages: Vec<_> = names.iter().map(|name| (name.as_str(), releases)).collect();
    packages.push(("none", &[(("1.0.0", Some(99)), &[])]));
    let [old, new] = both_registries(&packages);
    let asked: String = names.iter().map(|name| format!("{name} = \"=1.0.0\"\n")).collect();
    let manifest = format!("[package]\nname = \"api\"\nversion = \"1.0.0\"\n[dependencies]\n{asked}");
    let root = crates(&[("Cargo.toml", &manifest)], &old);
    let runs = tempfile::tempdir().unwrap();
    let runs = runs.path().join("runs");
    let cargo = std::fs::read_to_string(new.path("cargo").unwrap()).unwrap();
    new.tool("cargo", &cargo.replacen("#!/bin/sh\n", &format!("echo >>'{}'\n", runs.display()), 1));
    let output = new.sbomer("upgrade", root.path(), &[]);
    assert_eq!(text(&output.stdout).matches("  left: cargo/bad").count(), names.len(), "{}", text(&output.stdout));
    let runs = std::fs::read_to_string(runs).unwrap().lines().count();
    assert!(runs < 50, "{runs}");
    assert_eq!(read(&root, "Cargo.toml"), manifest);
}

#[test]
fn a_manifest_that_changes_meanwhile_or_a_version_that_is_not_a_number_stays() {
    let [old, new] = both_registries(&[("solid", SOLID), ("leaf", LEAF), ("lone", &[(("1.0.0-rc.1", Some(99)), &[])])]);
    let manifest = r#"{"dependencies": {"solid": "1.0.0", "lone": "1.0.0-rc.1"}}"#;
    let root = workspace(&[(".", manifest)], "packages: [.]\n", &old);
    let output = new.sbomer("upgrade", root.path(), &["--no-major", "--dry-run"]);
    let line = "  left: npm/lone: 1.0.0-rc.1: its version is not made only of numbers\n";
    assert!(text(&output.stdout).contains(line), "{}", text(&output.stdout));
    new.when_asked(&format!("echo >>'{}'", root.path().join("package.json").display()));
    let lockfile = read(&root, "pnpm-lock.yaml");
    let output = new.sbomer("upgrade", root.path(), &["--no-major"]);
    assert!(text(&output.stderr).contains("package.json has changed meanwhile"), "{}", text(&output.stderr));
    assert_eq!(read(&root, "pnpm-lock.yaml"), lockfile);
    assert!(read(&root, "package.json").starts_with(manifest));
}

#[test]
fn an_exact_version_that_would_lose_a_recent_fix_stays_and_the_others_move() {
    let registries = Registries::new();
    registries
        .npm_package("fixed", &[(("1.9.1", Some(99)), &[]), (("1.10.0", Some(2)), &[]), (("2.0.0", Some(20)), &[])]);
    registries.npm_package("user", &[(("1.0.0", Some(99)), &[("fixed", "1.9.1")])]);
    registries.npm_package("plain", &[(("1.0.0", Some(99)), &[]), (("1.1.0", Some(20)), &[])]);
    if !checks_peers(&registries) {
        return;
    }
    let manifest = r#"{"dependencies": {"fixed": "1.10.0", "user": "1.0.0", "plain": "1.0.0"}}"#;
    let root = workspace(&[(".", manifest)], "packages: [.]\n", &registries);
    let output = registries.sbomer("upgrade", root.path(), &[]);
    let said = text(&output.stdout);
    assert!(
        said.contains("  left: npm/fixed: 1.10.0, 1.9.1: 2.0.0 does not fit: its tool takes npm/fixed 1.10.0 away"),
        "{said}"
    );
    assert_eq!(read(&root, "package.json"), manifest.replace("\"plain\": \"1.0.0\"", "\"plain\": \"1.1.0\""));
}
