//! `Cargo.lock`. It does not tell what is only for development apart, so everything is required.

use crate::package::{self, Hash, Kind, Packages, Relations, Scope};
use cargo_lock::{Dependency, Lockfile, Package};
use std::collections::BTreeSet;

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let lockfile: Lockfile = text.parse().map_err(|error: cargo_lock::Error| error.to_string())?;
    let own = || lockfile.packages.iter().filter(|package| package.source.is_none());
    let mut direct: BTreeSet<String> = own().map(purl).collect::<Result<_, _>>()?;
    for dependency in own().flat_map(|package| &package.dependencies) {
        direct.insert(purl(locked(&lockfile, dependency)?)?);
    }
    for package in &lockfile.packages {
        let purl = purl(package)?;
        let needs = package.dependencies.iter().map(|dependency| self::purl(locked(&lockfile, dependency)?));
        let checksum = package.checksum.as_ref().map(ToString::to_string);
        packages.add(package::Package {
            kind: Kind::Library,
            name: package.name.to_string(),
            version: Some(package.version.to_string()),
            hashes: checksum.into_iter().map(|hex| Hash { algorithm: "SHA-256", hex }).collect(),
            patches: BTreeSet::new(),
            direct: direct.contains(&purl),
            scope: Scope::Required,
            needs: needs.collect::<Result<_, _>>()?,
            relations: Relations::Complete,
            purl,
        });
    }
    Ok(())
}

fn locked<'lockfile>(lockfile: &'lockfile Lockfile, dependency: &Dependency) -> Result<&'lockfile Package, String> {
    let same_source = |package: &&Package| dependency.source.cmp(&package.source).is_eq();
    let same_version = || lockfile.packages.iter().filter(|package| dependency.matches(package));
    let found = same_version().find(same_source).or_else(|| same_version().next());
    found.ok_or_else(|| format!("a package needs {dependency}, which is not in the lockfile"))
}

fn purl(package: &Package) -> Result<String, String> {
    let version = package.version.to_string();
    let origin = match &package.source {
        // As cargo-cyclonedx writes them: without it, they would pass for the crates.io package of the same name.
        None => Some(("download_url", "file://.".to_owned())),
        Some(source) if source.is_default_registry() => None,
        Some(source) if source.is_git() => {
            Some(("vcs_url", format!("git+{}@{}", source.url(), source.precise().unwrap_or("HEAD"))))
        }
        Some(source) => Some(("repository_url", source.url().to_string())),
    };
    let qualifiers: Vec<_> = origin.iter().map(|(key, value)| (*key, value.as_str())).collect();
    package::purl("cargo", package.name.as_str(), Some(&version), &qualifiers)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        read(LOCKFILE, &mut packages).unwrap();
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
}
