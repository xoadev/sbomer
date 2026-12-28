//! `uv.lock`, version 1, of Python. No package says whether it is only for development: the project's own packages do,
//! and what they ask for is followed from them, with the extras it is asked for with. Its hashes are of files, the source
//! and a wheel per platform: none is the package's.

use crate::address::{Address, LOCAL};
use crate::package::{Identity, Kind, Origin, Package, Packages, Relations, Scope};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Deserialize)]
struct Version {
    version: u32,
}

#[derive(Deserialize)]
struct Lockfile {
    #[serde(default)]
    manifest: Manifest,
    #[serde(default, rename = "package")]
    packages: Vec<Locked>,
}

/// Only what a workspace adds to its packages.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Manifest {
    members: Vec<String>,
    /// Of a root that is not a package.
    dependency_groups: BTreeMap<String, Vec<Asked>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Locked {
    name: String,
    /// There is none when the project works it out as it is built.
    version: Option<String>,
    source: Source,
    #[serde(default)]
    dependencies: Vec<Asked>,
    /// By extra.
    #[serde(default)]
    optional_dependencies: BTreeMap<String, Vec<Asked>>,
    /// By group.
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Vec<Asked>>,
}

#[derive(Deserialize)]
struct Asked {
    name: String,
    /// Only when there are several of that name, as `source`.
    version: Option<String>,
    source: Option<Source>,
    #[serde(default)]
    extra: Vec<String>,
}

/// Only one of its fields is there, but for a directory in what is downloaded.
#[derive(Deserialize, PartialEq)]
struct Source {
    registry: Option<String>,
    /// With its commit after `#`, and its directory in the query.
    git: Option<String>,
    url: Option<String>,
    path: Option<String>,
    directory: Option<String>,
    editable: Option<String>,
    r#virtual: Option<String>,
}

/// A package, and the extra of it that is asked for, or none.
type Node<'lockfile> = (usize, Option<&'lockfile str>);

const DEFAULT_REGISTRY: &str = "https://pypi.org/simple";

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let Version { version } = toml::from_str(text).map_err(|error| error.message().to_owned())?;
    if version != 1 {
        return Err(format!("sbomer reads version 1 of uv's lockfile, not {version}"));
    }
    let lockfile: Lockfile = toml::from_str(text).map_err(|error| error.message().to_owned())?;
    let own: Vec<usize> =
        (0..lockfile.packages.len()).filter(|index| lockfile.is_own(&lockfile.packages[*index])).collect();
    let mut shipped: Vec<Node> = own.iter().map(|index| (*index, None)).collect();
    let mut development = lockfile.nodes(lockfile.manifest.dependency_groups.values().flatten())?;
    for package in own.iter().map(|index| &lockfile.packages[*index]) {
        shipped.extend(
            lockfile.nodes(package.dependencies.iter().chain(package.optional_dependencies.values().flatten()))?,
        );
        development.extend(lockfile.nodes(package.dev_dependencies.values().flatten())?);
    }
    let direct: HashSet<usize> = shipped.iter().chain(&development).map(|(index, _)| *index).collect();
    let shipped = lockfile.reachable(shipped)?;
    let development = lockfile.reachable(development)?;
    for (index, locked) in lockfile.packages.iter().enumerate() {
        let only_development = development.contains(&index) && !shipped.contains(&index);
        packages.add(Package {
            direct: direct.contains(&index),
            scope: if only_development { Scope::Excluded } else { Scope::Required },
            ..lockfile.package(locked)?
        })?;
    }
    Ok(())
}

impl Lockfile {
    /// Whether it is of the project, and not only something that it takes from another directory.
    fn is_own(&self, package: &Locked) -> bool {
        self.manifest.members.contains(&package.name)
            || [&package.source.editable, &package.source.r#virtual].into_iter().flatten().any(|path| path == ".")
    }

    /// What is asked for: each package, and each of its extras.
    fn nodes<'this>(&'this self, asked: impl Iterator<Item = &'this Asked>) -> Result<Vec<Node<'this>>, String> {
        let mut nodes = Vec::new();
        for asked in asked {
            let index = self.locked(asked)?;
            nodes.push((index, None));
            nodes.extend(asked.extra.iter().map(|extra| (index, Some(extra.as_str()))));
        }
        Ok(nodes)
    }

    fn locked(&self, asked: &Asked) -> Result<usize, String> {
        let is_it = |package: &Locked| {
            package.name == asked.name
                && (asked.version.is_none() || asked.version == package.version)
                && asked.source.as_ref().is_none_or(|source| *source == package.source)
        };
        let mut found = self.packages.iter().enumerate().filter(|(_, package)| is_it(package));
        match (found.next(), found.next()) {
            (Some((index, _)), None) => Ok(index),
            (None, _) => Err(format!("`{}` is asked for and not in the lockfile", asked.name)),
            _ => Err(format!("`{}` is asked for, and several packages are that", asked.name)),
        }
    }

    fn reachable<'this>(&'this self, mut pending: Vec<Node<'this>>) -> Result<HashSet<usize>, String> {
        let mut reached: HashSet<Node> = HashSet::new();
        while let Some(node) = pending.pop() {
            if reached.insert(node) {
                let package = &self.packages[node.0];
                let asked = match node.1 {
                    None => Some(&package.dependencies),
                    // One that asks for nothing is not in the lockfile.
                    Some(extra) => package.optional_dependencies.get(extra),
                };
                pending.extend(self.nodes(asked.into_iter().flatten())?);
            }
        }
        Ok(reached.into_iter().map(|(index, _)| index).collect())
    }

    fn package(&self, locked: &Locked) -> Result<Package, String> {
        let mut needs = BTreeSet::new();
        let optional = locked.optional_dependencies.values().chain(locked.dev_dependencies.values()).flatten();
        for asked in locked.dependencies.iter().chain(optional) {
            needs.insert(self.packages[self.locked(asked)?].identity()?.purl);
        }
        let version = locked.version.as_deref();
        Ok(Package {
            needs,
            relations: Relations::Complete,
            ..Package::new(locked.identity()?, Kind::Library, &locked.name, version)
        })
    }
}

impl Locked {
    fn identity(&self) -> Result<Identity, String> {
        let origin = self.origin();
        let version = self.version.as_deref();
        let identity = origin.and_then(|origin| Identity::new("pypi", &self.name, version, &origin, &BTreeSet::new()));
        identity.map_err(|error| format!("`{}`: {error}", self.name))
    }

    fn origin(&self) -> Result<Origin<'_>, String> {
        let Source { registry, git, url, path, directory, editable, r#virtual } = &self.source;
        let local = path.as_ref().or(directory.as_ref()).or(editable.as_ref()).or(r#virtual.as_ref());
        Ok(if let Some(url) = registry {
            let is_default = url.trim_end_matches('/') == DEFAULT_REGISTRY;
            if is_default { Origin::Usual } else { Origin::Registry(Address::new(url)?) }
        } else if let Some(url) = git {
            let (repository, commit) = url.rsplit_once('#').ok_or("its git source has no commit")?;
            let query = repository.split_once('?').map_or("", |(_, query)| query);
            let path = query.split('&').find_map(|value| value.strip_prefix("subdirectory="));
            Origin::Git { address: Address::new(url)?, commit, path }
        } else if let Some(url) = url {
            Origin::Download(Address::new(url)?)
        } else if let Some(path) = local {
            Origin::Download(Address::new(&if path == "." { LOCAL.to_owned() } else { format!("file:{path}") })?)
        } else {
            return Err("sbomer does not know its source".to_owned());
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKFILE: &str = r#"version = 1
revision = 3
requires-python = ">=3.12"

[manifest]
members = ["app", "lib"]

[[package]]
name = "app"
version = "0.1.0"
source = { virtual = "." }
dependencies = [
    { name = "client", extra = ["fast"] },
    { name = "forked" },
    { name = "lib" },
    { name = "twice", version = "1.0.0", source = { registry = "https://pypi.org/simple" }, marker = "a" },
]

[package.optional-dependencies]
more = [{ name = "optional" }]

[package.dev-dependencies]
dev = [{ name = "client", extra = ["proxy"] }, { name = "tested" }]

[[package]]
name = "client"
version = "1.0.0"
source = { registry = "https://pypi.org/simple" }
sdist = { url = "https://files.example/client.tar.gz", hash = "sha256:01", size = 1 }
wheels = [{ url = "https://files.example/client.whl", hash = "sha256:02" }]

[package.optional-dependencies]
fast = [{ name = "for-fast" }]
proxy = [{ name = "for-proxy" }]

[[package]]
name = "for-fast"
version = "2.0.0"
source = { registry = "https://user:key9@pypi.example/simple?token=key9" }
wheels = [{ url = "https://files.example/fast.whl", hash = "sha256:03" }]

[[package]]
name = "for-proxy"
version = "3.0.0"
source = { url = "https://files.example/proxy.whl" }

[[package]]
name = "forked"
version = "4.0.0"
source = { git = "https://git.example/forked?subdirectory=a/b&rev=main#0123abc" }

[[package]]
name = "lib"
source = { editable = "packages/lib" }
dependencies = [{ name = "vendored" }]

[package.dev-dependencies]
dev = [{ name = "twice", version = "2.0.0", source = { registry = "https://pypi.org/simple" } }]

[[package]]
name = "optional"
version = "5.0.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "tested"
version = "6.0.0"
source = { registry = "https://pypi.org/simple" }
dependencies = [{ name = "optional" }]

[[package]]
name = "twice"
version = "1.0.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "twice"
version = "2.0.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "vendored"
version = "7.0.0"
source = { directory = "vendored" }
"#;

    fn read(text: &str) -> Result<Packages, String> {
        let mut packages = Packages::default();
        super::read(text, &mut packages).map(|()| packages)
    }

    #[test]
    fn what_ships_is_told_from_what_is_only_for_development() {
        let packages = read(LOCKFILE).unwrap();
        let read: Vec<_> =
            packages.iter().map(|package| (package.purl.as_str(), package.scope, package.direct)).collect();
        let for_fast = "pkg:pypi/for-fast@2.0.0?repository_url=https:%2F%2Fpypi.example%2Fsimple";
        assert_eq!(
            read,
            [
                ("pkg:pypi/app@0.1.0?download_url=file:%2F%2F.", Scope::Required, true),
                ("pkg:pypi/client@1.0.0", Scope::Required, true),
                (for_fast, Scope::Required, false),
                ("pkg:pypi/for-proxy@3.0.0?download_url=https:%2F%2Ffiles.example%2Fproxy.whl", Scope::Excluded, false),
                (
                    "pkg:pypi/forked@4.0.0?vcs_url=git%2Bhttps:%2F%2Fgit.example%2Fforked%400123abc%23a%2Fb",
                    Scope::Required,
                    true
                ),
                ("pkg:pypi/lib?download_url=file:packages%2Flib", Scope::Required, true),
                ("pkg:pypi/optional@5.0.0", Scope::Required, true),
                ("pkg:pypi/tested@6.0.0", Scope::Excluded, true),
                ("pkg:pypi/twice@1.0.0", Scope::Required, true),
                ("pkg:pypi/twice@2.0.0", Scope::Excluded, true),
                ("pkg:pypi/vendored@7.0.0?download_url=file:vendored", Scope::Required, true),
            ]
        );
    }

    #[test]
    fn a_package_has_its_relations_those_of_its_extras_included() {
        let packages = read(LOCKFILE).unwrap();
        let client = packages.iter().find(|package| package.name == "client").unwrap();
        let names: Vec<_> = client.needs.iter().map(|purl| &purl[..18]).collect();
        assert_eq!(names, ["pkg:pypi/for-fast@", "pkg:pypi/for-proxy"]);
        assert!(packages.iter().all(|package| package.relations == Relations::Complete));
    }

    #[test]
    fn the_groups_of_a_workspace_with_no_package_at_its_root_are_for_development() {
        let text = LOCKFILE.replace(
            "members = [\"app\", \"lib\"]",
            "members = [\"lib\"]\n[manifest.dependency-groups]\ndev = [{ name = \"tested\", specifier = \">=6\" }]",
        );
        let packages = read(&text.replace("{ virtual = \".\" }", "{ directory = \"app\" }")).unwrap();
        let tested = packages.iter().find(|package| package.name == "tested").unwrap();
        assert_eq!((tested.scope, tested.direct), (Scope::Excluded, true));
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        for (from, to, reason) in [
            ("version = 1\n", "version = 2\n", "sbomer reads version 1 of uv's lockfile, not 2"),
            ("{ name = \"forked\" }", "{ name = \"other\" }", "`other` is asked for and not in the lockfile"),
            ("{ name = \"forked\" }", "{ name = \"twice\" }", "`twice` is asked for, and several packages are that"),
            ("{ directory = \"vendored\" }", "{ floppy = \"a\" }", "`vendored`: sbomer does not know its source"),
            ("#0123abc", "", "`forked`: its git source has no commit"),
        ] {
            let error = read(&LOCKFILE.replacen(from, to, 1)).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }
}
