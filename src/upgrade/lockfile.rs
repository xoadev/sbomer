//! Moves the packages of a lockfile with the tool that wrote it. What is said of them comes from comparing the lockfile
//! before and after, and not from what the tool prints.

use super::back::{self, Back, Copy, Graph, Weight, line};
use super::cargo::Cargo;
use super::exact::{self, Moved, Outcome, Project};
use super::pnpm::Pnpm;
use super::{Place, Status};
use crate::address::LOCAL;
use crate::network::Network;
use crate::package::{self, Packages};
use crate::reference;
use crate::registry::{Registry, Source, Stop, Wait};
use crate::tool::Trouble;
use crate::{lockfile, tracked};
use cargo_lock::Version;
use serde::Serialize;
use std::cell::RefCell;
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
    pub no_major: bool,
    /// The files that change before the lockfile does, as they will be left.
    pub changed: &'job HashMap<String, String>,
    /// The files that have been read, as they were the first time.
    pub originals: &'job RefCell<HashMap<String, String>>,
}

impl Job<'_> {
    pub fn read(&self, file: &str) -> Result<String, String> {
        if let Some(text) = self.changed.get(file) {
            return Ok(text.clone());
        }
        if let Some(text) = self.originals.borrow().get(file) {
            return Ok(text.clone());
        }
        let text = reference::read_file(self.root, file).map_err(|error| format!("{file}: {error}"))?;
        self.originals.borrow_mut().insert(file.to_owned(), text.clone());
        Ok(text)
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

/// Those of one package that a lockfile has.
#[derive(Default)]
pub struct Versions {
    pub numbers: BTreeSet<String>,
    /// Those that the repository asks for itself.
    direct: BTreeSet<String>,
    /// The names of those that need it.
    dependents: BTreeSet<String>,
}

#[derive(Default)]
pub struct Contents {
    /// By the name of each package.
    pub versions: BTreeMap<String, Versions>,
    graph: Graph,
}

/// What is said of a lockfile.
#[derive(Serialize)]
pub struct LockfileRow {
    file: String,
    pub status: Status,
    /// Those that move, and those that were asked for by their name.
    packages: Vec<PackageRow>,
    /// Who gets an older version, which others had, while the newer one stays for others too.
    goes_back: Vec<BackRow>,
    /// How many others there are, which stay as they were.
    unchanged: usize,
    reason: Option<String>,
}

#[derive(Serialize)]
struct BackRow {
    /// With its type.
    name: String,
    from: String,
    to: String,
    who: Option<String>,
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
    /// It goes to a major that was not there, or a manifest asks for another one.
    major: bool,
    /// The other majors that have to move with this one.
    together: Vec<String>,
    /// Where a manifest asks for it with an exact version.
    places: Vec<Place>,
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
    for package in packages.iter().filter(|package| !is_own(&package.purl)) {
        for needed in package.needs.iter().filter_map(|purl| names.get(purl.as_str())) {
            if let Some(needed) = versions.get_mut(&needed.name) {
                needed.dependents.insert(package.name.clone());
            }
        }
    }
    let copy = |purl: &str| {
        let package = names.get(purl)?;
        Some(Copy { name: package.name.clone(), version: package.version.as_deref().and_then(parse) })
    };
    let mut graph = Graph::default();
    for package::Link { who, whose, alias, gets, purl } in &packages.links {
        let asker = whose
            .as_deref()
            .map_or_else(|| Some(Copy { name: who.trim_start_matches("./").to_owned(), version: None }), copy);
        let (Some(asker), Some(got)) = (asker, copy(purl)) else { continue };
        graph.copies.insert(who.clone(), asker);
        graph.copies.insert(gets.clone(), got);
        graph.gets.entry(who.clone()).or_default().push((alias.clone(), gets.clone()));
    }
    for package in packages.iter().filter(|_| packages.links.is_empty()) {
        let own = Copy { name: package.name.clone(), version: None };
        graph.copies.insert(package.purl.clone(), copy(&package.purl).unwrap_or(own));
        let got = package.needs.iter().filter_map(|purl| Some((copy(purl)?.name, purl.clone())));
        graph.gets.insert(package.purl.clone(), got.collect());
    }
    Ok(Contents { versions, graph })
}

fn parse(version: &str) -> Option<Version> {
    Version::parse(version).ok()
}

pub fn steps_back(before: &Contents, after: &Contents) -> BTreeSet<Back> {
    back::steps_back(&before.graph, &after.graph)
}

/// Works out a lockfile, and says what happens to it and the new text of each file that changes, itself included.
pub fn upgrade(job: &Job, wait: Wait, network: &mut Network) -> (LockfileRow, HashMap<String, String>) {
    match work(job, wait, network) {
        Ok(Work { packages, goes_back, mut changed }) => {
            let is_moved = |row: &&PackageRow| !matches!(row.status, PackageStatus::UpToDate | PackageStatus::Left);
            let moved = packages.iter().filter(is_moved).count();
            let gone_or_moved = packages.iter().filter(|row| row.status != PackageStatus::Added).count();
            let status = match moved {
                // Somebody can get another version of those that there were.
                0 if changed.get(job.file).is_some_and(|text| text != job.text) => Status::Upgraded,
                0 if packages.iter().any(|row| row.status == PackageStatus::Left) => Status::Left,
                0 => Status::UpToDate,
                _ => Status::Upgraded,
            };
            let unchanged = job.before.versions.len() - gone_or_moved;
            let row = LockfileRow { file: job.file.to_owned(), status, packages, goes_back, unchanged, reason: None };
            changed.retain(|file, text| file != job.file || text != job.text);
            (row, changed)
        }
        Err(Stop::Left(reason)) => {
            (LockfileRow::still(job.file, Status::Left, job.before.versions.len(), reason), HashMap::new())
        }
        Err(Stop::Failed(reason)) => {
            (LockfileRow::still(job.file, Status::Failed, job.before.versions.len(), reason), HashMap::new())
        }
    }
}

/// What the tool of a lockfile does to it.
#[derive(Default)]
struct Work {
    packages: Vec<PackageRow>,
    goes_back: Vec<BackRow>,
    /// The new text of the lockfile and of the manifests.
    changed: HashMap<String, String>,
}

fn work(job: &Job, wait: Wait, network: &mut Network) -> Result<Work, Stop> {
    let registry = registry(job.file).ok_or_else(not_yet)?;
    if !job.before.versions.keys().any(|name| job.wants(name)) {
        return Ok(Work::default());
    }
    let project: Box<dyn Project> = match registry {
        Registry::Cargo => Box::new(Cargo::new(job)?),
        _ => Box::new(Pnpm::new(job)?),
    };
    project.update()?;
    let Moved { mut outcomes, manifests } = exact::upgrade(job, project.as_ref(), job.no_major, wait, network)?;
    let text = project.lockfile()?;
    let after = read(job.file, &text)?;
    if let Some(reason) = lost_fix(job.before, &after, registry, network)? {
        return Err(Stop::Left(reason));
    }
    let mut goes_back = Vec::new();
    for back in steps_back(job.before, &after) {
        let source = Source::new(registry, &back.name).map_err(Stop::Left)?;
        let date = source.dates(network)?.get(&back.from.to_string()).copied();
        let name = source.to_string();
        let row = BackRow { name, from: back.from.to_string(), to: back.to.to_string(), who: back.who };
        // One that has not waited a week is a fix that somebody asked for without it.
        if back.weight == Weight::Stops || Wait::a_week().refuses(date).is_some() {
            return Err(Stop::Left(format!("its tool goes back: {row}")));
        }
        goes_back.extend((back.weight == Weight::IsSaid).then_some(row));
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
        } else if job.names.contains(name) || outcomes.get(name).is_some_and(|outcome| outcome.reason.is_some()) {
            PackageStatus::UpToDate
        } else {
            continue;
        };
        let new: BTreeSet<String> = to.numbers.difference(&from.numbers).cloned().collect();
        let dates = if new.is_empty() { HashMap::new() } else { source.dates(network)? };
        for version in new.iter().filter(|version| !project.is_unwaited(name, version)) {
            if let Some(reason) = Wait::a_week().refuses(dates.get(version).copied()) {
                return Err(Stop::Left(format!("its tool takes {source} {version}, which {reason}")));
            }
        }
        let outcome = outcomes.remove(name).unwrap_or_default();
        let (status, reason) = match status {
            PackageStatus::UpToDate if outcome.reason.is_some() => (PackageStatus::Left, outcome.reason.clone()),
            PackageStatus::UpToDate => match not_taken(&source, to, wait, network)? {
                Some(reason) => (PackageStatus::Left, Some(reason)),
                None => (status, None),
            },
            _ if job.now && !new.is_empty() => (status, Some(ages(&new, &dates, wait))),
            _ => (status, outcome.reason.clone()),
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
            direct: is_direct(from, to),
            major: outcome.is_major || is_to_another_major(from, to),
            together: outcome.together.iter().map(|other| format!("{}/{other}", registry.kind())).collect(),
            places: outcome.places(),
            reason,
        });
    }
    let mut changed = manifests;
    changed.insert(job.file.to_owned(), text);
    Ok(Work { packages: rows, goes_back, changed })
}

/// Whether the repository asks itself for one of the versions that come or go, or for any when none does.
fn is_direct(from: &Versions, to: &Versions) -> bool {
    let mut moves = from.numbers.symmetric_difference(&to.numbers).peekable();
    if moves.peek().is_none() {
        return !to.direct.is_empty();
    }
    moves.any(|version| from.direct.contains(version) || to.direct.contains(version))
}

/// The last net: a version that goes away while only older ones of its line are left can be a fix that somebody has just
/// asked for, whoever got it, when it is less than a week old.
pub fn lost_fix(
    before: &Contents,
    after: &Contents,
    registry: Registry,
    network: &mut Network,
) -> Result<Option<String>, Stop> {
    let none = Versions::default();
    for (name, from) in &before.versions {
        let lost = left_with_older(from, after.versions.get(name).unwrap_or(&none));
        if lost.is_empty() {
            continue;
        }
        let source = Source::new(registry, name).map_err(Stop::Left)?;
        let dates = source.dates(network)?;
        if let Some(lost) = lost.iter().find(|lost| Wait::a_week().refuses(dates.get(**lost).copied()).is_some()) {
            return Ok(Some(format!("its tool takes {source} {lost} away, and leaves only older ones of its line")));
        }
    }
    Ok(None)
}

/// The versions that go away while only older ones of their line are left.
fn left_with_older<'versions>(from: &'versions Versions, to: &'versions Versions) -> Vec<&'versions String> {
    let is_left = |gone: &&String| {
        let Some(gone) = parse(gone) else { return false };
        let of_its_line =
            to.numbers.iter().filter_map(|version| parse(version)).filter(|left| line(left) == line(&gone));
        of_its_line.max().is_some_and(|newest| newest < gone)
    };
    from.numbers.difference(&to.numbers).filter(is_left).collect()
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

impl Outcome {
    /// Where its version is written, when it moves.
    fn places(&self) -> Vec<Place> {
        let Some(to) = &self.to else { return Vec::new() };
        let place = |(file, line, from): &(String, usize, String)| Place {
            file: file.clone(),
            line: *line,
            from: from.clone(),
            to: to.to_string(),
        };
        self.places.iter().map(place).collect()
    }
}

impl LockfileRow {
    pub fn still(file: &str, status: Status, unchanged: usize, reason: String) -> Self {
        LockfileRow {
            file: file.to_owned(),
            status,
            packages: Vec::new(),
            goes_back: Vec::new(),
            unchanged,
            reason: Some(reason),
        }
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
        self.packages.iter().try_for_each(|package| write!(formatter, "\n  {package}"))?;
        self.goes_back.iter().try_for_each(|back| write!(formatter, "\n  goes back: {back}"))
    }
}

impl fmt::Display for BackRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {} -> {}", self.name, self.from, self.to)?;
        self.who.iter().try_for_each(|who| write!(formatter, " for {who}"))
    }
}

impl fmt::Display for PackageRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let listed = |versions: &BTreeSet<String>| versions.iter().cloned().collect::<Vec<_>>().join(", ");
        let (from, to) = (listed(&self.from), listed(&self.to));
        let name = &self.name;
        let major = if self.major { " another major" } else { "" };
        match self.status {
            // One of its versions can go without another that takes its place, or the other way round.
            PackageStatus::Upgraded if to.is_empty() => write!(formatter, "removed: {name}: {from}"),
            PackageStatus::Upgraded if from.is_empty() => write!(formatter, "added{major}: {name}: {to}"),
            PackageStatus::Upgraded if self.major => write!(formatter, "upgraded to{major}: {name}: {from} -> {to}"),
            PackageStatus::Upgraded => write!(formatter, "upgraded: {name}: {from} -> {to}"),
            PackageStatus::Added => write!(formatter, "added: {name}: {to}"),
            PackageStatus::Removed => write!(formatter, "removed: {name}: {from}"),
            PackageStatus::UpToDate => write!(formatter, "up to date: {name}: {to}"),
            PackageStatus::Left => write!(formatter, "left: {name}: {to}"),
        }?;
        if self.direct && self.status == PackageStatus::Upgraded {
            formatter.write_str(" (direct)")?;
        }
        if !self.places.is_empty() {
            let places: Vec<_> = self.places.iter().map(|place| format!("{}:{}", place.file, place.line)).collect();
            write!(formatter, " in {}", places.join(", "))?;
        }
        if !self.together.is_empty() {
            write!(formatter, ", together with {}", self.together.join(", "))?;
        }
        self.reason.iter().try_for_each(|reason| write!(formatter, ": {reason}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
