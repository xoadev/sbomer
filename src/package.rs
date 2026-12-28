//! What a component is made of, whatever the format it is read from or written in.

use crate::address::{self, Address};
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
    /// What tells it from another one with the same purl, when nothing that can be written does. It is never written.
    pub hidden: Option<String>,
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
    pub fn new(Identity { purl, hidden }: Identity, kind: Kind, name: &str, version: Option<&str>) -> Self {
        Package {
            purl,
            hidden,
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
    pub fn add(&mut self, package: Package) -> Result<(), String> {
        let Some(known) = self.by_purl.get_mut(&package.purl) else {
            self.by_purl.insert(package.purl.clone(), package);
            return Ok(());
        };
        if known.hidden != package.hidden {
            return Err(format!(
                "two packages are `{}`, and only what an SBOM cannot say of their addresses tells them apart",
                package.purl
            ));
        }
        known.direct |= package.direct;
        known.scope = known.scope.max(package.scope);
        known.hashes.extend(package.hashes);
        known.patches.extend(package.patches);
        known.needs.extend(package.needs);
        known.relations = match (known.relations, package.relations) {
            (same, other) if same == other => same,
            _ => Relations::Partial,
        };
        Ok(())
    }

    pub fn merge(&mut self, other: Packages) -> Result<(), String> {
        self.direct_is_partial |= other.direct_is_partial;
        other.by_purl.into_values().try_for_each(|package| self.add(package))
    }

    pub fn is_empty(&self) -> bool {
        self.by_purl.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Package> {
        self.by_purl.values()
    }
}

/// Where a package comes from, when it is not where its kind of package usually does.
pub enum Origin<'text> {
    Usual,
    Registry(Address),
    Download(Address),
    Git {
        address: Address,
        commit: &'text str,
        /// The package's directory in the repository.
        path: Option<&'text str>,
    },
}

/// What a package of a lockfile is known by.
pub struct Identity {
    pub purl: String,
    hidden: Option<String>,
}

impl Identity {
    /// The hashes take the place of what the address cannot say, so that it does not make two packages the same.
    pub fn new(
        kind: &str,
        path: &str,
        version: Option<&str>,
        origin: &Origin,
        hashes: &BTreeSet<Hash>,
    ) -> Result<Self, String> {
        if [path, version.unwrap_or_default()].into_iter().any(address::is_like_one) {
            return Err("its name or its version is an address, which is not written here".to_owned());
        }
        let (key, value, original) = match origin {
            Origin::Usual => return Ok(Identity { purl: purl(kind, path, version, &[])?, hidden: None }),
            Origin::Registry(address) => ("repository_url", address.to_string(), address.original()),
            Origin::Download(address) => ("download_url", address.to_string(), address.original()),
            Origin::Git { address, commit, path } => {
                let address = address.as_str();
                let git = if address.starts_with("git+") { "" } else { "git+" };
                let path = path.map(|path| format!("#{path}")).unwrap_or_default();
                ("vcs_url", format!("{git}{address}@{commit}{path}"), None)
            }
        };
        let checksum = hashes.first().filter(|_| original.is_some());
        let checksum = checksum.map(|hash| format!("{}:{}", hash.algorithm.replace('-', "").to_lowercase(), hash.hex));
        let mut qualifiers = vec![(key, value.as_str())];
        qualifiers.extend(checksum.as_deref().map(|checksum| ("checksum", checksum)));
        let hidden = original.filter(|_| checksum.is_none()).map(str::to_owned);
        Ok(Identity { purl: purl(kind, path, version, &qualifiers)?, hidden })
    }
}

/// Whether a type of package has a namespace before its name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Namespace {
    Required,
    Optional,
    None,
}

/// Every type of the specification: <https://github.com/package-url/purl-spec/tree/main/types>.
const TYPES: [(&str, Namespace); 45] = [
    ("alpm", Namespace::Required),
    ("apk", Namespace::Required),
    ("bazel", Namespace::None),
    ("bitbucket", Namespace::Required),
    ("bitnami", Namespace::None),
    ("brew", Namespace::Optional),
    ("cargo", Namespace::None),
    ("chrome-extension", Namespace::None),
    ("cocoapods", Namespace::None),
    ("composer", Namespace::Required),
    ("conan", Namespace::Optional),
    ("conda", Namespace::None),
    ("cpan", Namespace::Optional),
    ("cran", Namespace::None),
    ("deb", Namespace::Required),
    ("docker", Namespace::Optional),
    ("gem", Namespace::None),
    ("generic", Namespace::Optional),
    ("git", Namespace::Required),
    ("github", Namespace::Required),
    ("golang", Namespace::Required),
    ("hackage", Namespace::None),
    ("hex", Namespace::Optional),
    ("huggingface", Namespace::Required),
    ("julia", Namespace::None),
    ("luarocks", Namespace::Optional),
    ("maven", Namespace::Required),
    ("mlflow", Namespace::None),
    ("nix", Namespace::Required),
    ("npm", Namespace::Optional),
    ("nuget", Namespace::None),
    ("oci", Namespace::None),
    ("opam", Namespace::None),
    ("otp", Namespace::None),
    ("pub", Namespace::None),
    ("pypi", Namespace::None),
    ("qpkg", Namespace::Required),
    ("rpm", Namespace::Required),
    ("spack", Namespace::Required),
    ("swid", Namespace::Optional),
    ("swift", Namespace::Required),
    ("vcpkg", Namespace::None),
    ("virtual", Namespace::Required),
    ("vscode-extension", Namespace::Required),
    ("yocto", Namespace::Optional),
];

/// The type that a name starts with, as `npm` in `npm/leaflet`, and the rest of it. A name whose first part is no type
/// is a plain one, whatever it has.
pub fn typed(name: &str) -> Result<Option<(&'static str, &str)>, String> {
    let Some((first, rest)) = name.split_once('/') else { return Ok(None) };
    let Some((kind, namespace)) = TYPES.into_iter().find(|(kind, _)| *kind == first) else { return Ok(None) };
    let has_namespace = rest.contains('/');
    let form = match namespace {
        _ if rest.split('/').any(str::is_empty) => "a name",
        Namespace::Required if !has_namespace => "a namespace and a name",
        Namespace::None if has_namespace => "a name with no namespace",
        Namespace::Optional if kind == "npm" && rest.starts_with('@') != has_namespace => {
            "a name, or a scope and a name"
        }
        _ => return Ok(Some((kind, rest))),
    };
    let example = match namespace {
        Namespace::Required => format!("{kind}/namespace/name"),
        _ if kind == "npm" => "npm/name or npm/@scope/name".to_owned(),
        _ => format!("{kind}/name"),
    };
    Err(format!("`{name}` starts with a type of package, `{kind}`, that asks for {form}: write {example}"))
}

/// `pkg:<kind>/<path>@<version>?<qualifiers>`, where the last part of `path` is the name.
pub fn purl(kind: &str, path: &str, version: Option<&str>, qualifiers: &[(&str, &str)]) -> Result<String, String> {
    let (namespace, name) = path.rsplit_once('/').map_or((None, path), |(namespace, name)| (Some(namespace), name));
    let is_separator = |character: char| "-_.".contains(character);
    // As PyPI does it, where `a.b`, `a_b` and `a--b` are the same package.
    let normalised = || name.split(is_separator).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    let name = if kind == "pypi" { normalised() } else { name.to_owned() };
    let build = || {
        let mut purl = PackageUrl::new(kind, name.as_str())?;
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
            hidden: None,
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
            packages.add(package(scopes[0], true, "b")).unwrap();
            packages.add(package(scopes[1], false, "c")).unwrap();
            let merged: Vec<_> = packages.iter().collect();
            assert_eq!((merged.len(), merged[0].scope, merged[0].direct), (1, Scope::Required, true));
            assert_eq!(Vec::from_iter(&merged[0].needs), ["b", "c"]);
        }
    }

    #[test]
    fn two_addresses_that_look_the_same_do_not_hide_each_other() {
        let add = |packages: &mut Packages, address: &str, hash: Option<&str>| {
            let hashes: BTreeSet<_> = hash.map(Hash::sha256).into_iter().collect();
            let origin = Origin::Download(Address::new(address).unwrap());
            let identity = Identity::new("npm", "a", Some("1.0.0"), &origin, &hashes).unwrap();
            packages.add(Package::new(identity, Kind::Library, "a", Some("1.0.0")))
        };
        let (one, other) = ("https://a.example/a.tgz?secret=1", "https://a.example/a.tgz?secret=2");
        let mut packages = Packages::default();
        add(&mut packages, one, Some("01")).unwrap();
        add(&mut packages, other, Some("02")).unwrap();
        add(&mut packages, other, Some("01")).unwrap();
        assert_eq!(packages.iter().count(), 2);

        add(&mut packages, one, None).unwrap();
        add(&mut packages, one, None).unwrap();
        let error = add(&mut packages, other, None).unwrap_err();
        assert!(error.contains("two packages are") && !error.contains("secret"), "{error}");
    }
}
