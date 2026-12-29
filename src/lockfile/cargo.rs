//! `Cargo.lock`. It does not tell what is only for development apart, so everything is required.

use crate::address::{Address, LOCAL};
use crate::package::{self, Hash, Identity, Kind, Origin, Packages, Relations};
use cargo_lock::{Dependency, Lockfile, Package};
use std::collections::BTreeSet;

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let lockfile: Lockfile = text.parse().map_err(|error: cargo_lock::Error| error.to_string())?;
    let own = || lockfile.packages.iter().filter(|package| package.source.is_none());
    let mut direct: BTreeSet<String> =
        own().map(|package| Ok(identity(package)?.purl)).collect::<Result<_, String>>()?;
    for dependency in own().flat_map(|package| &package.dependencies) {
        direct.insert(identity(locked(&lockfile, dependency)?)?.purl);
    }
    for package in &lockfile.packages {
        let identity = identity(package)?;
        let needs = package.dependencies.iter();
        let needs = needs.map(|dependency| Ok(self::identity(locked(&lockfile, dependency)?)?.purl));
        let version = package.version.to_string();
        packages.add(package::Package {
            hashes: hashes(package),
            direct: direct.contains(&identity.purl),
            needs: needs.collect::<Result<_, String>>()?,
            relations: Relations::Complete,
            ..package::Package::new(identity, Kind::Library, package.name.as_str(), Some(&version))
        })?;
    }
    Ok(())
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
    use crate::package::Scope;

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
