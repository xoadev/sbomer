//! `Cargo.lock`. The manifests beside it say what the project only asks for to develop or build. What a crate from outside
//! asks for its own build is not told apart by either.

use super::Directory;
use super::cargo_manifests::{self, NotShipped, normalised};
use crate::address::{Address, LOCAL};
use crate::package::{self, Hash, Identity, Kind, Origin, Packages, Relations, Scope};
use cargo_lock::{Dependency, Lockfile, Package};
use std::collections::{BTreeSet, HashSet};

pub fn read(text: &str, directory: &Directory, packages: &mut Packages) -> Result<(), String> {
    let lockfile: Lockfile = text.parse().map_err(|error: cargo_lock::Error| error.to_string())?;
    let own = || lockfile.packages.iter().filter(|package| package.source.is_none());
    let mut direct: BTreeSet<String> =
        own().map(|package| Ok(identity(package)?.purl)).collect::<Result<_, String>>()?;
    for dependency in own().flat_map(|package| &package.dependencies) {
        direct.insert(identity(locked(&lockfile, dependency)?)?.purl);
    }
    let names = own().map(|package| package.name.as_str()).collect();
    let not_shipped = cargo_manifests::not_shipped(directory, &names).unwrap_or_else(|reason| {
        let warning = "what is only for development or the build is not told apart, and everything is `required`";
        packages.warnings.push(format!("{warning}: {reason}"));
        NotShipped::new()
    });
    let excluded = excluded(&lockfile, &not_shipped);
    for (index, package) in lockfile.packages.iter().enumerate() {
        let identity = identity(package)?;
        let needs = package.dependencies.iter();
        let needs = needs.map(|dependency| Ok(self::identity(locked(&lockfile, dependency)?)?.purl));
        let version = package.version.to_string();
        packages.add(package::Package {
            hashes: hashes(package),
            direct: direct.contains(&identity.purl),
            needs: needs.collect::<Result<_, String>>()?,
            scope: if excluded.contains(&index) { Scope::Excluded } else { Scope::Required },
            relations: Relations::Complete,
            ..package::Package::new(identity, Kind::Library, package.name.as_str(), Some(&version))
        })?;
    }
    Ok(())
}

/// The crates that are only reached through what the project's own do not ship.
fn excluded(lockfile: &Lockfile, not_shipped: &NotShipped) -> HashSet<usize> {
    let own = || (0..lockfile.packages.len()).filter(|index| lockfile.packages[*index].source.is_none());
    let is_shipped = |package: &Package, dependency: &Dependency| {
        let not_shipped = not_shipped.get(package.name.as_str()).filter(|_| package.source.is_none());
        !not_shipped.is_some_and(|names| names.contains(&normalised(dependency.name.as_str())))
    };
    // When a dependency could be several packages, it is all of them.
    let could_be = |dependency: &Dependency| {
        let same_version = || {
            let packages = lockfile.packages.iter().enumerate();
            packages.filter(|(_, package)| dependency.matches(package))
        };
        let same_source: Vec<_> =
            same_version().filter(|(_, package)| dependency.source.cmp(&package.source).is_eq()).collect();
        let found = if same_source.is_empty() { same_version().collect() } else { same_source };
        found.into_iter().map(|(index, _)| index).collect::<Vec<_>>()
    };
    let reach = |only_shipped: bool| {
        let mut reached = HashSet::new();
        let mut pending: Vec<_> = own().collect();
        while let Some(index) = pending.pop() {
            if reached.insert(index) {
                let package = &lockfile.packages[index];
                let dependencies = package.dependencies.iter();
                let followed = dependencies.filter(|dependency| !only_shipped || is_shipped(package, dependency));
                pending.extend(followed.flat_map(could_be));
            }
        }
        reached
    };
    &reach(false) - &reach(true)
}

fn locked<'lockfile>(lockfile: &'lockfile Lockfile, dependency: &Dependency) -> Result<&'lockfile Package, String> {
    let same_source = |package: &&Package| dependency.source.cmp(&package.source).is_eq();
    let same_version = || lockfile.packages.iter().filter(|package| dependency.matches(package));
    let found = same_version().find(same_source).or_else(|| same_version().next());
    found.ok_or_else(|| format!("a package needs {dependency}, which is not in the lockfile"))
}

fn hashes(package: &Package) -> BTreeSet<Hash> {
    package.checksum.iter().map(|checksum| Hash::sha256(&checksum.to_string())).collect()
}

fn identity(package: &Package) -> Result<Identity, String> {
    let origin = match &package.source {
        // As cargo-cyclonedx writes them: without it, they would pass for the crates.io package of the same name.
        None => Origin::Download(Address::new(LOCAL)?),
        Some(source) if source.is_default_registry() => Origin::Usual,
        Some(source) if source.is_git() => Origin::Git {
            address: Address::new(source.url().as_str())?,
            commit: source.precise().unwrap_or("HEAD"),
            path: None,
        },
        Some(source) => Origin::Registry(Address::new(source.url().as_str())?),
    };
    Identity::new("cargo", package.name.as_str(), Some(&package.version.to_string()), &origin, &hashes(package))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const LOCKFILE: &str = r#"version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "forked 1.0.0 (git+https://git.example/forked?branch=main)",
 "forked 1.0.0 (registry+https://github.com/rust-lang/crates.io-index)",
 "leaf 2.0.0",
]

[[package]]
name = "forked"
version = "1.0.0"
source = "git+https://git.example/forked?branch=main#0123456789abcdef0123456789abcdef01234567"

[[package]]
name = "forked"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"
dependencies = [
 "leaf 1.0.0",
]

[[package]]
name = "leaf"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"

[[package]]
name = "leaf"
version = "2.0.0"
source = "sparse+https://crates.example/index/"
checksum = "3333333333333333333333333333333333333333333333333333333333333333"
"#;

    const APP: &str = "pkg:cargo/app@0.1.0?download_url=file:%2F%2F.";
    const FROM_GIT: &str = "pkg:cargo/forked@1.0.0?vcs_url=git%2Bhttps:%2F%2Fgit.example%2Fforked\
                            %400123456789abcdef0123456789abcdef01234567";
    const FROM_ANOTHER_REGISTRY: &str = "pkg:cargo/leaf@2.0.0?repository_url=https:%2F%2Fcrates.example%2Findex%2F";

    #[test]
    fn every_package_is_read_with_its_relations() {
        let mut packages = Packages::default();
        let nowhere = tempfile::tempdir().unwrap();
        read(LOCKFILE, &Directory { root: nowhere.path(), path: PathBuf::new() }, &mut packages).unwrap();
        assert!(packages.warnings[0].ends_with("Cargo.toml: the file does not exist"), "{:?}", packages.warnings);
        let read: Vec<_> = packages
            .iter()
            .map(|package| {
                (package.purl.as_str(), package.direct, Vec::from_iter(&package.needs), package.hashes.len())
            })
            .collect();
        let (forked, leaf) = ("pkg:cargo/forked@1.0.0".to_owned(), "pkg:cargo/leaf@1.0.0".to_owned());
        assert_eq!(
            read,
            [
                (APP, true, vec![&forked, &FROM_GIT.to_owned(), &FROM_ANOTHER_REGISTRY.to_owned()], 0),
                (forked.as_str(), true, vec![&leaf], 1),
                (FROM_GIT, true, vec![], 0),
                (leaf.as_str(), false, vec![], 1),
                (FROM_ANOTHER_REGISTRY, true, vec![], 1),
            ]
        );
        assert!(packages.iter().all(|package| package.scope == Scope::Required));
    }

    /// A lockfile where each crate is `name version: dependencies`, and `own` has no source.
    fn lockfile(crates: &str) -> String {
        let crates = crates.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| {
            let (package, needs) = line.split_once(':').unwrap();
            let (name, version) = package.split_once(' ').unwrap();
            let needs: String = needs
                .split(',')
                .map(str::trim)
                .filter(|need| !need.is_empty())
                .map(|need| format!(" \"{need}\",\n"))
                .collect();
            let source = if version == "0.0.0" {
                ""
            } else {
                "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
            };
            format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n{source}dependencies = [\n{needs}]\n\n")
        });
        format!("version = 4\n\n{}", crates.collect::<String>())
    }

    /// The crates that are excluded, and the warnings.
    fn excluded_from(crates: &str, manifests: &[(&str, &str)]) -> (Vec<String>, Vec<String>) {
        let root = tempfile::tempdir().unwrap();
        for (directory, text) in manifests {
            let path = root.path().join("ws").join(directory);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("Cargo.toml"), text).unwrap();
        }
        let mut packages = Packages::default();
        read(&lockfile(crates), &Directory { root: root.path(), path: "ws".into() }, &mut packages).unwrap();
        let excluded = packages.iter().filter(|package| package.scope == Scope::Excluded);
        let excluded = excluded.map(|package| format!("{} {}", package.name, package.version.as_deref().unwrap()));
        (excluded.collect(), packages.warnings)
    }

    #[test]
    fn what_is_only_for_development_or_the_build_is_told_apart_with_what_it_brings() {
        let crates = "
            app 0.0.0: both, builds, lib, ships, tests
            both 1.0.0:
            builds 1.0.0: from-build, shared
            from-build 1.0.0:
            from-ships 1.0.0:
            from-tests 1.0.0: builds
            lib 0.0.0: tests, workspace-test
            shared 1.0.0:
            ships 1.0.0: from-ships, shared
            tests 1.0.0: from-tests
            workspace-test 1.0.0:";
        let app = "[package]\nname = \"app\"\n[dependencies]\nships = \"1\"\nboth = \"1\"\nlib = {path = \"../lib\"}\n\
                   [dev-dependencies]\nboth = \"1\"\ntests = \"1\"\n[build-dependencies]\nbuilds = \"1\"\n";
        let lib = "[package]\nname = \"lib\"\n[target.'cfg(unix)'.dev-dependencies]\ntests = \"1\"\n\
                   [dev-dependencies]\nrenamed.workspace = true\n";
        let root = "[workspace]\nmembers = [\"crates/a*\"]\n[workspace.dependencies]\n\
                    renamed = {package = \"workspace_test\", version = \"1\"}\n";
        let manifests = [("", root), ("crates/app", app), ("crates/lib", lib)];
        let expected = ["builds 1.0.0", "from-build 1.0.0", "from-tests 1.0.0", "tests 1.0.0", "workspace-test 1.0.0"];
        assert_eq!(excluded_from(crates, &manifests), (expected.map(str::to_owned).to_vec(), vec![]));
    }

    #[test]
    fn what_is_in_doubt_is_required() {
        let crates = "
            app 0.0.0: twice 1.0.0, twice 2.0.0
            twice 1.0.0:
            twice 2.0.0:";
        let app = |dependencies: &str| format!("[package]\nname = \"app\"\n{dependencies}");
        for (case, dependencies) in [
            (
                "one of two versions",
                "[dependencies]\ntwice = \"1\"\n[dev-dependencies]\nother = {package = \"twice\", version = \"2\"}",
            ),
            (
                "optional",
                "[dependencies]\ntwice = {version = \"1\", optional = true}\n[dev-dependencies]\ntwice = \"2\"",
            ),
            (
                "of another platform",
                "[target.'cfg(windows)'.dependencies]\ntwice = \"1\"\n[dev-dependencies]\ntwice = \"2\"",
            ),
            (
                "with another name",
                "[dependencies]\na = {package = \"twice\", version = \"1\"}\n[dev-dependencies]\ntwice = \"2\"",
            ),
            ("inherited from nowhere", "[dependencies]\na.workspace = true\n[dev-dependencies]\ntwice = \"2\""),
            ("embedded", "[build-dependencies]\ntwice = {version = \"1\", artifact = \"bin\"}"),
            ("not in the manifest", ""),
        ] {
            assert_eq!(excluded_from(crates, &[("", &app(dependencies))]), (vec![], vec![]), "{case}");
        }
        let only_development =
            app("[dev-dependencies]\ntwice = \"2\"\n[build-dependencies]\nb = {package = \"twice\", version = \"1\"}");
        assert_eq!(excluded_from(crates, &[("", &only_development)]).0, ["twice 1.0.0", "twice 2.0.0"]);
    }

    #[test]
    fn without_every_manifest_all_is_required_and_a_warning_says_why() {
        let crates = "
            app 0.0.0: tests
            lib 0.0.0: tests
            tests 1.0.0:";
        let of = |name: &str| format!("[package]\nname = \"{name}\"\n[dev-dependencies]\ntests = \"1\"\n");
        let (app, lib) = (of("app"), of("lib"));
        let with = |members: &str| format!("{app}[workspace]\nmembers = {members}\n");
        let (listed, pattern) = (with("[\"lib\"]"), with("[\"**\"]"));
        for (manifests, reason) in [
            (vec![], "Cargo.toml: the file does not exist"),
            (vec![("", "[")], "Cargo.toml: "),
            (vec![("", listed.as_str())], "lib/Cargo.toml: the file does not exist"),
            (vec![("", &with("[\"../../out\"]"))], "../../out/Cargo.toml: "),
            (vec![("", &pattern), ("a/b/lib", &lib)], "the Cargo.toml of `lib` was not found"),
            (vec![("", &with("[\"*\"]")), ("lib", &lib), ("old", &lib)], "several Cargo.toml files are of `lib`"),
        ] {
            let (excluded, warnings) = excluded_from(crates, &manifests);
            assert!(excluded.is_empty(), "{reason}");
            assert!(warnings.len() == 1 && warnings[0].contains(&format!("`required`: {reason}")), "{warnings:?}");
        }
        assert_eq!(excluded_from(crates, &[("", &listed), ("lib", &lib)]), (vec!["tests 1.0.0".to_owned()], vec![]));
    }
}
