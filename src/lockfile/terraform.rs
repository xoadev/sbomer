//! `.terraform.lock.hcl`, of Terraform and OpenTofu. They write it always in the same way, so what is not written like
//! that is a format that is not known. Its hashes are of the archives of every platform, and it does not say which of
//! each: none is the provider's.

use crate::address::Address;
use crate::package::{Identity, Kind, Origin, Package, Packages};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

static PROVIDER: LazyLock<Regex> = LazyLock::new(|| pattern(r#"^provider "([^"/]+)/([^"]+)" \{$"#));
static VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r#"^version\s*=\s*"([^"]+)"$"#));
static OTHER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r#"^(?:|#.*|constraints\s*=\s*"[^"]*"|hashes\s*=\s*\[(?:"[^"]*",?\s*)*\]?|"[^"]*",?|\])$"#)
});

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("a fixed expression")
}

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let mut open: Option<(&str, &str, Option<&str>)> = None;
    for (index, line) in text.lines().map(str::trim).enumerate() {
        let unknown = || format!("sbomer does not know the format of its line {}: `{line}`", index + 1);
        if let Some(provider) = PROVIDER.captures(line) {
            let (_, [registry, path]) = provider.extract();
            if open.replace((registry, path, None)).is_some() {
                return Err(unknown());
            }
        } else if let Some(version) = VERSION.captures(line) {
            open.as_mut().ok_or_else(unknown)?.2 = Some(version.extract::<1>().1[0]);
        } else if line == "}" {
            let (registry, path, version) = open.take().ok_or_else(unknown)?;
            let version = version.ok_or_else(|| format!("the provider {registry}/{path} has no version"))?;
            let origin = Origin::Registry(Address::new(registry)?);
            let purl = Identity::new("generic", path, Some(version), &origin, &BTreeSet::new())?;
            let name = format!("{registry}/{path}");
            packages.add(Package { direct: true, ..Package::new(purl, Kind::Program, &name, Some(version)) })?;
        } else if !OTHER.is_match(line) {
            return Err(unknown());
        }
    }
    if let Some((registry, path, _)) = open {
        return Err(format!("the provider {registry}/{path} has no end"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{Relations, Scope};

    const LOCKFILE: &str = r#"# This file is maintained automatically by "tofu init".

provider "registry.example/acme/cloud" {
  version     = "1.2.3"
  constraints = "~> 1.2"
  hashes = [
    "h1:AQI=",
    "zh:0102",
  ]
}

provider "registry.example/acme/random" {
  version = "4.5.6"
}
"#;

    fn read(text: &str) -> Result<Packages, String> {
        let mut packages = Packages::default();
        super::read(text, &mut packages).map(|()| packages)
    }

    #[test]
    fn each_provider_is_read() {
        let packages = read(LOCKFILE).unwrap();
        let purls: Vec<_> = packages.iter().map(|package| package.purl.as_str()).collect();
        assert_eq!(
            purls,
            [
                "pkg:generic/acme/cloud@1.2.3?repository_url=registry.example",
                "pkg:generic/acme/random@4.5.6?repository_url=registry.example",
            ]
        );
        assert!(packages.iter().all(|package| {
            package.direct && package.scope == Scope::Required && package.relations == Relations::Unknown
        }));
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        for (from, to, reason) in [
            ("provider \"registry.example/acme/random\"", "module \"other\"", "line 12: `module \"other\" {`"),
            ("  constraints", "  protocol", "line 5: `protocol = \"~> 1.2\"`"),
            ("  version = \"4.5.6\"\n", "", "registry.example/acme/random has no version"),
            ("\"4.5.6\"\n}\n", "\"4.5.6\"\n", "registry.example/acme/random has no end"),
        ] {
            let error = read(&LOCKFILE.replace(from, to)).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }
}
