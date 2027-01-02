//! `pnpm-lock.yaml`, version 9. No package says whether it is only for development: the importers do, and what they
//! ask for is followed from them.

use crate::address::{self, Address};
use crate::graph;
use crate::package::{Hash, Identity, Kind, Link, Origin, Package, Packages, Relations, Scope};
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lockfile {
    lockfile_version: String,
    #[serde(default)]
    importers: HashMap<String, Importer>,
    #[serde(default)]
    packages: HashMap<String, Locked>,
    #[serde(default)]
    snapshots: HashMap<String, Snapshot>,
}

/// A package of the repository, and what it asks for.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Importer {
    dependencies: HashMap<String, Asked>,
    optional_dependencies: HashMap<String, Asked>,
    dev_dependencies: HashMap<String, Asked>,
    config_dependencies: HashMap<String, Asked>,
    package_manager_dependencies: HashMap<String, Asked>,
}

#[derive(Deserialize)]
struct Asked {
    version: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Locked {
    /// Only when its key has no version: it comes from an address or a directory.
    version: Option<String>,
    resolution: Resolution,
    /// They come inside the package, and the lockfile does not have them.
    bundled_dependencies: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Resolution {
    integrity: Option<String>,
    tarball: Option<String>,
    directory: Option<String>,
    repo: Option<String>,
    commit: Option<String>,
}

/// A package with its peers: a package has one for each set of them.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Snapshot {
    dependencies: HashMap<String, String>,
    optional_dependencies: HashMap<String, String>,
}

/// pnpm writes itself and its plugins in a document of their own, before the one of the project.
pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let documents: Vec<Lockfile> =
        serde_saphyr::from_multiple(text).map_err(|error| error.without_snippet().to_string())?;
    if documents.is_empty() {
        return Err("the lockfile is empty".to_owned());
    }
    documents.iter().try_for_each(|document| document.read(packages))
}

impl Lockfile {
    fn read(&self, packages: &mut Packages) -> Result<(), String> {
        if !self.lockfile_version.starts_with("9.") {
            return Err(format!("sbomer reads version 9 of pnpm's lockfile, not {}", self.lockfile_version));
        }
        let (shipped, development) = self.asked()?;
        let direct: HashSet<&str> = shipped.iter().chain(&development).copied().collect();
        let next = |key: &str| self.needs(&self.snapshots[key]);
        let shipped = graph::reachable(shipped, next)?;
        let development = graph::reachable(development, next)?;
        for (key, snapshot) in &self.snapshots {
            let mut package = self.package(key)?;
            package.direct = direct.contains(key.as_str());
            package.scope = Scope::of(&key.as_str(), &shipped, &development);
            for needed in self.needs(snapshot)? {
                package.needs.insert(self.package(needed)?.purl);
            }
            packages.add(package)?;
        }
        for (importer, asked) in &self.importers {
            let asked = [&asked.dependencies, &asked.optional_dependencies, &asked.dev_dependencies];
            let asked = asked.into_iter().flatten().map(|(name, asked)| (name, &asked.version));
            packages.links.extend(self.links(&format!("./{importer}"), None, asked)?);
        }
        for (key, snapshot) in &self.snapshots {
            let purl = self.package(key)?.purl;
            let asked = snapshot.dependencies.iter().chain(&snapshot.optional_dependencies);
            packages.links.extend(self.links(key, Some(&purl), asked)?);
        }
        packages.direct_is_partial |= self.links_out();
        Ok(())
    }

    /// Whether an importer asks for a directory that is not another importer: nothing in the lockfile says what it has.
    fn links_out(&self) -> bool {
        self.importers.iter().any(|(directory, importer)| {
            let asked = [&importer.dependencies, &importer.optional_dependencies, &importer.dev_dependencies];
            let mut links =
                asked.into_iter().flat_map(HashMap::values).filter_map(|asked| asked.version.strip_prefix("link:"));
            links.any(|link| !self.importers.contains_key(&joined(directory, link)))
        })
    }

    /// What the importers ask for, by its key in `snapshots`: what ships, and what is for development.
    fn asked(&self) -> Result<(Vec<&str>, Vec<&str>), String> {
        let mut shipped = Vec::new();
        let mut development = Vec::new();
        for importer in self.importers.values() {
            for asked in [&importer.dependencies, &importer.optional_dependencies] {
                shipped.extend(self.keys(asked.iter().map(|(name, asked)| (name, &asked.version)))?);
            }
            for asked in
                [&importer.dev_dependencies, &importer.config_dependencies, &importer.package_manager_dependencies]
            {
                development.extend(self.keys(asked.iter().map(|(name, asked)| (name, &asked.version)))?);
            }
        }
        Ok((shipped, development))
    }

    fn links<'names>(
        &self,
        who: &str,
        whose: Option<&str>,
        asked: impl Iterator<Item = (&'names String, &'names String)>,
    ) -> Result<Vec<Link>, String> {
        let from_outside = asked.filter(|(_, version)| !version.starts_with("link:"));
        let link = |(alias, gets): (&String, &String)| {
            let gets = self.key(alias, gets)?;
            let purl = self.package(gets)?.purl;
            let whose = whose.map(str::to_owned);
            Ok(Link { who: who.to_owned(), whose, alias: alias.clone(), gets: gets.to_owned(), purl })
        };
        from_outside.map(link).collect()
    }

    fn needs(&self, snapshot: &Snapshot) -> Result<Vec<&str>, String> {
        self.keys(snapshot.dependencies.iter().chain(&snapshot.optional_dependencies))
    }

    fn keys<'names>(&self, asked: impl Iterator<Item = (&'names String, &'names String)>) -> Result<Vec<&str>, String> {
        let from_outside = asked.filter(|(_, version)| !version.starts_with("link:"));
        from_outside.map(|(name, version)| self.key(name, version)).collect()
    }

    /// The version is the key's, or the whole key when the package has another name than the one it is asked by.
    fn key(&self, name: &str, version: &str) -> Result<&str, String> {
        let found = self.snapshots.get_key_value(&format!("{name}@{version}"));
        let found = found.or_else(|| self.snapshots.get_key_value(version));
        found
            .map(|(key, _)| key.as_str())
            .ok_or_else(|| format!("`{name}` {} is asked for and not in `snapshots`", address::key(version)))
    }

    /// The package of a snapshot, before what the importers say of it.
    fn package(&self, snapshot: &str) -> Result<Package, String> {
        let invalid = || format!("`{}` is not the name and version of a package", address::key(snapshot));
        let at = snapshot.get(1..).and_then(|rest| rest.find('@')).ok_or_else(invalid)? + 1;
        let (name, address) = (&snapshot[..at], &snapshot[at + 1..]);
        let (address, suffixes) = address.split_at(address.find('(').unwrap_or(address.len()));
        let patch = patch_hash(suffixes);
        let key = format!("{name}@{address}");
        let locked = self.packages.get(&key).ok_or_else(|| format!("`{}` is not in `packages`", address::key(&key)))?;
        let is_version = !address.contains([':', '/']);
        let version = locked.version.as_deref();
        let version = version.or(if is_version { Some(address) } else { locked.resolution.commit.as_deref() });
        let hashes = match &locked.resolution.integrity {
            Some(integrity) => {
                Hash::from_integrity(integrity).map_err(|error| format!("`{}`: {error}", address::key(&key)))?
            }
            None => BTreeSet::new(),
        };
        let kind = if address.starts_with("runtime:") { "generic" } else { "npm" };
        let origin = if is_version || kind == "generic" { Ok(Origin::Usual) } else { locked.resolution.origin() };
        let identity = origin.and_then(|origin| Identity::new(kind, name, version, &origin, &hashes));
        let identity = identity.map_err(|error| format!("`{}`: {error}", address::key(&key)))?;
        Ok(Package {
            hashes,
            patches: patch.map(|hash| format!("Patched by pnpm, with the patch of hash {hash}")).into_iter().collect(),
            relations: if locked.bundled_dependencies.is_some() { Relations::Partial } else { Relations::Complete },
            ..Package::new(identity, Kind::Library, name, version)
        })
    }
}

/// The hash of a package's own patch, from what follows its version: `(patch_hash=…)(peer@1.0.0(patch_hash=…))`. What is
/// inside a peer is the peer's.
fn patch_hash(suffixes: &str) -> Option<&str> {
    let mut depth = 0;
    let own = suffixes.split_inclusive(['(', ')']).find(|part| {
        let is_own = depth == 1 && part.starts_with("patch_hash=");
        depth += if part.ends_with('(') { 1 } else { -1 };
        is_own
    });
    own.and_then(|part| part.strip_prefix("patch_hash=")).map(|hash| hash.trim_end_matches(')'))
}

/// A path from a directory, as `importers` writes it: `.`, `packages/a`, `../a`.
fn joined(directory: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in directory.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() { ".".to_owned() } else { parts.join("/") }
}

impl Resolution {
    /// Where a package that is not from the registry comes from.
    fn origin(&self) -> Result<Origin<'_>, String> {
        if let (Some(repo), Some(commit)) = (&self.repo, &self.commit) {
            return Ok(Origin::Git { address: Address::new(repo)?, commit, path: None });
        }
        let directory = self.directory.as_ref().map(|directory| format!("file:{directory}"));
        let Some(address) = self.tarball.clone().or(directory) else { return Ok(Origin::Usual) };
        Ok(Origin::Download(Address::new(&address)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKFILE: &str = "---
lockfileVersion: '9.0'
importers:
  .:
    packageManagerDependencies:
      pnpm: {specifier: 7.0.0, version: 7.0.0}
packages:
  pnpm@7.0.0:
    resolution: {integrity: sha512-AQI=}
snapshots:
  pnpm@7.0.0: {}
---
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      ships: {specifier: ^1.0.0, version: 1.0.0(peer@3.0.0)}
      lib: {specifier: 'workspace:*', version: link:lib}
    devDependencies:
      only-dev: {specifier: ^2.0.0, version: 2.0.0}
      other-name: {specifier: 'npm:@scope/both@5.0.0', version: '@scope/both@5.0.0'}
  lib:
    optionalDependencies:
      from-git: {specifier: 'a/b', version: 'https://git.example/b.tgz'}
packages:
  '@scope/both@5.0.0':
    resolution: {integrity: sha512-AQI= sha1-Aw==}
  from-git@https://git.example/b.tgz:
    resolution: {tarball: https://git.example/b.tgz}
    version: 6.0.0
  only-dev@2.0.0:
    resolution: {integrity: sha512-AQI=}
    bundledDependencies: [hidden]
  peer@3.0.0:
    resolution: {integrity: sha512-AQI=}
  under-dev@4.0.0:
    resolution: {integrity: sha512-AQI=}
  ships@1.0.0:
    resolution: {integrity: sha512-AQI=}
snapshots:
  '@scope/both@5.0.0': {}
  from-git@https://git.example/b.tgz: {}
  only-dev@2.0.0:
    dependencies: {'@scope/both': 5.0.0, under-dev: 4.0.0}
  peer@3.0.0: {}
  under-dev@4.0.0: {}
  ships@1.0.0(peer@3.0.0):
    dependencies: {peer: 3.0.0}
    optionalDependencies: {renamed: '@scope/both@5.0.0'}
";

    fn read(text: &str) -> Result<Packages, String> {
        Packages::read_by(super::read, text)
    }

    #[test]
    fn what_ships_is_told_from_what_is_only_for_development() {
        let packages = read(LOCKFILE).unwrap();
        let scopes: Vec<_> =
            packages.iter().map(|package| (package.purl.as_str(), package.scope, package.direct)).collect();
        assert_eq!(
            scopes,
            [
                ("pkg:npm/%40scope/both@5.0.0", Scope::Required, true),
                ("pkg:npm/from-git@6.0.0?download_url=https:%2F%2Fgit.example%2Fb.tgz", Scope::Required, true),
                ("pkg:npm/only-dev@2.0.0", Scope::Excluded, true),
                ("pkg:npm/peer@3.0.0", Scope::Required, false),
                ("pkg:npm/pnpm@7.0.0", Scope::Excluded, true),
                ("pkg:npm/ships@1.0.0", Scope::Required, true),
                ("pkg:npm/under-dev@4.0.0", Scope::Excluded, false),
            ]
        );
    }

    #[test]
    fn a_package_has_its_relations_and_hashes() {
        let packages = read(LOCKFILE).unwrap();
        let named = |name: &str| packages.iter().find(|package| package.name == name).unwrap();
        assert_eq!(Vec::from_iter(&named("ships").needs), ["pkg:npm/%40scope/both@5.0.0", "pkg:npm/peer@3.0.0"]);
        let hashes: Vec<_> = named("@scope/both").hashes.iter().map(|hash| (hash.algorithm, &*hash.hex)).collect();
        assert_eq!(hashes, [("SHA-1", "03"), ("SHA-512", "0102")]);
        assert_eq!(named("ships").relations, Relations::Complete);
        assert_eq!(named("only-dev").relations, Relations::Partial);
        assert!(!packages.direct_is_partial);
    }

    #[test]
    fn a_patched_package_keeps_the_hash_of_its_patch() {
        let text = LOCKFILE.replace("2.0.0}", "2.0.0(patch_hash=ab)(peer@3.0.0)}");
        let text = text.replace(
            "  only-dev@2.0.0:\n    dependencies",
            "  only-dev@2.0.0(patch_hash=ab)(peer@3.0.0):\n    dependencies",
        );
        let packages = read(&text).unwrap();
        let patched: Vec<_> = packages.iter().filter(|package| !package.patches.is_empty()).collect();
        assert_eq!((patched.len(), patched[0].purl.as_str()), (1, "pkg:npm/only-dev@2.0.0"));
        assert!(patched[0].patches.iter().all(|patch| patch.ends_with("hash ab")));
    }

    #[test]
    fn the_patch_of_a_peer_is_not_the_package_s() {
        assert_eq!(patch_hash("(patch_hash=ab)(peer@3.0.0(patch_hash=cd))"), Some("ab"));
        assert_eq!(patch_hash("(other@1.0.0(deep@1.0.0))(patch_hash=ab)"), Some("ab"));
        assert_eq!(patch_hash("(peer@3.0.0)"), None);
        assert_eq!(patch_hash(""), None);

        let text = LOCKFILE.replace("(peer@3.0.0)", "(peer@3.0.0(patch_hash=cd))");
        let text = text.replace("  peer@3.0.0: {}", "  peer@3.0.0(patch_hash=cd): {}");
        let packages = read(&text.replace("{peer: 3.0.0}", "{peer: 3.0.0(patch_hash=cd)}")).unwrap();
        let patched: Vec<_> = packages.iter().filter(|package| !package.patches.is_empty()).collect();
        assert_eq!((patched.len(), patched[0].name.as_str()), (1, "peer"));
    }

    #[test]
    fn a_package_from_git_has_its_version_or_else_its_commit() {
        let git = "resolution: {commit: 0123abc, repo: 'https://git.example/b.git', type: git}";
        let text = LOCKFILE.replace("resolution: {tarball: https://git.example/b.tgz}", git);
        let read = |text: &str| {
            let packages = super::tests::read(text).unwrap();
            let package = packages.iter().find(|package| package.name == "from-git").unwrap();
            (package.version.clone().unwrap(), package.purl.clone())
        };
        let origin = "?vcs_url=git%2Bhttps:%2F%2Fgit.example%2Fb.git%400123abc";
        assert_eq!(read(&text), ("6.0.0".to_owned(), format!("pkg:npm/from-git@6.0.0{origin}")));
        let text = text.replace("    version: 6.0.0\n", "");
        assert_eq!(read(&text), ("0123abc".to_owned(), format!("pkg:npm/from-git@0123abc{origin}")));
    }

    #[test]
    fn a_link_to_what_the_lockfile_does_not_have_is_not_complete() {
        for (link, is_partial) in [("link:./lib/../lib", false), ("link:../lib", true), ("link:other", true)] {
            assert_eq!(read(&LOCKFILE.replace("link:lib", link)).unwrap().direct_is_partial, is_partial, "{link}");
        }
        assert_eq!(joined("a/b", "../c"), "a/c");
        assert_eq!(joined("a", ".."), ".");
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        for (from, to, reason) in [
            ("lockfileVersion: '9.0'", "lockfileVersion: '6.0'", "not 6.0"),
            ("version: 2.0.0}", "version: 2.0.1}", "`only-dev` 2.0.1 is asked for and not in `snapshots`"),
            (
                "  under-dev@4.0.0:\n    resolution",
                "  another@4.0.0:\n    resolution",
                "`under-dev@4.0.0` is not in `packages`",
            ),
            ("sha512-AQI=", "md5-AQI=", "cannot read its integrity"),
        ] {
            let error = read(&LOCKFILE.replace(from, to)).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        assert!(read("").is_err());
    }
}
