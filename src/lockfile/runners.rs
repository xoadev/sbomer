//! `runners.lock`, version 1: the tools of the machine that builds, which no file of the repository names. They are not in
//! what they build.

use crate::address::Address;
use crate::package::{self, Hash, Identity, Kind, Package, Packages, Scope};
use crate::pattern::pattern;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use toml::{Table, Value};

/// The tables with the tools of the repository's other runners, each by its name.
const OTHER_RUNNERS: [&str; 3] = ["profiles", "labels", "classes"];

static SHA256: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{64}$"));

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let file: Table = text.parse().map_err(|error: toml::de::Error| error.message().to_owned())?;
    match file.get("version") {
        Some(Value::Integer(1)) => {}
        Some(other) => return Err(format!("sbomer reads version 1 of runners.lock, not {other}")),
        None => return Err("it has no `version` of its format".to_owned()),
    }
    // A value or a list of them only describes the file, but a table could have tools.
    let is_known = |name: &str| name == "tools" || OTHER_RUNNERS.contains(&name);
    if let Some((name, _)) = file.iter().find(|(name, value)| has_tables(value) && !is_known(name)) {
        return Err(format!("sbomer does not know the key `{name}`"));
    }
    for (name, tool) in tools(&file)? {
        let read = tool.as_table().ok_or("it is not a table".to_owned()).and_then(|tool| read_tool(name, tool));
        packages.add(read.map_err(|error| format!("the tool `{name}`: {error}"))?)?;
    }
    Ok(())
}

/// Those of the runner that the file was made for: the table that `runner` names, or the file's own.
fn tools(file: &Table) -> Result<&Table, String> {
    let Some(runner) = file.get("runner") else {
        return file.get("tools").and_then(Value::as_table).ok_or("it has no `tools`".to_owned());
    };
    let named = runner.as_str().and_then(|runner| runner.split_once('.'));
    let named = named.filter(|(kind, _)| OTHER_RUNNERS.contains(kind));
    let table = named.and_then(|(kind, name)| file.get(kind)?.get(name)?.get("tools")?.as_table());
    table.ok_or_else(|| format!("it has no tools of its `runner`, {runner}"))
}

fn has_tables(value: &Value) -> bool {
    value.is_table() || value.as_array().is_some_and(|values| values.iter().any(has_tables))
}

fn read_tool(name: &str, tool: &Table) -> Result<Package, String> {
    // Any other field is accepted: the format can gain some without another version.
    if tool.contains_key("missing") {
        return Err("it is `missing`: the runner does not have it".to_owned());
    }
    let field = |key: &str| {
        let text = tool.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
        text.ok_or_else(|| format!("it has no `{key}`"))
    };
    let (version, address, sha256) = (field("version")?, Address::new(field("url")?)?, field("sha256")?);
    if !SHA256.is_match(sha256) {
        return Err("its `sha256` is not one".to_owned());
    }
    // The address is not in the purl, so that it is the same package that a component declares by its name. What ships of
    // that one can come from elsewhere, so the hash is only of what this address gives.
    let identity = Identity::known(package::purl("generic", name, Some(version), &[])?);
    let hashes = BTreeSet::from([Hash::sha256(sha256)]);
    Ok(Package {
        direct: true,
        scope: Scope::Excluded,
        downloads: BTreeMap::from([(address.to_string(), hashes)]),
        ..Package::new(identity, Kind::Program, name, Some(version))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, version: &str) -> String {
        let sha256 = version.replace('.', "").repeat(64)[..64].to_owned();
        format!("[{name}]\nversion = \"{version}\"\nurl = \"https://h.example/{version}.zip\"\nsha256 = \"{sha256}\"\n")
    }

    fn file(top: &str, tools: &str) -> String {
        format!("version = 1\narch = \"amd64\"\n{top}\n{tools}")
    }

    fn read(text: &str) -> Result<Packages, String> {
        Packages::read_by(super::read, text)
    }

    #[test]
    fn every_tool_is_read_and_none_ships() {
        let packages =
            read(&file("incomplete = \"why\"", &(tool("tools.jq", "1.8.2") + &tool("tools.node", "2.0.1")))).unwrap();
        let read: Vec<_> = packages
            .iter()
            .map(|tool| {
                (tool.purl.as_str(), tool.scope, tool.hashes.len(), tool.downloads.keys().next().unwrap().as_str())
            })
            .collect();
        assert_eq!(
            read,
            [
                ("pkg:generic/jq@1.8.2", Scope::Excluded, 0, "https://h.example/1.8.2.zip"),
                ("pkg:generic/node@2.0.1", Scope::Excluded, 0, "https://h.example/2.0.1.zip"),
            ]
        );
    }

    #[test]
    fn a_field_that_is_not_known_is_accepted_and_an_address_stays_as_it_is_encoded() {
        let jq = tool("tools.jq", "1.8.2").replace("1.8.2.zip", "1.8.2%2B20260102.zip") + "size = 1\nextra = {a = 1}\n";
        let packages = read(&file("made = 2026-01-02\ntags = [\"a\", [1]]\n", &jq)).unwrap();
        let addresses: Vec<_> = packages.iter().flat_map(|tool| tool.downloads.keys()).collect();
        assert_eq!(addresses, ["https://h.example/1.8.2%2B20260102.zip"]);
    }

    #[test]
    fn only_the_tools_of_its_runner_are_read() {
        let tools = [
            tool("tools.jq", "1.8.2"),
            tool("profiles.app.tools.jq", "1.8.3"),
            tool("classes.arm.tools.jq", "1.8.4"),
            "[labels.\"a.b\".tools.jq]\nmissing = \"why\"\n".to_owned(),
        ]
        .concat();
        for (top, version) in
            [("", "1.8.2"), ("runner = \"profiles.app\"", "1.8.3"), ("runner = \"classes.arm\"", "1.8.4")]
        {
            let packages = read(&file(top, &tools)).unwrap();
            let versions: Vec<_> = packages.iter().map(|tool| tool.version.as_deref().unwrap()).collect();
            assert_eq!(versions, [version], "{top}");
        }
        let missing = read(&file("runner = \"labels.a.b\"", &tools)).err().unwrap();
        assert_eq!(missing, "the tool `jq`: it is `missing`: the runner does not have it");
    }

    #[test]
    fn what_is_not_known_is_an_error_that_says_which() {
        let jq = tool("tools.jq", "1.8.2");
        for (text, reason) in [
            (file("", &jq).replace("version = 1\n", "version = 2\n"), "version 1 of runners.lock, not 2"),
            (jq.clone(), "it has no `version` of its format"),
            (file("", ""), "it has no `tools`"),
            (file("runner = \"profiles.app\"", &jq), "it has no tools of its `runner`, \"profiles.app\""),
            (file("", &(jq.clone() + &tool("[others]", "1.8.3"))), "sbomer does not know the key `others`"),
            (file("others = [\"a\", [{tools = 1}]]", &jq), "sbomer does not know the key `others`"),
            (file("", &(jq.clone() + &tool("others.jq", "1.8.3"))), "sbomer does not know the key `others`"),
            (file("", &jq.replace("version = \"1.8.2\"\n", "")), "the tool `jq`: it has no `version`"),
            (file("", &jq.replace("url = ", "address = ")), "the tool `jq`: it has no `url`"),
            (file("", &jq.replace("sha256 = \"182", "sha256 = \"")), "the tool `jq`: its `sha256` is not one"),
            (file("", "[tools]\njq = 1\n"), "the tool `jq`: it is not a table"),
        ] {
            let error = read(&text).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }
}
