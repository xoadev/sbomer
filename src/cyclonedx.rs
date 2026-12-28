//! Packages as a CycloneDX 1.6 document.

use crate::VERSION;
use crate::package::{Kind, Package, Packages, Relations, Scope};
use jsonschema::Registry;
use serde_json::{Value, json};

const SCHEMA: &str = include_str!("../schema/bom-1.6.schema.json");
/// What `SCHEMA` refers to.
const SPDX_SCHEMA: &str = include_str!("../schema/spdx.schema.json");
const JSF_SCHEMA: &str = include_str!("../schema/jsf-0.82.schema.json");

/// The document, once it is valid against CycloneDX's schema.
pub fn write(component: &str, packages: &Packages) -> Result<String, String> {
    let document = document(component, packages);
    validate(&document)?;
    Ok(serde_json::to_string_pretty(&document).expect("the document is only text and numbers") + "\n")
}

fn document(component: &str, packages: &Packages) -> Value {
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
            "tools": { "components": [{ "type": "application", "name": "sbomer", "version": VERSION }] },
            "component": { "type": "application", "bom-ref": component, "name": component },
        },
        "components": packages.iter().map(self::component).collect::<Vec<_>>(),
        "dependencies": dependencies,
    });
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
        let hashes = package.hashes.iter().map(|hash| json!({ "alg": hash.algorithm, "content": hash.hex }));
        component["hashes"] = hashes.collect();
    }
    component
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
    fn a_document_that_breaks_the_schema_is_not_valid() {
        let sound = document("server", &Packages::default());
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
