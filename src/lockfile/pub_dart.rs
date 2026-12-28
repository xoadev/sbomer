//! `pubspec.lock`, of Dart and Flutter. It has no version of its own format, and no relations.

use crate::package::{self, Hash, Kind, Package, Packages, Scope};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Lockfile {
    packages: BTreeMap<String, Locked>,
    #[serde(default)]
    sdks: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Locked {
    dependency: String,
    source: String,
    description: Description,
    version: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Description {
    /// The SDK a package comes with.
    Sdk(String),
    Origin(Origin),
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
struct Origin {
    sha256: Option<String>,
    url: Option<String>,
    path: Option<String>,
    resolved_ref: Option<String>,
}

/// What pub writes for the packages of an SDK, which have no version of their own.
const NO_VERSION: &str = "0.0.0";

const DEFAULT_REGISTRIES: [&str; 2] = ["https://pub.dev", "https://pub.dartlang.org"];

static EXACT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\d+\.\d+(?:[-+.][\w.+-]+)?$").expect("a fixed expression"));

pub fn read(text: &str, named: &HashMap<String, String>, packages: &mut Packages) -> Result<(), String> {
    let lockfile: Lockfile = serde_saphyr::from_str(text).map_err(|error| error.without_snippet().to_string())?;
    let sdk_version = |sdk: &str| {
        let written = [lockfile.sdks.get(sdk), named.get(sdk)];
        written.into_iter().flatten().map(String::as_str).find(|version| EXACT.is_match(version))
    };
    for (name, locked) in &lockfile.packages {
        let read = locked.read(name, sdk_version).map_err(|error| format!("`{name}`: {error}"))?;
        packages.add(read);
    }
    Ok(())
}

impl Locked {
    fn read<'version>(
        &'version self,
        name: &str,
        sdk_version: impl Fn(&str) -> Option<&'version str>,
    ) -> Result<Package, String> {
        let (direct, scope) = match self.dependency.as_str() {
            "direct main" | "direct overridden" => (true, Scope::Required),
            "direct dev" => (true, Scope::Excluded),
            // It may be only for development, and nothing says so.
            "transitive" => (false, Scope::Required),
            other => return Err(format!("sbomer does not know the dependency `{other}`")),
        };
        let mut version = Some(self.version.as_str());
        let origin = match (self.source.as_str(), &self.description) {
            ("hosted", Description::Origin(Origin { url: Some(url), .. })) => {
                let is_default = DEFAULT_REGISTRIES.contains(&url.trim_end_matches('/'));
                (!is_default).then(|| ("repository_url", url.clone()))
            }
            ("git", Description::Origin(Origin { url: Some(url), resolved_ref: Some(commit), path, .. })) => {
                let path = path.as_deref().filter(|path| *path != ".").map(|path| format!("#{path}"));
                Some(("vcs_url", format!("git+{url}@{commit}{}", path.unwrap_or_default())))
            }
            ("path", Description::Origin(Origin { path: Some(path), .. })) => {
                Some(("download_url", format!("file:{path}")))
            }
            ("sdk", Description::Sdk(sdk)) => {
                if self.version == NO_VERSION {
                    version = sdk_version(sdk);
                }
                None
            }
            (source, _) => return Err(format!("sbomer does not know the source `{source}`, or how it is described")),
        };
        let qualifiers: Vec<_> = origin.iter().map(|(key, value)| (*key, value.as_str())).collect();
        let purl = package::purl("pub", name, version, &qualifiers)?;
        let hash = match &self.description {
            Description::Origin(Origin { sha256: Some(hex), .. }) if !hex.is_empty() => Some(Hash::sha256(hex)),
            _ => None,
        };
        let package = Package::new(purl, Kind::Library, name, version);
        Ok(Package { direct, scope, hashes: hash.into_iter().collect(), ..package })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::Relations;

    const LOCKFILE: &str = r#"packages:
  asked:
    dependency: "direct main"
    description: {name: asked, sha256: "0102", url: "https://pub.dev"}
    source: hosted
    version: "1.0.0"
  flutter:
    dependency: "direct main"
    description: flutter
    source: sdk
    version: "0.0.0"
  forked:
    dependency: "direct overridden"
    description: {path: "packages/forked", ref: HEAD, resolved-ref: "0123abc", url: "https://git.example/a.git"}
    source: git
    version: "2.0.0"
  local:
    dependency: transitive
    description: {path: "../local", relative: true}
    source: path
    version: "3.0.0"
  mirrored:
    dependency: transitive
    description: {name: mirrored, sha256: "03", url: "https://pub.example"}
    source: hosted
    version: "4.0.0"
  tested:
    dependency: "direct dev"
    description: {name: tested, sha256: "04", url: "https://pub.dev"}
    source: hosted
    version: "5.0.0"
sdks:
  dart: ">=3.0.0 <4.0.0"
  flutter: ">=7.0.0"
"#;

    fn read(text: &str, named: &[(&str, &str)]) -> Result<Packages, String> {
        let named = named.iter().map(|(name, version)| ((*name).to_owned(), (*version).to_owned())).collect();
        let mut packages = Packages::default();
        super::read(text, &named, &mut packages).map(|()| packages)
    }

    #[test]
    fn every_package_is_read_and_only_what_is_known_to_be_for_development_is_excluded() {
        let packages = read(LOCKFILE, &[]).unwrap();
        let read: Vec<_> = packages
            .iter()
            .map(|package| (package.purl.as_str(), package.scope, package.direct, package.hashes.len()))
            .collect();
        let git = "pkg:pub/forked@2.0.0?vcs_url=git%2Bhttps:%2F%2Fgit.example%2Fa.git%400123abc%23packages%2Fforked";
        assert_eq!(
            read,
            [
                ("pkg:pub/asked@1.0.0", Scope::Required, true, 1),
                ("pkg:pub/flutter", Scope::Required, true, 0),
                (git, Scope::Required, true, 0),
                ("pkg:pub/local@3.0.0?download_url=file:..%2Flocal", Scope::Required, false, 0),
                ("pkg:pub/mirrored@4.0.0?repository_url=https:%2F%2Fpub.example", Scope::Required, false, 1),
                ("pkg:pub/tested@5.0.0", Scope::Excluded, true, 1),
            ]
        );
        assert!(packages.iter().all(|package| package.relations == Relations::Unknown));
    }

    #[test]
    fn a_package_of_an_sdk_has_the_version_of_the_sdk() {
        let version = |text: &str, named: &[(&str, &str)]| {
            let packages = read(text, named).unwrap();
            packages.iter().find(|package| package.name == "flutter").unwrap().version.clone()
        };
        let exact = LOCKFILE.replace(">=7.0.0", "7.8.9");
        assert_eq!(version(&exact, &[("flutter", "7.8.8")]).as_deref(), Some("7.8.9"));
        assert_eq!(version(LOCKFILE, &[("flutter", "7.8.8")]).as_deref(), Some("7.8.8"));
        assert_eq!(version(LOCKFILE, &[("flutter", "stable")]), None);
        assert_eq!(version(LOCKFILE, &[]), None);
        assert_eq!(version(&LOCKFILE.replace("\"0.0.0\"", "\"0.1.0\""), &[]).as_deref(), Some("0.1.0"));
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        for (from, to, reason) in [
            ("source: git", "source: floppy", "`forked`: sbomer does not know the source `floppy`"),
            ("\"direct dev\"", "\"direct test\"", "`tested`: sbomer does not know the dependency `direct test`"),
            ("packages:\n", "modules:\n", "packages"),
        ] {
            let error = read(&LOCKFILE.replace(from, to), &[]).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }
}
