//! What a component is made of, whatever the format it is read from or written in.

use crate::address::{self, Address};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use packageurl::PackageUrl;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::Hash as Hashable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Library,
    /// A runtime or a tool, by its name.
    Program,
    Image,
    /// Another of CycloneDX's types, by its name there.
    Other(&'static str),
}

/// In order: a package that is in both is `Required`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Only to develop, build or test.
    Excluded,
    Required,
}

impl Scope {
    /// Of a package that the lockfile reaches from what the project ships, from what it only develops with, or from both.
    /// One that is reached from nowhere is in doubt, and ships.
    pub fn of<Node: Eq + Hashable>(package: &Node, shipped: &HashSet<Node>, development: &HashSet<Node>) -> Self {
        let is_excluded = development.contains(package) && !shipped.contains(package);
        if is_excluded { Scope::Excluded } else { Scope::Required }
    }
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
    /// The addresses it is downloaded from, when they are not in its purl, with the hashes of what each gives.
    pub downloads: BTreeMap<String, BTreeSet<Hash>>,
    /// What says which patches the repository applies to it.
    pub patches: BTreeSet<String>,
    /// The component asks for it itself, not only through another package.
    pub direct: bool,
    pub scope: Scope,
    /// As it is written where the package is read.
    pub license: Option<String>,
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
            downloads: BTreeMap::new(),
            patches: BTreeSet::new(),
            direct: false,
            scope: Scope::Required,
            license: None,
            needs: BTreeSet::new(),
            relations: Relations::Unknown,
        }
    }

    fn add_downloads(&mut self, downloads: BTreeMap<String, BTreeSet<Hash>>) {
        for (address, hashes) in downloads {
            self.downloads.entry(address).or_default().extend(hashes);
        }
    }
}

/// What a package of a lockfile, or one of the repository, gets for a name. A package has a copy for each set of its peers.
#[derive(Debug)]
pub struct Link {
    /// The copy, by its key in the lockfile.
    pub who: String,
    /// The purl of its package. None for one of the repository.
    pub whose: Option<String>,
    pub alias: String,
    pub gets: String,
    pub purl: String,
}

/// The packages of a component, one per purl, in order.
#[derive(Debug, Default)]
pub struct Packages {
    by_purl: BTreeMap<String, Package>,
    /// What each one gets for each name that it asks by, when the lockfile says more of it than `needs`.
    pub links: Vec<Link>,
    /// The component asks for something that no file describes.
    pub direct_is_partial: bool,
    /// What somebody has to know of how it was read.
    pub warnings: Vec<String>,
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
        known.add_downloads(package.downloads);
        known.patches.extend(package.patches);
        known.needs.extend(package.needs);
        known.license = known.license.take().or(package.license);
        known.relations = match (known.relations, package.relations) {
            (same, other) if same == other => same,
            _ => Relations::Partial,
        };
        Ok(())
    }

    pub fn merge(&mut self, other: Packages) -> Result<(), String> {
        self.direct_is_partial |= other.direct_is_partial;
        self.warnings.extend(other.warnings);
        self.links.extend(other.links);
        other.by_purl.into_values().try_for_each(|package| self.add(package))
    }

    pub fn is_empty(&self) -> bool {
        self.by_purl.is_empty()
    }

    /// Adds what built the component. What ships at the same version is the same package, which only gets the addresses
    /// that the builder downloaded it from.
    pub fn add_builder(&mut self, mut package: Package) {
        if !self.by_purl.contains_key(&package.purl) {
            package.purl = without_download(&package.purl);
        }
        match self.by_purl.get_mut(&package.purl) {
            Some(known) => known.add_downloads(package.downloads),
            None => {
                self.by_purl.insert(package.purl.clone(), package);
            }
        }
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
    /// One whose purl says all there is to say.
    pub fn known(purl: String) -> Self {
        Identity { purl, hidden: None }
    }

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

/// For a type whose namespace is a path.
const MANY: usize = usize::MAX;

/// Every type of the specification, with the fewest and the most levels of its namespace:
/// <https://github.com/package-url/purl-spec/tree/main/types>.
const TYPES: [(&str, usize, usize); 45] = [
    ("alpm", 1, 1),
    ("apk", 1, 1),
    ("bazel", 0, 0),
    ("bitbucket", 1, 1),
    ("bitnami", 0, 0),
    ("brew", 0, 2),
    ("cargo", 0, 0),
    ("chrome-extension", 0, 0),
    ("cocoapods", 0, 0),
    ("composer", 1, 1),
    ("conan", 0, 1),
    ("conda", 0, 0),
    ("cpan", 0, 1),
    ("cran", 0, 0),
    ("deb", 1, 1),
    ("docker", 0, MANY),
    ("gem", 0, 0),
    ("generic", 0, MANY),
    ("git", 1, MANY),
    ("github", 1, 1),
    ("golang", 1, MANY),
    ("hackage", 0, 0),
    ("hex", 0, 1),
    ("huggingface", 1, 1),
    ("julia", 0, 0),
    ("luarocks", 0, 1),
    ("maven", 1, 1),
    ("mlflow", 0, 0),
    ("nix", 1, 1),
    ("npm", 0, 1),
    ("nuget", 0, 0),
    ("oci", 0, 0),
    ("opam", 0, 0),
    ("otp", 0, 0),
    ("pub", 0, 0),
    ("pypi", 0, 0),
    ("qpkg", 1, 1),
    ("rpm", 1, 1),
    ("spack", 1, 1),
    ("swid", 0, 2),
    ("swift", 2, MANY),
    ("vcpkg", 0, 0),
    ("virtual", 1, 1),
    ("vscode-extension", 1, 1),
    ("yocto", 0, 1),
];

/// The type that a name starts with, as `npm` in `npm/leaflet`, and the rest of it. A name whose first part is no type
/// is a plain one, whatever it has.
pub fn typed(name: &str) -> Result<Option<(&'static str, &str)>, String> {
    let Some((first, rest)) = name.split_once('/') else { return Ok(None) };
    let Some((kind, fewest, most)) = TYPES.into_iter().find(|(kind, ..)| kind.eq_ignore_ascii_case(first)) else {
        return Ok(None);
    };
    let levels = rest.matches('/').count();
    let is_whole = match kind {
        "npm" => rest.starts_with('@') == (levels == 1) && levels <= 1,
        // A tap has an owner and a repository.
        "brew" => levels != 1 && levels <= most,
        _ => (fewest..=most).contains(&levels),
    };
    if first == kind && is_whole && !rest.split('/').any(str::is_empty) {
        return Ok(Some((kind, rest)));
    }
    let form = match (kind, fewest, most) {
        ("npm", ..) => "npm/name or npm/@scope/name".to_owned(),
        ("brew", ..) => "brew/name or brew/owner/repository/name".to_owned(),
        ("swift", ..) => "swift/host/owner/name".to_owned(),
        (_, 0, 0) => format!("{kind}/name"),
        (_, 0, _) => format!("{kind}/name or {kind}/namespace/name"),
        _ => format!("{kind}/namespace/name"),
    };
    Err(format!("`{name}` starts with a type of package, `{kind}`, and is not a whole name of it: write {form}"))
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

/// A purl from someone else as sbomer writes it, with its addresses as they can be written.
pub fn without_secrets(written: &str) -> Result<String, String> {
    let purl: PackageUrl = written.parse().map_err(|_| "its `purl` is not one".to_owned())?;
    let path = purl.namespace().map_or(purl.name().to_owned(), |namespace| format!("{namespace}/{}", purl.name()));
    // Reading a purl drops the slashes that say that a path is absolute: `pkg:generic//home/…`.
    let after_type = written.trim_start_matches("pkg:").trim_start_matches('/').split_once('/').map(|(_, rest)| rest);
    let has_path = after_type.is_some_and(|rest| rest.starts_with('/'));
    let parts = [Some(path.as_str()), Some(purl.name()), purl.version(), purl.subpath()];
    if has_path || parts.into_iter().flatten().any(address::is_private) {
        return Err("its `purl` has an address or a path in it, which is not written here".to_owned());
    }
    let mut shown = purl.clone();
    for (key, value) in purl.qualifiers() {
        shown.add_qualifier(key.clone(), address::qualifier(key, value)?).map_err(|_| "its `purl` is not one")?;
    }
    Ok(shown.to_string())
}

/// Without where a `generic` package comes from, which is all that can make it another one of the same name and version.
fn without_download(written: &str) -> String {
    let purl = written.parse::<PackageUrl>().ok().filter(|purl| purl.ty() == "generic" && purl.version().is_some());
    let Some(purl) = purl else { return written.to_owned() };
    let mut plain = purl.clone();
    plain.clear_qualifiers();
    for (key, value) in purl.qualifiers().iter().filter(|(key, _)| !["download_url", "checksum"].contains(&&***key)) {
        plain.add_qualifier(key.clone(), value.clone()).expect("it was in a valid purl");
    }
    plain.to_string()
}

#[cfg(test)]
impl Packages {
    /// What a lockfile's reader reads from a text.
    pub fn read_by(reader: impl Fn(&str, &mut Packages) -> Result<(), String>, text: &str) -> Result<Packages, String> {
        let mut packages = Packages::default();
        reader(text, &mut packages).map(|()| packages)
    }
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
            downloads: BTreeMap::new(),
            patches: BTreeSet::new(),
            direct,
            scope,
            license: None,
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
    fn an_integrity_gives_every_hash_that_it_has() {
        let hashes = Hash::from_integrity("sha384-AQI= sha512-Aw== sha1-BA==").unwrap();
        let hashes: Vec<_> = hashes.iter().map(|hash| (hash.algorithm, hash.hex.as_str())).collect();
        assert_eq!(hashes, [("SHA-1", "04"), ("SHA-384", "0102"), ("SHA-512", "03")]);
        for wrong in ["md5-AQI=", "sha512-?", "sha512"] {
            assert!(Hash::from_integrity(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_package_whose_name_or_version_is_an_address_is_an_error() {
        for (name, version) in [("a", "https://user:key9@h.example"), ("user:key9@h.example", "1.0.0")] {
            let error = Identity::new("npm", name, Some(version), &Origin::Usual, &BTreeSet::new()).err().unwrap();
            assert!(!error.contains("key9"), "{error}");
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
