//! Packages as a CycloneDX 1.6 document.

use crate::VERSION;
use crate::package::{Hash, Kind, Package, Packages, Relations, Scope};
use jsonschema::Registry;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;
use time::OffsetDateTime;
use time::macros::format_description;

const SCHEMA: &str = include_str!("../schema/bom-1.6.schema.json");
/// What `SCHEMA` refers to.
const SPDX_SCHEMA: &str = include_str!("../schema/spdx.schema.json");
const JSF_SCHEMA: &str = include_str!("../schema/jsf-0.82.schema.json");

/// What the SBOM is of, and when it is made.
pub struct Product<'text> {
    pub name: &'text str,
    pub version: Option<&'text str>,
    pub made: OffsetDateTime,
}

/// The document, once it is valid against CycloneDX's schema.
pub fn write(product: &Product, packages: &Packages) -> Result<String, String> {
    let document = document(product, packages);
    validate(&document)?;
    Ok(serde_json::to_string_pretty(&document).expect("the document is only text and numbers") + "\n")
}

fn document(product: &Product, packages: &Packages) -> Value {
    let component = product.name;
    let made = product.made.to_utc().format(format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z"));
    let direct: Vec<_> = packages.iter().filter(|package| package.direct).map(|package| &package.purl).collect();
    let mut dependencies = vec![json!({ "ref": component, "dependsOn": direct })];
    // The specification takes what is not here as unknown, and what is here with nothing as needing nothing.
    let known = packages.iter().filter(|package| package.relations != Relations::Unknown);
    dependencies.extend(known.map(|package| json!({ "ref": package.purl, "dependsOn": package.needs })));
    let partial = packages.iter().filter(|package| package.relations != Relations::Complete);
    let root = packages.direct_is_partial.then_some(component);
    let incomplete: Vec<_> = root.into_iter().chain(partial.map(|package| package.purl.as_str())).collect();
    let mut document = json!({
        "$schema": "http://cyclonedx.org/schema/bom-1.6.schema.json",
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {
            "timestamp": made.expect("a date has all that the format asks for"),
            "tools": { "components": [{ "type": "application", "name": "sbomer", "version": VERSION }] },
            "component": { "type": "application", "bom-ref": component, "name": component },
        },
        "components": packages.iter().map(self::component).collect::<Vec<_>>(),
        "dependencies": dependencies,
    });
    if let Some(version) = product.version {
        document["metadata"]["component"]["version"] = json!(version);
    }
    if !incomplete.is_empty() {
        document["compositions"] = json!([{ "aggregate": "incomplete", "dependencies": incomplete }]);
    }
    document
}

fn component(package: &Package) -> Value {
    let mut component = json!({
        "type": match package.kind {
            Kind::Library => "library",
            Kind::Program => "application",
            Kind::Image => "container",
            Kind::Other(name) => name,
        },
        "bom-ref": package.purl,
        "purl": package.purl,
        "name": package.name,
        "scope": match package.scope {
            Scope::Required => "required",
            Scope::Excluded => "excluded",
        },
    });
    if let Some(version) = &package.version {
        component["version"] = json!(version);
    }
    if !package.hashes.is_empty() {
        component["hashes"] = hashes(&package.hashes);
    }
    if !package.downloads.is_empty() {
        let downloads = package.downloads.iter();
        let downloads = downloads.map(
            |(address, downloaded)| json!({ "type": "distribution", "url": address, "hashes": hashes(downloaded) }),
        );
        component["externalReferences"] = downloads.collect();
    }
    if let Some(license) = &package.license {
        component["licenses"] = licenses(license);
    }
    if !package.patches.is_empty() {
        let mut published = component.clone();
        for of_this_document in ["bom-ref", "scope"] {
            published.as_object_mut().expect("it is an object").remove(of_this_document);
        }
        // They are of the published package, not of what the patches make of it.
        component.as_object_mut().expect("it is an object").remove("hashes");
        component["pedigree"] = json!({
            "ancestors": [published],
            "patches": package.patches.iter().map(|_| json!({ "type": "unofficial" })).collect::<Vec<_>>(),
            "notes": package.patches.iter().map(String::as_str).collect::<Vec<_>>().join("\n"),
        });
    }
    component
}

fn hashes(hashes: &BTreeSet<Hash>) -> Value {
    hashes.iter().map(|hash| json!({ "alg": hash.algorithm, "content": hash.hex })).collect()
}

/// As an expression of SPDX's when it is one, and with its text as a name otherwise.
fn licenses(written: &str) -> Value {
    static IDENTIFIERS: LazyLock<HashSet<String>> = LazyLock::new(|| {
        let schema: Value = serde_json::from_str(SPDX_SCHEMA).expect("the bundled schemas are JSON");
        let identifiers = schema["enum"].as_array().into_iter().flatten().filter_map(Value::as_str);
        identifiers.map(str::to_owned).collect()
    });
    let spaced = written.replace('(', " ( ").replace(')', " ) ");
    let mut open = 0;
    let mut wants_name = true;
    let is_expression = spaced.split_whitespace().all(|word| {
        let is_expected = match word {
            "(" => wants_name,
            ")" => !wants_name && open > 0,
            "AND" | "OR" | "WITH" => !wants_name,
            name => wants_name && IDENTIFIERS.contains(name.trim_end_matches('+')),
        };
        match word {
            "(" => open += 1,
            ")" => open -= i32::from(is_expected),
            "AND" | "OR" | "WITH" => wants_name = true,
            _ => wants_name = false,
        }
        is_expected
    });
    if is_expression && !wants_name && open == 0 {
        json!([{ "expression": written }])
    } else {
        json!([{ "license": { "name": written } }])
    }
}

fn validate(document: &Value) -> Result<(), String> {
    let schema = |text| serde_json::from_str::<Value>(text).expect("the bundled schemas are JSON");
    let registry = Registry::new()
        .add("http://cyclonedx.org/schema/spdx.schema.json", schema(SPDX_SCHEMA))
        .and_then(|registry| registry.add("http://cyclonedx.org/schema/jsf-0.82.schema.json", schema(JSF_SCHEMA)))
        .and_then(|registry| registry.prepare())
        .expect("the bundled schemas are valid");
    let validator =
        jsonschema::options().with_registry(&registry).build(&schema(SCHEMA)).expect("the bundled schemas are valid");
    let errors: Vec<_> =
        validator.iter_errors(document).map(|error| format!("{}: {error}", error.instance_path())).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("the SBOM is not valid CycloneDX, so it is not written:\n{}", errors.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_license_is_an_expression_only_when_it_is_one_of_spdx() {
        for written in ["MIT", "GPL-2.0-or-later WITH Classpath-exception-2.0", "MIT AND (Zlib OR 0BSD)", "Apache-2.0+"]
        {
            assert_eq!(licenses(written), json!([{ "expression": written }]));
        }
        for written in ["custom AND MIT", "MIT Zlib", "MIT AND", "(MIT", "MIT)", "2-clause BSD-like license", "()"] {
            assert_eq!(licenses(written), json!([{ "license": { "name": written } }]));
        }
    }

    #[test]
    fn a_document_that_breaks_the_schema_is_not_valid() {
        let sound = document(
            &Product { name: "server", version: None, made: OffsetDateTime::UNIX_EPOCH },
            &Packages::default(),
        );
        assert_eq!(validate(&sound), Ok(()));
        for (field, value) in [
            ("specVersion", json!(1.6)),
            ("components", json!([{ "type": "library" }])),
            ("components", json!([{ "type": "library", "name": "a", "licenses": [{ "license": { "id": "None" } }] }])),
            ("compositions", json!([{ "aggregate": "some" }])),
        ] {
            let mut broken = sound.clone();
            broken[field] = value;
            assert!(validate(&broken).unwrap_err().contains(field), "{field}");
        }
    }
}
