//! An SBOM in CycloneDX JSON of what built a component, from whoever writes it. None of what it has is in the component,
//! so nothing that it says of a package is said of one that ships.

use crate::address::{self, Address};
use crate::package::{self, Hash, Identity, Kind, Package, Packages, Scope};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Those with components in JSON, which have been written alike in all of them.
const VERSIONS: [&str; 6] = ["1.2", "1.3", "1.4", "1.5", "1.6", "1.7"];

/// The types of component that CycloneDX has and sbomer has no kind of its own for.
const OTHER_TYPES: [&str; 10] = [
    "cryptographic-asset",
    "data",
    "device",
    "device-driver",
    "file",
    "firmware",
    "framework",
    "machine-learning-model",
    "operating-system",
    "platform",
];

const HASH_ALGORITHMS: [&str; 12] = [
    "BLAKE2b-256",
    "BLAKE2b-384",
    "BLAKE2b-512",
    "BLAKE3",
    "MD5",
    "SHA-1",
    "SHA-256",
    "SHA-384",
    "SHA-512",
    "SHA3-256",
    "SHA3-384",
    "SHA3-512",
];

/// How many digits a hash can have, for CycloneDX.
const HASH_LENGTHS: [usize; 5] = [32, 40, 64, 96, 128];

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    read_as_written(text, packages).map_err(address::message)
}

fn read_as_written(text: &str, packages: &mut Packages) -> Result<(), String> {
    let document: Value =
        serde_json::from_str(text).map_err(|error| format!("it is not an SBOM in CycloneDX JSON: {error}"))?;
    if document["bomFormat"] != "CycloneDX" {
        return Err("it is not an SBOM in CycloneDX JSON: its `bomFormat` does not say so".to_owned());
    }
    match document["specVersion"].as_str() {
        Some(version) if VERSIONS.contains(&version) => {}
        Some(version) => return Err(format!("sbomer reads CycloneDX {}, not {version}", VERSIONS.join(", "))),
        None => return Err("it has no `specVersion`".to_owned()),
    }
    read_components(&document, "", packages)
}

/// The components of a document or of another component, whose place in the file is `within`.
fn read_components(parent: &Value, within: &str, packages: &mut Packages) -> Result<(), String> {
    for (index, component) in list(parent, "components").map_err(|error| place(within, &error))?.iter().enumerate() {
        let within = format!("{within}/components/{index}");
        packages.add_builder(read_component(component).map_err(|error| place(&within, &error))?);
        read_components(component, &within, packages)?;
    }
    Ok(())
}

fn place(within: &str, error: &str) -> String {
    if within.is_empty() { error.to_owned() } else { format!("{within}: {error}") }
}

/// A list that may not be there.
fn list<'value>(parent: &'value Value, name: &str) -> Result<&'value [Value], String> {
    match &parent[name] {
        Value::Null => Ok(&[]),
        Value::Array(values) => Ok(values),
        _ => Err(format!("its `{name}` is not a list")),
    }
}

/// A text that may not be there. An empty one says nothing.
fn text<'value>(object: &'value Map<String, Value>, name: &str) -> Result<Option<&'value str>, String> {
    match object.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str()).filter(|text| !text.is_empty())),
        Some(_) => Err(format!("its `{name}` is not text")),
    }
}

fn read_component(component: &Value) -> Result<Package, String> {
    let object = component.as_object().ok_or("it is not a component")?;
    let name = text(object, "name")?.and_then(address::name).ok_or("it has no `name`")?;
    let group = text(object, "group")?;
    let version = text(object, "version")?;
    for (field, is_wrong) in [
        ("name", address::is_private(name)),
        ("group", group.is_some_and(address::is_private)),
        // An address there is written without its secrets.
        ("version", version.is_some_and(address::is_machine_path)),
    ] {
        if is_wrong {
            return Err(format!("its `{field}` is an address or a path, which is not written here"));
        }
    }
    let name = group.map_or(name.to_owned(), |group| format!("{group}/{name}"));
    let version = version.map(address::version).transpose()?;
    let purl = match text(object, "purl")? {
        Some(purl) => package::without_secrets(purl)?,
        None => package::purl("generic", &name, version.as_deref(), &[])?,
    };
    let kind = match text(object, "type")? {
        Some("library") => Kind::Library,
        Some("container") => Kind::Image,
        other => {
            let other = OTHER_TYPES.into_iter().find(|kind| Some(*kind) == other);
            other.map_or(Kind::Program, Kind::Other)
        }
    };
    Ok(Package {
        direct: true,
        scope: Scope::Excluded,
        downloads: downloads(component)?,
        ..Package::new(Identity::known(purl), kind, &name, version.as_deref())
    })
}

/// Its `distribution` references, each with the hashes of what it gives.
fn downloads(component: &Value) -> Result<BTreeMap<String, BTreeSet<Hash>>, String> {
    let mut downloads: BTreeMap<String, BTreeSet<Hash>> = BTreeMap::new();
    for reference in
        list(component, "externalReferences")?.iter().filter(|reference| reference["type"] == "distribution")
    {
        let url = reference["url"].as_str().ok_or("its `distribution` reference has no `url`")?;
        let hashes = list(reference, "hashes")?.iter().map(read_hash).collect::<Result<Vec<_>, _>>()?;
        downloads.entry(Address::new(url)?.to_string()).or_default().extend(hashes);
    }
    Ok(downloads)
}

fn read_hash(hash: &Value) -> Result<Hash, String> {
    let written = hash["alg"].as_str().ok_or("a hash has no `alg`")?;
    let algorithm = HASH_ALGORITHMS.into_iter().find(|algorithm| *algorithm == written);
    let algorithm = algorithm.ok_or_else(|| format!("sbomer does not know the hash `{written}`"))?;
    let hex = hash["content"]
        .as_str()
        .filter(|hex| HASH_LENGTHS.contains(&hex.len()) && hex.chars().all(|digit| digit.is_ascii_hexdigit()));
    let hex = hex.ok_or_else(|| format!("its {algorithm} is not one"))?;
    Ok(Hash { algorithm, hex: hex.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONES: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn read(components: &str) -> Result<Packages, String> {
        let text = format!(r#"{{"bomFormat": "CycloneDX", "specVersion": "1.6", "components": [{components}]}}"#);
        Packages::read_by(super::read, &text)
    }

    #[test]
    fn every_component_is_read_with_those_inside_and_none_ships() {
        let packages = read(
            r#"{"type": "application", "name": "jq", "version": "1.2.3", "hashes": [{"alg": "MD5", "content": "a"}]},
               {"type": "library", "group": "@a", "name": "b", "version": "4.5.6", "purl": "pkg:npm/@a/b@4.5.6"},
               {"type": "container", "name": "c", "components": [
                 {"type": "operating-system", "name": "d", "version": "7", "components": [{"type": "new", "name": "e"}]}]}"#,
        )
        .unwrap();
        let read: Vec<_> = packages
            .iter()
            .map(|package| (package.purl.as_str(), package.name.as_str(), package.version.as_deref(), package.kind))
            .collect();
        assert_eq!(
            read,
            [
                ("pkg:generic/c", "c", None, Kind::Image),
                ("pkg:generic/d@7", "d", Some("7"), Kind::Other("operating-system")),
                ("pkg:generic/e", "e", None, Kind::Program),
                ("pkg:generic/jq@1.2.3", "jq", Some("1.2.3"), Kind::Program),
                ("pkg:npm/%40a/b@4.5.6", "@a/b", Some("4.5.6"), Kind::Library),
            ]
        );
        assert!(packages.iter().all(|package| package.scope == Scope::Excluded && package.hashes.is_empty()));
    }

    #[test]
    fn only_its_distribution_references_are_read_with_their_hashes() {
        let reference = |kind: &str, url: &str| {
            format!(r#"{{"type": "{kind}", "url": "{url}", "hashes": [{{"alg": "SHA-256", "content": "{ONES}"}}]}}"#)
        };
        let references = [
            reference("distribution", "https://user:key9@h.example/a%2B1.zip?token=key9#key9"),
            reference("website", "https://h.example"),
            r#"{"type": "distribution", "url": "https://h.example/b.zip"}"#.to_owned(),
        ];
        let packages = read(&format!(r#"{{"name": "a", "externalReferences": [{}]}}"#, references.join(","))).unwrap();
        let expected = [
            ("https://h.example/a%2B1.zip".to_owned(), BTreeSet::from([Hash::sha256(ONES)])),
            ("https://h.example/b.zip".to_owned(), BTreeSet::new()),
        ];
        assert_eq!(packages.iter().next().unwrap().downloads, BTreeMap::from(expected));
    }

    #[test]
    fn what_cannot_be_read_is_an_error_that_says_which() {
        for (components, reason) in [
            (r#"{"name": "a"}, {"version": "1"}"#, "/components/1: it has no `name`"),
            (r#"{"name": "a", "components": [{"name": ""}]}"#, "/components/0/components/0: it has no `name`"),
            (r#"{"name": "a", "components": {}}"#, "/components/0: its `components` is not a list"),
            (r#"{"name": 1}"#, "/components/0: its `name` is not text"),
            ("1", "/components/0: it is not a component"),
            (r#"{"name": "a", "purl": "a"}"#, "/components/0: its `purl` is not one"),
            (
                r#"{"name": "a", "version": "https://u:s3/key9@h.example"}"#,
                "/components/0: it has an address of a form",
            ),
            (r#"{"name": "a", "externalReferences": [{"type": "distribution"}]}"#, "reference has no `url`"),
            (
                r#"{"name": "a", "externalReferences": [{"type": "distribution", "url": "https://u:s3/key9@h.example"}]}"#,
                "/components/0: it has an address of a form",
            ),
            (
                r#"{"name": "a", "externalReferences": [{"type": "distribution", "url": "a", "hashes": [{"alg": "X"}]}]}"#,
                "sbomer does not know the hash `X`",
            ),
            (
                r#"{"name": "a", "externalReferences": [
                    {"type": "distribution", "url": "a", "hashes": [{"alg": "MD5", "content": "z"}]}]}"#,
                "its MD5 is not one",
            ),
        ] {
            let error = read(components).err().unwrap();
            assert!(error.contains(reason) && !error.contains("key9"), "{error}");
        }
    }

    #[test]
    fn only_cyclonedx_of_a_known_version_is_read() {
        for (text, reason) in [
            ("version = 1", "it is not an SBOM in CycloneDX JSON: "),
            ("{}", "its `bomFormat` does not say so"),
            (r#"{"spdxVersion": "SPDX-2.3"}"#, "its `bomFormat` does not say so"),
            (r#"{"bomFormat": "CycloneDX"}"#, "it has no `specVersion`"),
            (
                r#"{"bomFormat": "CycloneDX", "specVersion": "2.0"}"#,
                "sbomer reads CycloneDX 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, not 2.0",
            ),
        ] {
            let error = Packages::read_by(super::read, text).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
        assert!(
            Packages::read_by(super::read, r#"{"bomFormat": "CycloneDX", "specVersion": "1.7"}"#).unwrap().is_empty()
        );
    }
}
