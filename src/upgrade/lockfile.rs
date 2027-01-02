//! Moves the packages of a lockfile with the tool that wrote it. What is said of them comes from comparing the lockfile
//! before and after, and not from what the tool prints.

use super::{Status, cargo, pnpm};
use crate::address::LOCAL;
use crate::network::Network;
use crate::package::{self, Packages};
use crate::reference;
use crate::registry::{Registry, Source, Stop, Wait};
use crate::tool::Trouble;
use crate::{lockfile, tracked};
use cargo_lock::Version;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::Path;
use time::OffsetDateTime;

pub const WAIT_IN_DAYS: u64 = 7;

/// What is asked of a lockfile, whatever its tool.
pub struct Job<'job> {
    pub root: &'job Path,
    pub file: &'job str,
    pub text: &'job str,
    /// What it has.
    pub before: &'job Contents,
    /// Those to move: all, when there is none.
    pub names: &'job BTreeSet<String>,
    /// Those that `sbomer.yaml` names too, which do not move on their own.
    pub held: &'job BTreeSet<String>,
    /// Without the wait.
    pub now: bool,
    /// The files that change before the lockfile does, as they will be left.
    pub changed: &'job HashMap<String, String>,
}

impl Job<'_> {
    pub fn read(&self, file: &str) -> Result<String, String> {
        if let Some(text) = self.changed.get(file) {
            return Ok(text.clone());
        }
        reference::read_file(self.root, file).map_err(|error| format!("{file}: {error}"))
    }

    /// Also when it is a link to nothing, which cannot be read then.
    pub fn exists(&self, file: &str) -> bool {
        self.root.join(file).symlink_metadata().is_ok()
    }

    pub fn wants(&self, name: &String) -> bool {
        (self.names.is_empty() || self.names.contains(name)) && !self.held.contains(name)
    }

    /// The names to give to a tool that takes none as all.
    pub fn selected(&self) -> Vec<String> {
        if self.names.is_empty() && self.held.is_empty() {
            return Vec::new();
        }
        self.before.versions.keys().filter(|name| self.wants(name)).cloned().collect()
    }
}

/// Of a package, by its name and its version.
pub type Is = Box<dyn Fn(&str, &str) -> bool>;

pub struct Updated {
    pub text: String,
    /// Whether a version of a package can be younger than a week.
    pub unwaited: Is,
}

/// Those of one package that a lockfile has.
#[derive(Default)]
pub struct Versions {
    pub numbers: BTreeSet<String>,
    /// Those that the repository asks for itself.
    direct: BTreeSet<String>,
    /// The names of those that need it.
    dependents: BTreeSet<String>,
}

/// A package of the lockfile with its version, or one of the repository, which has none.
type Who = (String, Option<Version>);

#[derive(Default)]
pub struct Contents {
    /// By the name of each package.
    pub versions: BTreeMap<String, Versions>,
    /// The versions that each one gets of what it asks for, by its name.
    gets: BTreeMap<Who, BTreeMap<String, BTreeSet<Version>>>,
}

/// What is said of a lockfile.
#[derive(Serialize)]
pub struct LockfileRow {
    file: String,
    pub status: Status,
    /// Those that move, and those that were asked for by their name.
    packages: Vec<PackageRow>,
    /// How many others there are, which stay as they were.
    unchanged: usize,
    reason: Option<String>,
}

#[derive(Serialize)]
struct PackageRow {
    /// With its type: `npm/leaflet`.
    name: String,
    status: PackageStatus,
    from: BTreeSet<String>,
    to: BTreeSet<String>,
    /// The repository asks itself for the version that moves.
    direct: bool,
    /// It goes to a major that was not there.
    major: bool,
    /// Why it does not move, or the date of what does not wait.
    reason: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum PackageStatus {
    Upgraded,
    /// Something that moves needs it now.
    Added,
    /// Nothing needs it now.
    Removed,
    UpToDate,
    Left,
}

/// The registry of the packages of a lockfile that sbomer moves.
pub fn registry(file: &str) -> Option<Registry> {
    match tracked::name(file) {
        "pnpm-lock.yaml" => Some(Registry::Npm),
        "Cargo.lock" => Some(Registry::Cargo),
        _ => None,
    }
}

fn not_yet() -> Stop {
    Stop::Left("sbomer does not move this lockfile yet".to_owned())
}

pub fn tool_failed(tool: &str, trouble: Trouble) -> Stop {
    Stop::Failed(match trouble {
        Trouble::NotInstalled => format!("{tool} is not installed, or not in the PATH"),
        Trouble::Failed(reason) => format!("{tool} fails: {reason}"),
    })
}

/// The packages of a lockfile, if all come from the registry of their kind.
pub fn read(file: &str, text: &str) -> Result<Contents, Stop> {
    let registry = registry(file).ok_or_else(not_yet)?;
    let mut packages = Packages::default();
    lockfile::read(file, text, &HashMap::new(), &mut packages)?;
    let own = package::purl("cargo", "a", None, &[("download_url", LOCAL)])?;
    let own = own.split('?').next_back().unwrap_or_default();
    let is_own = |purl: &str| registry == Registry::Cargo && purl.ends_with(own);
    let mut versions: BTreeMap<String, Versions> = BTreeMap::new();
    let mut names = HashMap::new();
    for package in packages.iter().filter(|package| !is_own(&package.purl)) {
        let source = Source::new(registry, &package.name).map_err(Stop::Left)?;
        let usual = package::purl(registry.kind(), &source.package, package.version.as_deref(), &[])?;
        if package.purl != usual {
            return Err(Stop::Left(format!("its `{}` does not come from {source}", package.name)));
        }
        let known = versions.entry(package.name.clone()).or_default();
        known.numbers.extend(package.version.clone());
        known.direct.extend(package.version.clone().filter(|_| package.direct));
        names.insert(package.purl.as_str(), package);
    }
    let mut gets: BTreeMap<Who, BTreeMap<String, BTreeSet<Version>>> = BTreeMap::new();
    let by_themselves = packages.iter().map(|package| {
        let version = package.version.as_deref().filter(|_| !is_own(&package.purl));
        ((package.name.clone(), version.and_then(parse)), &package.needs)
    });
    let by_importers = packages.asked.iter().map(|(importer, asked)| ((format!("./{importer}"), None), asked));
    for (who, needs) in by_themselves.chain(by_importers) {
        for needed in needs.iter().filter_map(|purl| names.get(purl.as_str())) {
            if who.1.is_some()
                && let Some(needed) = versions.get_mut(&needed.name)
            {
                needed.dependents.insert(who.0.clone());
            }
            let got = gets.entry(who.clone()).or_default().entry(needed.name.clone()).or_default();
            got.extend(needed.version.as_deref().and_then(parse));
        }
    }
    Ok(Contents { versions, gets })
}

fn parse(version: &str) -> Option<Version> {
    Version::parse(version).ok()
}

/// The packages of which somebody gets an older version than before. The list of versions does not say it: several can
/// become one, and another can appear between them.
pub fn lowered(before: &Contents, after: &Contents) -> BTreeSet<String> {
    let mut lowered = BTreeSet::new();
    for (who, got) in &before.gets {
        // One that was there already gets what it did, whoever goes to it now.
        let Some(now) = after.same(who).filter(|now| *now == who || !before.gets.contains_key(now)) else { continue };
        let gets = &after.gets[now];
        for (name, versions) in got {
            // Under two names, it can ask for two versions of the same package.
            let mut pairs = versions.iter().rev().zip(gets.get(name).into_iter().flatten().rev());
            if pairs.any(|(before, after)| after < before) {
                lowered.insert(name.clone());
            }
        }
    }
    lowered
}

impl Contents {
    /// Who was before, or the newest version of its own line that takes its place.
    fn same(&self, (name, version): &Who) -> Option<&Who> {
        let mut named = self.gets.range((name.clone(), None)..).map(|(who, _)| who).take_while(|who| who.0 == *name);
        let Some(version) = version else { return named.find(|who| who.1.is_none()) };
        let of_its_line = named.filter(|who| who.1.as_ref().is_some_and(|other| line(other) == line(version)));
        let of_its_line: Vec<_> = of_its_line.collect();
        of_its_line.iter().find(|who| who.1.as_ref() == Some(version)).or(of_its_line.last()).copied()
    }
}

/// The versions that can take the place of another: those with the same first number that is not zero.
fn line(version: &Version) -> (u64, u64, u64) {
    match (version.major, version.minor) {
        (0, 0) => (0, 0, version.patch),
        (0, minor) => (0, minor, 0),
        (major, _) => (major, 0, 0),
    }
}

/// Works out a lockfile, and says what happens to it and its new text when it changes.
pub fn upgrade(job: &Job, wait: Wait, network: &mut Network) -> (LockfileRow, Option<String>) {
    match moved(job, wait, network) {
        Ok((packages, text)) => {
            let is_moved = |row: &&PackageRow| !matches!(row.status, PackageStatus::UpToDate | PackageStatus::Left);
            let moved = packages.iter().filter(is_moved).count();
            let gone_or_moved = packages.iter().filter(|row| row.status != PackageStatus::Added).count();
            let status = match moved {
                0 if packages.iter().any(|row| row.status == PackageStatus::Left) => Status::Left,
                0 => Status::UpToDate,
                _ => Status::Upgraded,
            };
            let unchanged = job.before.versions.len() - gone_or_moved;
            let row = LockfileRow { file: job.file.to_owned(), status, packages, unchanged, reason: None };
            (row, Some(text).filter(|text| text != job.text))
        }
        Err(Stop::Left(reason)) => {
            (LockfileRow::still(job.file, Status::Left, job.before.versions.len(), reason), None)
        }
        Err(Stop::Failed(reason)) => {
            (LockfileRow::still(job.file, Status::Failed, job.before.versions.len(), reason), None)
        }
    }
}

fn moved(job: &Job, wait: Wait, network: &mut Network) -> Result<(Vec<PackageRow>, String), Stop> {
    let registry = registry(job.file).ok_or_else(not_yet)?;
    let (text, unwaited) = if job.before.versions.keys().any(|name| job.wants(name)) {
        let Updated { text, unwaited } = match registry {
            Registry::Cargo => cargo::update(job)?,
            _ => pnpm::update(job)?,
        };
        (text, unwaited)
    } else {
        (job.text.to_owned(), Box::new(|_: &str, _: &str| false) as Is)
    };
    let after = read(job.file, &text)?;
    let lowered = lowered(job.before, &after);
    if !lowered.is_empty() {
        return Err(Stop::Left(format!("its tool goes back to an older {}", Vec::from_iter(lowered).join(", "))));
    }
    let after = after.versions;
    let none = Versions::default();
    let names: BTreeSet<&String> = job.before.versions.keys().chain(after.keys()).collect();
    let mut rows = Vec::new();
    for name in names {
        let (from, to) = (job.before.versions.get(name).unwrap_or(&none), after.get(name).unwrap_or(&none));
        let source = Source::new(registry, name).map_err(Stop::Left)?;
        let status = if from.numbers != to.numbers {
            match (from.numbers.is_empty(), to.numbers.is_empty()) {
                (true, _) => PackageStatus::Added,
                (_, true) => PackageStatus::Removed,
                _ => PackageStatus::Upgraded,
            }
        } else if job.names.contains(name) {
            PackageStatus::UpToDate
        } else {
            continue;
        };
        let new: BTreeSet<String> = to.numbers.difference(&from.numbers).cloned().collect();
        let dates = if new.is_empty() { HashMap::new() } else { source.dates(network)? };
        for version in new.iter().filter(|version| !unwaited(name, version)) {
            if let Some(reason) = Wait::a_week().refuses(dates.get(version).copied()) {
                return Err(Stop::Left(format!("its tool takes {source} {version}, which {reason}")));
            }
        }
        let (status, reason) = match status {
            PackageStatus::UpToDate => match not_taken(&source, to, wait, network)? {
                Some(reason) => (PackageStatus::Left, Some(reason)),
                None => (status, None),
            },
            _ if job.now && !new.is_empty() => (status, Some(ages(&new, &dates, wait))),
            _ => (status, None),
        };
        rows.push(PackageRow {
            name: source.to_string(),
            status,
            from: from.numbers.difference(&to.numbers).cloned().collect(),
            to: if status == PackageStatus::UpToDate || status == PackageStatus::Left {
                to.numbers.clone()
            } else {
                new
            },
            direct: new_or_gone(from, to).any(|version| from.direct.contains(version) || to.direct.contains(version)),
            major: is_to_another_major(from, to),
            reason,
        });
    }
    Ok((rows, text))
}

fn new_or_gone<'versions>(
    from: &'versions Versions,
    to: &'versions Versions,
) -> impl Iterator<Item = &'versions String> {
    from.numbers.symmetric_difference(&to.numbers)
}

/// Whether a version is of a line that was not there.
fn is_to_another_major(from: &Versions, to: &Versions) -> bool {
    let line_of = |version: &String| parse(version).as_ref().map(line);
    let before: BTreeSet<_> = from.numbers.iter().map(line_of).collect();
    !from.numbers.is_empty() && to.numbers.iter().any(|version| !before.contains(&line_of(version)))
}

/// Why a package that was asked for does not move to a newer version, when there is one.
fn not_taken(source: &Source, here: &Versions, wait: Wait, network: &mut Network) -> Result<Option<String>, Stop> {
    let newest_here = here.numbers.iter().filter_map(|version| parse(version)).max();
    let offer = source.offer(network)?;
    let mut newest = offer.newest(wait).into_iter().flatten();
    let Some((newer, refusal)) = newest.find(|(number, _)| parse(number.as_str()) > newest_here) else {
        return Ok(None);
    };
    if let Some(refusal) = refusal {
        return Ok(Some(format!("{newer} {refusal}")));
    }
    let mut who: Vec<&str> = here.dependents.iter().map(String::as_str).collect();
    if !here.direct.is_empty() {
        who.push("the repository");
    }
    Ok(Some(format!("{newer} is out, and not in what is asked for by {}", who.join(", "))))
}

/// When each new version is from.
fn ages(versions: &BTreeSet<String>, dates: &HashMap<String, OffsetDateTime>, wait: Wait) -> String {
    let ages = versions.iter().map(|version| format!("{version} is {}", wait.age(dates.get(version).copied())));
    ages.collect::<Vec<_>>().join(", ")
}

impl LockfileRow {
    pub fn still(file: &str, status: Status, unchanged: usize, reason: String) -> Self {
        LockfileRow { file: file.to_owned(), status, packages: Vec::new(), unchanged, reason: Some(reason) }
    }
}

impl fmt::Display for LockfileRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.status, self.file)?;
        if let Some(reason) = &self.reason {
            return write!(formatter, ": {reason}");
        }
        match self.unchanged {
            1 => formatter.write_str(": 1 package stays as it is")?,
            count => write!(formatter, ": {count} packages stay as they are")?,
        }
        self.packages.iter().try_for_each(|package| write!(formatter, "\n  {package}"))
    }
}

impl fmt::Display for PackageRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let listed = |versions: &BTreeSet<String>| versions.iter().cloned().collect::<Vec<_>>().join(", ");
        let (from, to) = (listed(&self.from), listed(&self.to));
        let name = &self.name;
        match self.status {
            // One of its versions can go without another that takes its place, or the other way round.
            PackageStatus::Upgraded if to.is_empty() => write!(formatter, "removed: {name}: {from}"),
            PackageStatus::Upgraded if from.is_empty() => write!(formatter, "added: {name}: {to}"),
            PackageStatus::Upgraded => {
                let major = if self.major { " to another major" } else { "" };
                write!(formatter, "upgraded{major}: {name}: {from} -> {to}")
            }
            PackageStatus::Added => write!(formatter, "added: {name}: {to}"),
            PackageStatus::Removed => write!(formatter, "removed: {name}: {from}"),
            PackageStatus::UpToDate => write!(formatter, "up to date: {name}: {to}"),
            PackageStatus::Left => write!(formatter, "left: {name}: {to}"),
        }?;
        if self.direct && self.status == PackageStatus::Upgraded {
            formatter.write_str(" (direct)")?;
        }
        self.reason.iter().try_for_each(|reason| write!(formatter, ": {reason}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who asks, by its name and its version, and what it gets of `a`.
    type Asks<'text> = &'text [(&'text str, &'text str, &'text [&'text str])];

    fn contents(asks: Asks) -> Contents {
        let mut contents = Contents::default();
        for (who, version, gets) in asks {
            let gets = gets.iter().map(|version| parse(version).unwrap()).collect();
            contents.gets.insert(((*who).to_owned(), parse(version)), BTreeMap::from([("a".to_owned(), gets)]));
        }
        contents
    }

    #[test]
    fn a_package_goes_back_when_somebody_gets_an_older_one() {
        let cases: &[(Asks, Asks, bool)] = &[
            // Each on its own line, and one of them goes back.
            (
                &[("./.", "", &["1.0.5"]), ("./b", "", &["2.0.3"])],
                &[("./.", "", &["1.0.6"]), ("./b", "", &["2.0.2"])],
                true,
            ),
            // Several become fewer.
            (
                &[("x", "1.0.0", &["8.1.2"]), ("y", "1.0.0", &["8.1.4"]), ("z", "1.0.0", &["9.2.3"])],
                &[("x", "1.0.0", &["8.1.2"]), ("y", "2.0.0", &["9.3.0"]), ("z", "1.0.0", &["9.3.0"])],
                false,
            ),
            // One in between appears.
            (
                &[("x", "1.0.0", &["6.16.0"]), ("y", "1.0.0", &["6.17.1"])],
                &[("x", "1.0.0", &["6.16.0"]), ("y", "1.0.0", &["6.17.2"]), ("z", "1.0.0", &["6.16.3"])],
                false,
            ),
            // Who asks for it moves, and takes what was fixed back.
            (&[("x", "1.0.0", &["1.0.5"])], &[("x", "1.0.1", &["1.0.4"])], true),
            (&[("x", "1.0.0", &["1.0.5"])], &[("x", "2.0.0", &["1.0.4"])], false),
            (&[("x", "1.0.0", &["1.0.5"]), ("x", "1.1.0", &["1.0.4"])], &[("x", "1.1.0", &["1.0.4"])], false),
            // To another major, and by two names.
            (&[("x", "1.0.0", &["2.0.3"])], &[("x", "1.0.0", &["1.9.0"])], true),
            (&[("x", "1.0.0", &["1.0.5", "2.0.3"])], &[("x", "1.0.0", &["1.0.5", "2.0.4"])], false),
            (&[("x", "1.0.0", &["1.0.5", "2.0.3"])], &[("x", "1.0.0", &["1.0.4", "2.0.3"])], true),
            (&[("x", "1.0.0", &["1.0.5"])], &[], false),
        ];
        for (before, after, is_lowered) in cases {
            assert_eq!(!lowered(&contents(before), &contents(after)).is_empty(), *is_lowered, "{before:?} {after:?}");
        }
    }

    #[test]
    fn a_line_that_was_not_there_is_another_major() {
        for (before, after, is_major) in [
            (&["2.0.71"][..], &["3.0.10"][..], true),
            (&["8.1.2", "8.1.4", "9.2.3"], &["8.1.2", "9.3.0"], false),
            (&["1.0.0"], &["1.0.1", "2.0.0"], true),
            (&["0.1.0"], &["0.2.0"], true),
            (&[], &["1.0.0"], false),
        ] {
            let of = |versions: &[&str]| Versions {
                numbers: versions.iter().map(|version| (*version).to_owned()).collect(),
                ..Versions::default()
            };
            assert_eq!(is_to_another_major(&of(before), &of(after)), is_major, "{before:?} {after:?}");
        }
    }
}
