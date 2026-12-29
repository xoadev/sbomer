//! `Package.resolved`, of Swift Package Manager, versions 1 to 3. It has neither relations nor hashes, and does not say
//! which packages the project asks for itself.

use crate::address::Address;
use crate::package::{Identity, Kind, Origin, Package, Packages};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Version {
    version: u32,
}

#[derive(Deserialize)]
struct First {
    object: Pins,
}

#[derive(Deserialize)]
struct Pins {
    pins: Vec<Pin>,
}

#[derive(Deserialize)]
struct Pin {
    #[serde(alias = "package")]
    identity: String,
    /// Version 1 only has what comes from git.
    #[serde(default = "from_git")]
    kind: String,
    #[serde(alias = "repositoryURL")]
    location: String,
    state: State,
}

fn from_git() -> String {
    "remoteSourceControl".to_owned()
}

#[derive(Deserialize)]
struct State {
    /// There is none for a branch or a revision.
    version: Option<String>,
    revision: Option<String>,
}

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let invalid = |error: serde_json::Error| error.to_string();
    let Version { version } = serde_json::from_str(text).map_err(invalid)?;
    let Pins { pins } = match version {
        1 => serde_json::from_str::<First>(text).map_err(invalid)?.object,
        2 | 3 => serde_json::from_str(text).map_err(invalid)?,
        _ => return Err(format!("sbomer reads versions 1 to 3 of Swift's Package.resolved, not {version}")),
    };
    // Nothing says which ones the project asks for.
    packages.direct_is_partial |= !pins.is_empty();
    for pin in &pins {
        let read = pin.read().and_then(|package| packages.add(package));
        read.map_err(|error| format!("`{}`: {error}", pin.identity))?;
    }
    Ok(())
}

impl Pin {
    fn read(&self) -> Result<Package, String> {
        let State { version, revision } = &self.state;
        let version = version.as_deref().or(revision.as_deref()).ok_or("it has neither a version nor a revision")?;
        let local = revision
            .as_deref()
            .map(|commit| Ok::<_, String>(Origin::Git { address: Address::new(&self.location)?, commit, path: None }));
        let (kind, path, origin) = match self.kind.as_str() {
            "remoteSourceControl" => {
                let address = Address::new(&self.location)?;
                match address.host().zip(address.path()) {
                    Some((host, path)) => {
                        ("swift", format!("{}/{}", host.to_lowercase(), path.trim_end_matches(".git")), Origin::Usual)
                    }
                    None => ("generic", self.identity.clone(), local.transpose()?.unwrap_or(Origin::Usual)),
                }
            }
            "localSourceControl" => ("generic", self.identity.clone(), local.transpose()?.unwrap_or(Origin::Usual)),
            // `scope.name`, and nothing says which registry.
            "registry" => ("generic", self.identity.clone(), Origin::Usual),
            other => return Err(format!("sbomer does not know the kind `{other}`")),
        };
        let identity = Identity::new(kind, &path, Some(version), &origin, &BTreeSet::new())?;
        Ok(Package { direct: true, ..Package::new(identity, Kind::Library, &self.identity, Some(version)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::Relations;

    const FIRST: &str = r#"{
  "object": {"pins": [
    {"package": "Exact", "repositoryURL": "https://git.example/acme/exact.git",
     "state": {"branch": null, "revision": "0123", "version": "1.2.3"}},
    {"package": "Branch", "repositoryURL": "git@git.example:acme/branch.git",
     "state": {"branch": "main", "revision": "4567", "version": null}},
    {"package": "Revision", "repositoryURL": "https://user:key9@Git.Example/acme/group/revision",
     "state": {"branch": null, "revision": "89ab", "version": null}}
  ]},
  "version": 1
}"#;

    /// Of version 2, which version 3 only adds a hash to.
    const LATER: &str = r#"{
  "pins": [
    {"identity": "exact", "kind": "remoteSourceControl", "location": "https://git.example/acme/exact.git",
     "state": {"revision": "0123", "version": "1.2.3"}},
    {"identity": "branch", "kind": "remoteSourceControl", "location": "git@git.example:acme/branch.git",
     "state": {"branch": "main", "revision": "4567"}},
    {"identity": "revision", "kind": "remoteSourceControl", "location": "https://user:key9@git.example/acme/group/revision",
     "state": {"revision": "89ab"}}
  ],
  "version": 2
}"#;

    fn read(text: &str) -> Result<Packages, String> {
        Packages::read_by(super::read, text)
    }

    #[test]
    fn every_version_of_the_format_is_read() {
        let third = LATER.replace("\"version\": 2", "\"originHash\": \"cdef\", \"version\": 3");
        for text in [FIRST, LATER, &third] {
            let packages = read(text).unwrap();
            let purls: Vec<_> = packages.iter().map(|package| package.purl.as_str()).collect();
            assert_eq!(
                purls,
                [
                    "pkg:swift/git.example/acme/branch@4567",
                    "pkg:swift/git.example/acme/exact@1.2.3",
                    "pkg:swift/git.example/acme/group/revision@89ab",
                ]
            );
            assert!(packages.direct_is_partial);
            assert!(packages.iter().all(|package| package.direct && package.relations == Relations::Unknown));
        }
    }

    #[test]
    fn a_local_repository_and_a_registry_are_read_too() {
        let local = LATER.replacen("remoteSourceControl", "localSourceControl", 1);
        let local = local.replace("https://git.example/acme/exact.git", "/home/key9/exact");
        let registry = local.replace(
            "\"kind\": \"remoteSourceControl\", \"location\": \"git@git.example:acme/branch.git\"",
            "\"kind\": \"registry\", \"location\": \"\"",
        );
        let packages = read(&registry.replace("\"branch\", ", "\"acme.branch\", ")).unwrap();
        let purls: Vec<_> = packages.iter().map(|package| package.purl.as_str()).collect();
        assert_eq!(
            purls[..2],
            ["pkg:generic/acme.branch@4567", "pkg:generic/exact@1.2.3?vcs_url=git%2Bfile:%2F%2F.%400123"]
        );
    }

    #[test]
    fn a_repository_with_no_path_is_known_by_its_name() {
        let packages = read(&LATER.replacen("https://git.example/acme/exact.git", "https://git.example", 1)).unwrap();
        let purl = "pkg:generic/exact@1.2.3?vcs_url=git%2Bhttps:%2F%2Fgit.example%400123";
        assert!(packages.iter().any(|package| package.purl == purl));
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        for (from, to, reason) in [
            ("\"version\": 2", "\"version\": 4", "versions 1 to 3 of Swift's Package.resolved, not 4"),
            ("remoteSourceControl", "floppy", "`exact`: sbomer does not know the kind `floppy`"),
            ("\"revision\": \"89ab\"", "\"branch\": \"main\"", "`revision`: it has neither a version nor a revision"),
            ("https://git.example/acme/exact.git", "https://user:s3/key9@git.example", "`exact`: it has an address"),
        ] {
            let error = read(&LATER.replacen(from, to, 1)).err().unwrap();
            assert!(error.contains(reason) && !error.contains("key9"), "{error}");
        }
    }
}
