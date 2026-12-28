//! What a component is made of, whatever the format it is read from or written in.

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use packageurl::PackageUrl;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Library,
    /// A runtime or a tool, by its name.
    Program,
    Image,
}

/// In order: a package that is in both is `Required`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Only to develop, build or test.
    Excluded,
    Required,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relations {
    Complete,
    /// There are others that nothing says.
    Partial,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hash {
    /// As CycloneDX and SPDX's registry name it: `SHA-256`.
    pub algorithm: &'static str,
    pub hex: String,
}

impl Hash {
    pub fn sha256(hex: &str) -> Self {
        Hash { algorithm: "SHA-256", hex: hex.to_owned() }
    }

    /// From npm's `integrity`, one or more `<algorithm>-<base64>`.
    pub fn from_integrity(integrity: &str) -> Result<BTreeSet<Self>, String> {
        let hash = |integrity: &str| {
            let (algorithm, digest) = integrity.split_once('-')?;
            let algorithm = match algorithm {
                "sha1" => "SHA-1",
                "sha256" => "SHA-256",
                "sha384" => "SHA-384",
                "sha512" => "SHA-512",
                _ => return None,
            };
            let bytes = BASE64_STANDARD.decode(digest).ok()?;
            Some(Hash { algorithm, hex: bytes.iter().map(|byte| format!("{byte:02x}")).collect() })
        };
        integrity
            .split_whitespace()
            .map(|integrity| hash(integrity).ok_or_else(|| format!("cannot read its integrity, {integrity}")))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct Package {
    pub purl: String,
    pub kind: Kind,
    pub name: String,
    pub version: Option<String>,
    /// Of the package as it is published, even when it is patched.
    pub hashes: BTreeSet<Hash>,
    /// What says which patches the repository applies to it.
    pub patches: BTreeSet<String>,
    /// The component asks for it itself, not only through another package.
    pub direct: bool,
    pub scope: Scope,
    /// The purls of the packages it needs.
    pub needs: BTreeSet<String>,
    pub relations: Relations,
}

impl Package {
    /// One that ships and that the component does not ask for itself, of which nothing else is known.
    pub fn new(purl: String, kind: Kind, name: &str, version: Option<&str>) -> Self {
        Package {
            purl,
            kind,
            name: name.to_owned(),
            version: version.map(str::to_owned),
            hashes: BTreeSet::new(),
            patches: BTreeSet::new(),
            direct: false,
            scope: Scope::Required,
            needs: BTreeSet::new(),
            relations: Relations::Unknown,
        }
    }
}

/// The packages of a component, one per purl, in order.
#[derive(Debug, Default)]
pub struct Packages {
    by_purl: BTreeMap<String, Package>,
    /// The component asks for something that no file describes.
    pub direct_is_partial: bool,
}

impl Packages {
    /// Adds a package, or what it says of one that is already there (from another lockfile, or with other peers).
    pub fn add(&mut self, package: Package) {
        let Some(known) = self.by_purl.get_mut(&package.purl) else {
            self.by_purl.insert(package.purl.clone(), package);
            return;
        };
        known.direct |= package.direct;
        known.scope = known.scope.max(package.scope);
        known.hashes.extend(package.hashes);
        known.patches.extend(package.patches);
        known.needs.extend(package.needs);
        known.relations = match (known.relations, package.relations) {
            (same, other) if same == other => same,
            _ => Relations::Partial,
        };
    }

    pub fn iter(&self) -> impl Iterator<Item = &Package> {
        self.by_purl.values()
    }
}

/// `pkg:<kind>/<path>@<version>?<qualifiers>`, where the last part of `path` is the name.
pub fn purl(kind: &str, path: &str, version: Option<&str>, qualifiers: &[(&str, &str)]) -> Result<String, String> {
    let (namespace, name) = path.rsplit_once('/').map_or((None, path), |(namespace, name)| (Some(namespace), name));
    let build = || {
        let mut purl = PackageUrl::new(kind, name)?;
        if let Some(namespace) = namespace {
            purl.with_namespace(namespace)?;
        }
        if let Some(version) = version {
            purl.with_version(version)?;
        }
        for (key, value) in qualifiers {
            purl.add_qualifier(*key, *value)?;
        }
        Ok(purl.to_string())
    };
    build().map_err(|error: packageurl::Error| format!("`{path}` has no package URL: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_added_twice_keeps_what_both_say() {
        let package = |scope: Scope, direct: bool, needed: &str| Package {
            purl: "pkg:npm/a@1.0.0".to_owned(),
            kind: Kind::Library,
            name: "a".to_owned(),
            version: None,
            hashes: BTreeSet::new(),
            patches: BTreeSet::new(),
            direct,
            scope,
            needs: BTreeSet::from([needed.to_owned()]),
            relations: Relations::Complete,
        };
        for scopes in [[Scope::Excluded, Scope::Required], [Scope::Required, Scope::Excluded]] {
            let mut packages = Packages::default();
            packages.add(package(scopes[0], true, "b"));
            packages.add(package(scopes[1], false, "c"));
            let merged: Vec<_> = packages.iter().collect();
            assert_eq!((merged.len(), merged[0].scope, merged[0].direct), (1, Scope::Required, true));
            assert_eq!(Vec::from_iter(&merged[0].needs), ["b", "c"]);
        }
    }
}
