//! `deno.lock`, versions 4 and 5. It does not tell what is only for development apart, so everything is required.

use crate::address::Address;
use crate::package::{Hash, Identity, Kind, Origin, Package, Packages, Relations};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Lockfile {
    /// What is asked for (`jsr:@a/b@^1.0.0`) and the version it gets, with its peers.
    #[serde(default)]
    specifiers: BTreeMap<String, String>,
    #[serde(default)]
    jsr: BTreeMap<String, Jsr>,
    #[serde(default)]
    npm: BTreeMap<String, Npm>,
    /// Each file imported by its URL, and its hash.
    #[serde(default)]
    remote: BTreeMap<String, String>,
    #[serde(default)]
    workspace: Workspace,
}

#[derive(Deserialize)]
struct Jsr {
    /// Of the version's manifest, which has the hash of each file.
    integrity: String,
    #[serde(default)]
    dependencies: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Npm {
    integrity: Option<String>,
    dependencies: Vec<String>,
    optional_dependencies: Vec<String>,
    /// Only when it is not where the registry has it.
    tarball: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Workspace {
    #[serde(flatten)]
    root: Member,
    members: BTreeMap<String, Member>,
    /// Directories that take the place of packages.
    links: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Member {
    dependencies: Vec<String>,
    package_json: PackageJson,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PackageJson {
    dependencies: Vec<String>,
}

/// `<module>@<version>/<file>`, as deno.land, esm.sh or jsDelivr write it.
static VERSIONED: LazyLock<Regex> = LazyLock::new(|| pattern(r"^https?://([^/?]+/(?:[^?]*?[^/?@])?)@([^/?@]+)"));
/// GitHub's own files, whose reference has no `@`. A branch is not a version, so only a tag with a number or a commit is.
static GITHUB_FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^https://raw\.githubusercontent\.com/([^/]+/[^/]+)/(?:refs/tags/)?(v?\d[^/]*|[0-9a-f]{40})/")
});

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("a fixed expression")
}

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Version {
        version: String,
    }
    let Version { version } = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if !["4", "5"].contains(&version.as_str()) {
        return Err(format!("sbomer reads versions 4 and 5 of Deno's lockfile, not {version}"));
    }
    let lockfile: Lockfile = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let direct = lockfile.direct()?;
    for (key, jsr) in &lockfile.jsr {
        let needs = jsr.dependencies.iter().map(|asked| lockfile.purl_of(lockfile.specifier(asked)?));
        let (name, version) = split(key)?;
        let identity = jsr_identity(key)?;
        packages.add(Package {
            direct: direct.contains(&identity.purl),
            hashes: BTreeSet::from([Hash::sha256(&jsr.integrity)]),
            needs: needs.collect::<Result<_, _>>()?,
            relations: Relations::Complete,
            ..Package::new(identity, Kind::Library, name, Some(version))
        })?;
    }
    for (key, npm) in &lockfile.npm {
        let needs = npm.dependencies.iter().chain(&npm.optional_dependencies);
        let needs = needs.map(|asked| Ok(lockfile.npm_identity(lockfile.npm_key(asked)?)?.purl));
        let (name, version) = split(key)?;
        let identity = lockfile.npm_identity(key)?;
        packages.add(Package {
            direct: direct.contains(&identity.purl),
            hashes: npm.hashes(key)?,
            needs: needs.collect::<Result<_, String>>()?,
            relations: Relations::Complete,
            ..Package::new(identity, Kind::Library, name, Some(version))
        })?;
    }
    for (index, (url, hash)) in lockfile.remote.iter().enumerate() {
        let read = Address::new(url).and_then(|address| packages.add(remote(&address, hash)?));
        read.map_err(|error| format!("the address number {} of `remote`: {error}", index + 1))?;
    }
    packages.direct_is_partial |= !lockfile.workspace.links.is_empty();
    Ok(())
}

impl Lockfile {
    /// The purls of what the project asks for: what its configuration says, and every specifier that no package of
    /// JSR asks for, which is then an import of its code.
    fn direct(&self) -> Result<HashSet<String>, String> {
        let from_packages = self.jsr.values().flat_map(|jsr| &jsr.dependencies).map(|asked| self.specifier(asked));
        let from_packages: HashSet<&str> = from_packages.collect::<Result<_, _>>()?;
        let members = std::iter::once(&self.workspace.root).chain(self.workspace.members.values());
        let configured = members.flat_map(|member| member.dependencies.iter().chain(&member.package_json.dependencies));
        // One that no code imports yet has no version, and is in none of the lists.
        let configured = configured.filter_map(|asked| self.specifiers.get_key_value(asked)).map(|(asked, _)| asked);
        let imported = self.specifiers.keys().filter(|asked| !from_packages.contains(asked.as_str()));
        configured.chain(imported).map(|asked| self.purl_of(asked)).collect()
    }

    /// The whole specifier that a package of JSR asks for. It is written without its version when there is only one.
    fn specifier(&self, asked: &str) -> Result<&str, String> {
        if let Some((specifier, _)) = self.specifiers.get_key_value(asked) {
            return Ok(specifier);
        }
        let mut of_that_name = self
            .specifiers
            .keys()
            .filter(|specifier| specifier.strip_prefix(asked).is_some_and(|version| version.starts_with('@')));
        match (of_that_name.next(), of_that_name.next()) {
            (Some(specifier), None) => Ok(specifier),
            _ => Err(format!("`{asked}` is asked for and not in `specifiers`")),
        }
    }

    /// The package that a whole specifier gets.
    fn purl_of(&self, specifier: &str) -> Result<String, String> {
        let version = &self.specifiers[specifier];
        let missing = || format!("`{specifier}` {version} is asked for and not in the lockfile");
        let (registry, asked) = specifier.split_once(':').ok_or_else(missing)?;
        let asked = asked.trim_start_matches('/');
        let name = split(asked).map_or(asked, |(name, _)| name);
        let key = format!("{name}@{version}");
        match registry {
            "jsr" if self.jsr.contains_key(&key) => Ok(jsr_identity(&key)?.purl),
            "npm" if self.npm.contains_key(&key) => Ok(self.npm_identity(&key)?.purl),
            _ => Err(missing()),
        }
    }

    /// The key of what an npm package asks for: `name`, when there is only one, `name@version`, with its peers, or
    /// `alias@npm:` and any of them.
    fn npm_key(&self, asked: &str) -> Result<&str, String> {
        let real = asked.split_once("@npm:").map_or(asked, |(_, real)| real);
        if let Some((key, _)) = self.npm.get_key_value(real) {
            return Ok(key);
        }
        let mut of_that_name = self.npm.keys().filter(|key| split(key).is_ok_and(|(name, _)| name == real));
        match (of_that_name.next(), of_that_name.next()) {
            (Some(key), None) => Ok(key),
            _ => Err(format!("`{asked}` is asked for and not in `npm`")),
        }
    }

    fn npm_identity(&self, key: &str) -> Result<Identity, String> {
        let (name, version) = split(key)?;
        let npm = &self.npm[key];
        let tarball = npm.tarball.as_deref().map(Address::new).transpose()?;
        let origin = tarball.map_or(Origin::Usual, Origin::Download);
        Identity::new("npm", name, Some(version), &origin, &npm.hashes(key)?)
    }
}

impl Npm {
    fn hashes(&self, key: &str) -> Result<BTreeSet<Hash>, String> {
        let hashes = self.integrity.as_deref().map(Hash::from_integrity).transpose();
        Ok(hashes.map_err(|error| format!("`{key}`: {error}"))?.unwrap_or_default())
    }
}

/// The name and version of a key, without the peers that follow them: `a@1.0.0_b@2.0.0`.
fn split(key: &str) -> Result<(&str, &str), String> {
    let at = key.get(1..).and_then(|rest| rest.find('@')).map(|at| at + 1);
    let at = at.ok_or_else(|| format!("`{key}` is not the name and version of a package"))?;
    Ok((&key[..at], key[at + 1..].split('_').next().unwrap_or_default()))
}

/// JSR has no type of its own in the specification.
fn jsr_identity(key: &str) -> Result<Identity, String> {
    let (name, version) = split(key)?;
    let origin = Origin::Registry(Address::new("https://jsr.io")?);
    Identity::new("generic", name, Some(version), &origin, &BTreeSet::new())
}

/// The module that a file is of, which many share: none of their hashes is the module's. One whose URL has no version is
/// a module by itself.
fn remote(address: &Address, hash: &str) -> Result<Package, String> {
    let url = address.as_str();
    let module = |kind: &str, path: &str, origin: &Origin, name: &str, version: &str| {
        let identity = Identity::new(kind, path, Some(version), origin, &BTreeSet::new())?;
        Ok(Package { direct: true, ..Package::new(identity, Kind::Library, name, Some(version)) })
    };
    if let Some(file) = GITHUB_FILE.captures(url) {
        let (_, [repository, reference]) = file.extract();
        return module("github", repository, &Origin::Usual, &format!("github.com/{repository}"), reference);
    }
    if let Some(file) = VERSIONED.captures(url) {
        let (matched, [name, version]) = file.extract();
        let origin = Origin::Download(Address::new(matched)?);
        return match name.strip_prefix("cdn.jsdelivr.net/gh/") {
            Some(repository) => module("github", repository, &origin, name, version),
            None => module("generic", name, &origin, name, version),
        };
    }
    let name = url.split_once("://").map_or(url, |(_, rest)| rest).trim_end_matches('/');
    let hashes = BTreeSet::from([Hash::sha256(hash)]);
    let identity = Identity::new("generic", name, None, &Origin::Download(address.clone()), &hashes)?;
    Ok(Package { direct: true, hashes, ..Package::new(identity, Kind::Library, name, None) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKFILE: &str = r#"{
  "version": "5",
  "specifiers": {
    "jsr:@a/imported@1": "1.0.0",
    "jsr:@a/inner@^2.0.0": "2.1.0",
    "npm:alone@3": "3.0.0",
    "npm:peered@4.0.0": "4.0.0_alone@3.0.0"
  },
  "jsr": {
    "@a/imported@1.0.0": {"integrity": "01", "dependencies": ["jsr:@a/inner", "npm:alone@3"]},
    "@a/inner@2.1.0": {"integrity": "02"}
  },
  "npm": {
    "alone@3.0.0": {"integrity": "sha512-AQI=", "dependencies": ["old@npm:twice@5.0.0"]},
    "peered@4.0.0_alone@3.0.0": {
      "integrity": "sha512-AQI=",
      "dependencies": ["alone", "twice@6.0.0"],
      "optionalDependencies": ["@b/native"]
    },
    "@b/native@7.0.0": {"integrity": "sha512-AQI=", "tarball": "https://npm.example/native.tgz"},
    "twice@5.0.0": {"integrity": "sha512-AQI="},
    "twice@6.0.0": {"integrity": "sha512-AQI="}
  },
  "remote": {
    "https://cdn.jsdelivr.net/gh/c/dom@0.1.0/build/a.js": "03",
    "https://mod.example/std@0.2.0/path/a.ts": "04",
    "https://mod.example/std@0.2.0/path/b.ts": "05",
    "https://mod.example/std@0.3.0/path/a.ts": "06",
    "https://mod.example/loose.ts?x=1": "07",
    "https://raw.githubusercontent.com/d/tool/main/a.ts": "09",
    "https://raw.githubusercontent.com/d/tool/v1.2.3/a.ts": "08"
  },
  "workspace": {"dependencies": ["jsr:@a/inner@^2.0.0", "npm:unused@1"]}
}"#;

    fn read(text: &str) -> Result<Packages, String> {
        let mut packages = Packages::default();
        super::read(text, &mut packages).map(|()| packages)
    }

    #[test]
    fn every_package_is_read_with_its_relations() {
        let packages = read(LOCKFILE).unwrap();
        let read: Vec<_> = packages
            .iter()
            .filter(|package| package.relations == Relations::Complete)
            .map(|package| {
                let needs: Vec<_> = package.needs.iter().map(String::as_str).collect();
                (package.purl.as_str(), package.direct, needs, package.hashes.len())
            })
            .collect();
        let inner = "pkg:generic/%40a/inner@2.1.0?repository_url=https:%2F%2Fjsr.io";
        let native = "pkg:npm/%40b/native@7.0.0?download_url=https:%2F%2Fnpm.example%2Fnative.tgz";
        let (alone, five, six) = ("pkg:npm/alone@3.0.0", "pkg:npm/twice@5.0.0", "pkg:npm/twice@6.0.0");
        let imported = "pkg:generic/%40a/imported@1.0.0?repository_url=https:%2F%2Fjsr.io";
        assert_eq!(
            read,
            [
                (imported, true, vec![inner, alone], 1),
                (inner, true, vec![], 1),
                (native, false, vec![], 1),
                (alone, false, vec![five], 1),
                ("pkg:npm/peered@4.0.0", true, vec![native, alone, six], 1),
                (five, false, vec![], 1),
                (six, false, vec![], 1),
            ]
        );
    }

    #[test]
    fn what_is_imported_by_url_is_one_package_per_module_and_version() {
        let packages = read(LOCKFILE).unwrap();
        let modules = packages.iter().filter(|package| package.relations == Relations::Unknown);
        let modules: Vec<_> = modules.map(|package| (package.purl.as_str(), package.hashes.len())).collect();
        assert_eq!(
            modules,
            [
                (
                    "pkg:generic/mod.example/loose.ts?checksum=sha256:07&download_url=https:%2F%2Fmod.example%2Floose.ts",
                    1
                ),
                ("pkg:generic/mod.example/std@0.2.0?download_url=https:%2F%2Fmod.example%2Fstd%400.2.0", 0),
                ("pkg:generic/mod.example/std@0.3.0?download_url=https:%2F%2Fmod.example%2Fstd%400.3.0", 0),
                (
                    "pkg:generic/raw.githubusercontent.com/d/tool/main/a.ts\
                     ?download_url=https:%2F%2Fraw.githubusercontent.com%2Fd%2Ftool%2Fmain%2Fa.ts",
                    1,
                ),
                ("pkg:github/c/dom@0.1.0?download_url=https:%2F%2Fcdn.jsdelivr.net%2Fgh%2Fc%2Fdom%400.1.0", 0),
                ("pkg:github/d/tool@v1.2.3", 0),
            ]
        );
    }

    #[test]
    fn a_linked_directory_is_not_complete() {
        assert!(!read(LOCKFILE).unwrap().direct_is_partial);
        let linked = LOCKFILE.replace("\"workspace\": {", "\"workspace\": {\"links\": {\"npm:alone@3\": {}}, ");
        assert!(read(&linked).unwrap().direct_is_partial);
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        for (from, to, reason) in [
            ("\"version\": \"5\"", "\"version\": \"3\"", "versions 4 and 5 of Deno's lockfile, not 3"),
            ("\"jsr:@a/inner\"", "\"jsr:@a/other\"", "`jsr:@a/other` is asked for and not in `specifiers`"),
            ("\"alone\", ", "\"twice\", ", "`twice` is asked for and not in `npm`"),
            ("\"3.0.0\",", "\"3.0.1\",", "`npm:alone@3` 3.0.1 is asked for and not in the lockfile"),
        ] {
            let error = read(&LOCKFILE.replace(from, to)).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }
}
