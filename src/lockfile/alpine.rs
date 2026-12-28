//! `lib/apk/db/installed`, Alpine's list of the packages installed in an image, which other distributions with `apk`
//! write too. It does not say which ones were asked for, and `C:` is the hash of a part of each package's file, not of
//! the package.

use crate::address;
use crate::package::{self, Identity, Kind, Package, Packages, Relations};
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

/// What says which distribution it is: a package that only that one has.
const VENDORS: [(&str, &str); 4] = [
    ("wolfi-baselayout", "wolfi"),
    ("chainguard-baselayout", "chainguard"),
    ("alpine-baselayout", "alpine"),
    (RELEASE, "alpine"),
];
const DEFAULT_VENDOR: &str = "alpine";
/// Its version is the distribution's.
const RELEASE: &str = "alpine-release";

/// The fields of a package's files, and those that say nothing for an SBOM. `apk` ignores the ones in lower case that
/// it does not know, and refuses the ones in capitals.
const OTHER_FIELDS: &str = "CFIMRSTUZ";
/// Those that a package has for each of its files, or directories. Any other one is only once.
const REPEATED_FIELDS: &str = "FMRZa";
/// What `apk` writes of the package that `apk add --virtual` makes up to name others together.
const VIRTUAL: &str = "T:virtual meta package";

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._+~-]+$").expect("a fixed expression"));

#[derive(Default)]
struct Installed<'text> {
    name: &'text str,
    version: &'text str,
    architecture: Option<&'text str>,
    license: Option<&'text str>,
    needs: Vec<&'text str>,
    provides: Vec<&'text str>,
    is_virtual: bool,
}

/// What the packages of a list are called, and what they provide.
pub fn names(text: &str) -> Result<HashSet<String>, String> {
    let installed = parse(text)?;
    let names = installed.iter().flat_map(|package| package.provides.iter().chain([&package.name]));
    Ok(names.map(|name| without_version(name).to_owned()).collect())
}

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let installed = parse(text)?;
    if installed.is_empty() {
        return Err("it has no packages".to_owned());
    }
    let named = |name: &str| installed.iter().find(|package| package.name == name);
    let vendor = VENDORS.into_iter().find(|(package, _)| named(package).is_some()).map(|(_, vendor)| vendor);
    let vendor = vendor.unwrap_or_else(|| {
        packages
            .warnings
            .push("nothing in it says which distribution it is of, and it is taken as Alpine's".to_owned());
        DEFAULT_VENDOR
    });
    let release = named(RELEASE).map(|package| package.version.split("-r").next().unwrap_or_default());
    let distribution = release.map(|release| format!("{vendor}-{release}"));
    let purl = |package: &Installed| {
        let mut qualifiers = Vec::new();
        qualifiers.extend(package.architecture.map(|architecture| ("arch", architecture)));
        qualifiers.extend(distribution.as_deref().map(|distribution| ("distro", distribution)));
        package::purl("apk", &format!("{vendor}/{}", package.name), Some(package.version), &qualifiers)
    };
    let purls = installed.iter().map(purl).collect::<Result<Vec<_>, _>>()?;
    let mut providers: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    for (index, package) in installed.iter().enumerate() {
        for provided in package.provides.iter().map(|provided| without_version(provided)) {
            providers.entry(provided).or_default().insert(index);
        }
    }
    // A package's own name goes before what others say that they provide.
    for (index, package) in installed.iter().enumerate() {
        providers.insert(package.name, BTreeSet::from([index]));
    }
    // Which ones the image asks for itself is not said.
    packages.direct_is_partial = true;
    for (package, purl) in installed.iter().zip(&purls) {
        let mut needs = BTreeSet::new();
        let mut relations = Relations::Complete;
        // With `!`, what it cannot be installed with.
        for needed in package.needs.iter().filter(|needed| !needed.starts_with('!')) {
            match providers.get(without_version(needed)) {
                Some(found) if found.len() == 1 => needs.extend(found.iter().map(|index| purls[*index].clone())),
                _ => relations = Relations::Partial,
            }
        }
        let license = package.license.filter(|license| !address::is_like_one(license)).map(str::to_owned);
        let read = Package::new(Identity::known(purl.clone()), Kind::Library, package.name, Some(package.version));
        packages.add(Package { direct: true, needs, relations, license, ..read })?;
    }
    Ok(())
}

/// `so:libc.musl-x86_64.so.1` for `so:libc.musl-x86_64.so.1=1`, `musl` for `musl>=1.2`.
fn without_version(asked: &str) -> &str {
    asked.split(['=', '<', '>', '~', '@']).next().unwrap_or(asked)
}

/// The packages, that an empty line ends.
fn parse(text: &str) -> Result<Vec<Installed<'_>>, String> {
    let mut installed = Vec::new();
    let mut package: Option<Installed> = None;
    let mut seen = HashSet::new();
    for (index, line) in text.lines().chain([""]).enumerate() {
        if line.is_empty() {
            seen.clear();
            if let Some(package) = package.take() {
                if package.name.is_empty() || package.version.is_empty() {
                    return Err(format!("the package that ends in line {index} has no name or no version"));
                }
                if !package.is_virtual {
                    installed.push(package);
                }
            }
            continue;
        }
        let unknown = || format!("sbomer does not know the format of its line {}", index + 1);
        let (field, value) = line.split_once(':').ok_or_else(unknown)?;
        // Two packages with no empty line between them would come out as one.
        if !REPEATED_FIELDS.contains(field) && !seen.insert(field) {
            return Err(unknown());
        }
        let package = package.get_or_insert_default();
        package.is_virtual |= line == VIRTUAL;
        let word = || Some(value).filter(|value| WORD.is_match(value)).ok_or_else(unknown);
        match field {
            "P" => package.name = word()?,
            "V" => package.version = word()?,
            "A" => package.architecture = Some(word()?),
            "L" => package.license = Some(value).filter(|value| !value.is_empty()),
            "D" => package.needs = value.split_whitespace().collect(),
            "p" => package.provides = value.split_whitespace().collect(),
            _ if field.len() == 1
                && (OTHER_FIELDS.contains(field) || field.starts_with(|name: char| name.is_ascii_lowercase())) => {}
            _ => return Err(unknown()),
        }
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: &str = "C:Q1AQI=
P:alpine-baselayout
V:3.7.2-r1
A:x86_64
L:GPL-2.0-only
D:/bin/sh so:libc.so.1
F:etc
M:0:0:755
R:motd
Z:Q1AQI=

P:alpine-release
V:3.24.1-r0
A:x86_64
L:MIT

P:shell
V:1.0.0-r2
A:x86_64
L:custom AND MIT
D:so:libc.so.1>=1.2 !other-shell
p:/bin/sh cmd:sh=1.0.0-r2 either
s:edge

P:libc
V:1.2.5_git2024-r0
A:x86_64
D:either missing
p:so:libc.so.1=1

P:other
V:2-r0
A:noarch
D:shell~1.0 libc
p:either
";

    fn read(text: &str) -> Result<Packages, String> {
        let mut packages = Packages::default();
        super::read(text, &mut packages).map(|()| packages)
    }

    #[test]
    fn every_package_is_read_with_what_provides_what_it_asks_for() {
        let packages = read(INSTALLED).unwrap();
        let purl = |package: &str, architecture: &str| {
            format!("pkg:apk/alpine/{package}?arch={architecture}&distro=alpine-3.24.1")
        };
        let (layout, release) =
            (purl("alpine-baselayout@3.7.2-r1", "x86_64"), purl("alpine-release@3.24.1-r0", "x86_64"));
        let (libc, shell) = (purl("libc@1.2.5_git2024-r0", "x86_64"), purl("shell@1.0.0-r2", "x86_64"));
        let read: Vec<_> = packages
            .iter()
            .map(|package| {
                let needs: Vec<_> = package.needs.iter().collect();
                (&package.purl, needs, package.relations, package.license.as_deref())
            })
            .collect();
        assert_eq!(
            read,
            [
                (&layout, vec![&libc, &shell], Relations::Complete, Some("GPL-2.0-only")),
                (&release, vec![], Relations::Complete, Some("MIT")),
                // Two packages are `either`, and none is `missing`.
                (&libc, vec![], Relations::Partial, None),
                (&purl("other@2-r0", "noarch"), vec![&libc, &shell], Relations::Complete, None),
                (&shell, vec![&libc], Relations::Complete, Some("custom AND MIT")),
            ]
        );
        assert!(packages.direct_is_partial && packages.iter().all(|package| package.hashes.is_empty()));
    }

    #[test]
    fn the_package_that_only_names_others_is_not_one() {
        let text = format!("P:.deps\nV:20260102.030405\nA:noarch\nT:virtual meta package\nD:shell\n\n{INSTALLED}");
        assert_eq!(read(&text).unwrap().iter().count(), read(INSTALLED).unwrap().iter().count());
    }

    #[test]
    fn another_distribution_is_said_and_one_without_its_release_too() {
        let wolfi = read(&INSTALLED.replace("alpine-", "wolfi-")).unwrap();
        assert_eq!(wolfi.iter().next().unwrap().purl, "pkg:apk/wolfi/libc@1.2.5_git2024-r0?arch=x86_64");
        assert!(wolfi.warnings.is_empty());
        let unknown = read("P:a\nV:1-r0\n").unwrap();
        assert_eq!(unknown.iter().next().unwrap().purl, "pkg:apk/alpine/a@1-r0");
        assert_eq!(unknown.warnings.len(), 1);
    }

    #[test]
    fn what_is_not_a_list_of_packages_is_an_error() {
        for (text, reason) in [
            ("", "it has no packages"),
            ("\n\n", "it has no packages"),
            ("P:a\nV:1-r0\n\nP:b\n", "the package that ends in line 4 has no name or no version"),
            ("F:etc\n", "the package that ends in line 1 has no name or no version"),
            ("P:a\nV:1-r0\nQ:new\n", "sbomer does not know the format of its line 3"),
            ("P:a\nV:1-r0\nnothing\n", "sbomer does not know the format of its line 3"),
            ("P:a\nV:1-r0\nD:b\nD:c\n", "sbomer does not know the format of its line 4"),
            ("C:Q1=\nP:a\nV:1-r0\nC:Q1=\nP:b\nV:1-r0\n", "sbomer does not know the format of its line 4"),
            ("T:virtual meta package\nP:.deps\nV:1\n", "it has no packages"),
            ("P:a b\nV:1-r0\n", "sbomer does not know the format of its line 1"),
        ] {
            assert_eq!(read(text).err().as_deref(), Some(reason), "{text:?}");
        }
    }
}
