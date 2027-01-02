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

pub const WAIT_IN_DAYS: u64 = 7;

/// What is asked of a lockfile, whatever its tool.
pub struct Job<'job> {
    pub root: &'job Path,
    pub file: &'job str,
    pub text: &'job str,
    /// The packages that it has, by their name.
    pub before: &'job BTreeMap<String, Versions>,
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
        self.before.keys().filter(|name| self.wants(name)).cloned().collect()
    }
}

pub struct Updated {
    pub text: String,
}

/// Those of one package that a lockfile has.
#[derive(Default)]
pub struct Versions {
    pub numbers: BTreeSet<String>,
    direct: bool,
    /// The names of those that need it.
    dependents: BTreeSet<String>,
}

pub struct Contents {
    pub versions: BTreeMap<String, Versions>,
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
    /// The repository asks for it itself.
    direct: bool,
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

pub fn tool_failed(tool: &str, trouble: Trouble) -> Stop {
    Stop::Failed(match trouble {
        Trouble::NotInstalled => format!("{tool} is not installed, or not in the PATH"),
        Trouble::Failed(reason) => format!("{tool} fails: {reason}"),
    })
}

/// The packages of a lockfile, if all come from the registry of their kind.
pub fn read(file: &str, text: &str) -> Result<Contents, Stop> {
    let registry = registry(file).ok_or_else(|| Stop::Left("sbomer does not move this lockfile yet".to_owned()))?;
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
        known.direct |= package.direct;
        names.insert(package.purl.as_str(), package.name.as_str());
    }
    for package in packages.iter().filter(|package| !is_own(&package.purl)) {
        for name in package.needs.iter().filter_map(|purl| names.get(purl.as_str())) {
            if let Some(needed) = versions.get_mut(*name) {
                needed.dependents.insert(package.name.clone());
            }
        }
    }
    Ok(Contents { versions })
}

/// The packages with a new version that is older than each of those that it takes the place of.
pub fn lowered(before: &BTreeMap<String, Versions>, after: &BTreeMap<String, Versions>) -> BTreeSet<String> {
    let parse = |version: &String| Version::parse(version).ok();
    let is_lowered = |(name, after): &(&String, &Versions)| {
        let Some(before) = before.get(*name) else { return false };
        let gone: Vec<_> = before.numbers.difference(&after.numbers).filter_map(parse).collect();
        let mut new = after.numbers.difference(&before.numbers).filter_map(parse);
        !gone.is_empty() && new.any(|new| gone.iter().all(|gone| new < *gone))
    };
    after.iter().filter(is_lowered).map(|(name, _)| name.clone()).collect()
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
            let unchanged = job.before.len() - gone_or_moved;
            let row = LockfileRow { file: job.file.to_owned(), status, packages, unchanged, reason: None };
            (row, Some(text).filter(|text| text != job.text))
        }
        Err(Stop::Left(reason)) => (LockfileRow::still(job.file, Status::Left, job.before.len(), reason), None),
        Err(Stop::Failed(reason)) => (LockfileRow::still(job.file, Status::Failed, job.before.len(), reason), None),
    }
}

fn moved(job: &Job, wait: Wait, network: &mut Network) -> Result<(Vec<PackageRow>, String), Stop> {
    let text = if job.before.keys().any(|name| job.wants(name)) {
        let Updated { text } = match registry(job.file) {
            Some(Registry::Cargo) => cargo::update(job)?,
            _ => pnpm::update(job)?,
        };
        text
    } else {
        job.text.to_owned()
    };
    let after = read(job.file, &text)?.versions;
    let lowered = lowered(job.before, &after);
    if !lowered.is_empty() {
        return Err(Stop::Left(format!("its tool goes back to an older {}", Vec::from_iter(lowered).join(", "))));
    }
    let registry = registry(job.file).expect("it has been read");
    let none = Versions::default();
    let names: BTreeSet<&String> = job.before.keys().chain(after.keys()).collect();
    let mut rows = Vec::new();
    for name in names {
        let (from, to) = (job.before.get(name).unwrap_or(&none), after.get(name).unwrap_or(&none));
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
        let (status, reason) = match status {
            PackageStatus::UpToDate => match not_taken(&source, to, wait, network)? {
                Some(reason) => (PackageStatus::Left, Some(reason)),
                None => (status, None),
            },
            _ if job.now && !new.is_empty() => (status, Some(ages(&source, &new, wait, network)?)),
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
            direct: from.direct || to.direct,
            reason,
        });
    }
    Ok((rows, text))
}

/// Why a package that was asked for does not move to a newer version, when there is one.
fn not_taken(source: &Source, here: &Versions, wait: Wait, network: &mut Network) -> Result<Option<String>, Stop> {
    let parse = |version: &str| Version::parse(version).ok();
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
    if here.direct {
        who.push("the repository");
    }
    Ok(Some(format!("{newer} is out, and not in what is asked for by {}", who.join(", "))))
}

/// When each new version is from.
fn ages(source: &Source, versions: &BTreeSet<String>, wait: Wait, network: &mut Network) -> Result<String, Stop> {
    let offer = source.offer(network)?;
    let ages = versions.iter().map(|version| format!("{version} is {}", wait.age(offer.published(version))));
    Ok(ages.collect::<Vec<_>>().join(", "))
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
            PackageStatus::Upgraded => write!(formatter, "upgraded: {name}: {from} -> {to}"),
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
