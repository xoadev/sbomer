//! Moves the versions that have a name to newer ones. Each name ends in one line of the output, moved or not, and moves in
//! every place or in none.

use crate::check::{comparable, is_pinned, unique};
use crate::config::{Config, FILE, Reference, Target};
use crate::dockerfile::{self, Image};
use crate::network::Network;
use crate::number::{Number, Written};
use crate::package::{self, Packages};
use crate::problem::Problem;
use crate::reference::{self, Position, Version};
use crate::registry::{Answer, Offer, Registry, Source};
use crate::{JSON_FORMAT, Outcome, action, lockfile};
use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

pub struct Options {
    pub dry_run: bool,
    pub no_major: bool,
    pub json: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Upgraded,
    UpToDate,
    /// On purpose: nobody knows a newer one, or something says to wait.
    Left,
    Failed,
}

/// What is said of a name.
#[derive(Serialize)]
struct Row {
    name: String,
    status: Status,
    /// As the files have them, without an image's variant.
    from: Vec<String>,
    to: Option<String>,
    major: bool,
    places: Vec<Place>,
    /// Why it is not at a newer version.
    reason: Option<String>,
}

#[derive(Serialize)]
struct Place {
    file: String,
    line: usize,
    from: String,
    to: String,
}

/// Why a name does not move.
enum Stop {
    Left(String),
    Failed(String),
}

/// What a registry or a file says of what is wrong.
impl From<String> for Stop {
    fn from(reason: String) -> Self {
        Stop::Failed(reason)
    }
}

pub fn run(root: &Path, config: &Config, names: &[String], options: &Options) -> Result<Outcome, String> {
    let all: IndexSet<&str> =
        config.references().filter(|reference| is_version(reference)).map(Reference::name).collect();
    if let Some(unknown) = names.iter().find(|name| !all.contains(name.as_str())) {
        return Err(format!("{FILE} has no version named `{unknown}`, only {}", Vec::from_iter(all).join(", ")));
    }
    let mut upgrade = Upgrade {
        network: Network::new()?,
        now: OffsetDateTime::now_utc(),
        no_major: options.no_major,
        repository: Repository::read(root, config),
        edits: BTreeMap::new(),
    };
    let mut rows = Vec::new();
    for name in all.into_iter().filter(|name| names.is_empty() || names.iter().any(|wanted| wanted == name)) {
        rows.push(upgrade.row(name));
    }
    rows.extend(upgrade.repository.broken_lockfiles());
    if !options.dry_run {
        write(&upgrade.changed())?;
    }
    let stdout = if options.json {
        let document = json!({ "format": JSON_FORMAT, "names": rows });
        serde_json::to_string_pretty(&document).expect("the rows are only text and numbers") + "\n"
    } else {
        rows.iter().map(|row| format!("{row}\n")).collect()
    };
    let stderr =
        if options.dry_run { "sbomer: nothing is written, because of --dry-run\n".to_owned() } else { String::new() };
    Ok(Outcome { stdout, stderr, problems: rows.iter().any(|row| row.status == Status::Failed) })
}

fn is_version(reference: &Reference) -> bool {
    matches!(reference.target, Target::Version { .. })
}

/// Writes every file, or leaves them all as they were.
fn write(changed: &[(&Path, &str, String)]) -> Result<(), String> {
    for (index, (path, _, text)) in changed.iter().enumerate() {
        let Err(error) = std::fs::write(path, text) else { continue };
        let mut message = format!("cannot write {}, so nothing is changed: {error}", path.display());
        // The one that failed can be half written.
        for (path, original, _) in &changed[..=index] {
            let is_whole = || std::fs::read_to_string(path).is_ok_and(|text| text == *original);
            if std::fs::write(path, original).is_err() && !is_whole() {
                message += &format!("; {} could not be put back: git has it", path.display());
            }
        }
        return Err(message);
    }
    Ok(())
}

/// A file that a reference names. Two paths can lead to the same one.
struct File {
    text: String,
    images: Vec<Image>,
}

struct Reading<'config> {
    reference: &'config Reference,
    /// The key of its file, and what it reads there.
    read: Result<(PathBuf, Vec<Version>), String>,
}

struct Repository<'config> {
    config: &'config Config,
    files: HashMap<PathBuf, File>,
    readings: Vec<Reading<'config>>,
    lockfiles: Vec<Locked<'config>>,
}

/// What a lockfile has, by the purls without their version, or its text when sbomer cannot read it.
struct Locked<'config> {
    file: &'config str,
    packages: Result<BTreeSet<String>, String>,
}

impl<'config> Repository<'config> {
    fn read(root: &Path, config: &'config Config) -> Self {
        let mut repository = Repository { config, files: HashMap::new(), readings: Vec::new(), lockfiles: Vec::new() };
        for reference in config.references() {
            let read = repository.reference(root, reference);
            repository.readings.push(Reading { reference, read });
        }
        repository
    }

    fn reference(&mut self, root: &Path, reference: &'config Reference) -> Result<(PathBuf, Vec<Version>), String> {
        let path = reference::inside(root, &reference.file)?;
        let text = reference::read_file(root, &reference.file)?;
        let versions = reference::read_in(&text, reference)?;
        if let Target::Lockfile = reference.target {
            let mut packages = Packages::default();
            let read = lockfile::read(&reference.file, &text, &HashMap::new(), &mut packages);
            let packages = packages.iter().map(|package| without_version(&package.purl).to_owned()).collect();
            self.lockfiles.push(Locked { file: &reference.file, packages: read.map(|()| packages).map_err(|_| text) });
        } else {
            let images = images(&reference.file, &text);
            self.files.entry(path.clone()).or_insert(File { text, images });
        }
        Ok((path, versions))
    }

    /// Those that are not there or cannot be opened: what they have is unknown.
    fn broken_lockfiles(&self) -> Vec<Row> {
        let readings = self.readings.iter().filter(|reading| !is_version(reading.reference));
        let broken = readings.filter_map(|Reading { reference, read }| {
            let reason = Problem::broken(reference, read.as_ref().err()?).message;
            Some(Row::new(reference.name(), Status::Failed, Vec::new(), Some(reason)))
        });
        broken.collect()
    }

    /// Each place of a name, or what is wrong with the first one that is broken.
    fn places(&self, name: &str) -> Result<Vec<(&Reference, &Path, &Version, &Position)>, Stop> {
        let mut places = Vec::new();
        for Reading { reference, read } in self.readings.iter().filter(|reading| reading.reference.name() == name) {
            let (path, versions) = read.as_ref().map_err(|reason| Problem::broken(reference, reason).message)?;
            for version in versions {
                places.extend(version.positions.iter().map(|position| (*reference, path.as_path(), version, position)));
            }
        }
        Ok(places)
    }

    /// Another name that reads some of the same bytes.
    fn sharer(&self, name: &str, path: &Path, position: &Position) -> Option<&str> {
        let overlaps = |reading: &&Reading| {
            let Ok((other, versions)) = &reading.read else { return false };
            let mut positions = versions.iter().flat_map(|version| &version.positions);
            other == path && positions.any(|other| other.overlaps(&(position.start..position.end)))
        };
        let mut others = self.readings.iter().filter(|reading| reading.reference.name() != name);
        others.find(overlaps).map(|reading| reading.reference.name())
    }

    /// The lockfile that has the package of a source, or that may have it.
    fn locks(&self, source: &Source) -> Result<Option<&'config str>, String> {
        if !matches!(source.registry, Registry::Npm | Registry::Cargo | Registry::PyPi) {
            return Ok(None);
        }
        let purl = package::purl(source.registry.kind(), &source.package, None, &[])?;
        let has_it = |locked: &&Locked| match &locked.packages {
            Ok(packages) => packages.contains(&purl),
            Err(text) => text.contains(&source.package),
        };
        Ok(self.lockfiles.iter().find(has_it).map(|locked| locked.file))
    }
}

/// An `@` or a `?` in a name is encoded.
fn without_version(purl: &str) -> &str {
    purl.split(['@', '?']).next().unwrap_or(purl)
}

fn images(file: &str, text: &str) -> Vec<Image> {
    if dockerfile::is_dockerfile(file) {
        return dockerfile::images(text);
    }
    let uses = if action::is_action(file) { action::uses(text).unwrap_or_default() } else { Vec::new() };
    uses.into_iter().filter(|used| used.is_image).map(|used| used.from).collect()
}

/// An image's version in its parts.
#[derive(PartialEq, Eq)]
struct Tag<'text> {
    repository: &'text str,
    prefix: &'static str,
    number: Number,
    /// Its variant, with its dash.
    suffix: &'text str,
    digest: Option<&'text str>,
}

impl<'text> Tag<'text> {
    fn parse(image: &'text Image) -> Option<Self> {
        let Written { prefix, number, .. } = exact(reference::without_variant(&image.version))?;
        let (tag, digest) =
            image.version.split_once('@').map_or((image.version.as_str(), None), |(tag, digest)| (tag, Some(digest)));
        let suffix = &tag[prefix.len() + number.as_str().len()..];
        let prefix = if prefix.is_empty() { "" } else { "v" };
        Some(Tag { repository: &image.name, prefix, number, suffix, digest })
    }

    /// Whether the same tag is asked for both.
    fn is_asked_as(&self, other: &Tag) -> bool {
        (self.repository, self.prefix, self.suffix) == (other.repository, other.prefix, other.suffix)
    }
}

/// A version that is a number and nothing else, and always the same one.
fn exact(version: &str) -> Option<Written<'_>> {
    Written::parse(version).filter(|written| written.suffix.is_empty() && is_pinned(version))
}

/// Where a name is written, and what has to be there for it to move.
struct Spot<'read> {
    file: &'read str,
    path: &'read Path,
    position: &'read Position,
    written: Written<'read>,
    /// The images that take their version from there.
    tags: Vec<Tag<'read>>,
}

impl<'read> Spot<'read> {
    fn new(file: &'read File, name: &'read str, path: &'read Path, position: &'read Position) -> Result<Self, String> {
        let raw = &file.text[position.start..position.end];
        let not_exact = || format!("`{}` is not an exact version made only of numbers", position.text);
        let images = file.images.iter().filter(|image| position.overlaps(&image.bytes));
        let tags: Vec<Tag> = images.map(Tag::parse).collect::<Option<_>>().ok_or_else(not_exact)?;
        let written = if tags.is_empty() { exact(raw) } else { Written::parse(raw) }.ok_or_else(not_exact)?;
        let is_whole = |tag: &Tag| tag.number == written.number && tag.digest.is_none_or(|digest| raw.contains(digest));
        if !tags.iter().all(is_whole) {
            return Err(format!("its tag or its digest is not written whole in {name}:{}", position.line));
        }
        Ok(Spot { file: name, path, position, written, tags })
    }
}

/// A source, and what it has.
struct Asked<'read> {
    label: String,
    offer: Offer,
    /// The image that it is asked for.
    tag: Option<&'read Tag<'read>>,
}

/// Of each image of a name, at one version.
type Digests<'read> = Vec<(&'read Tag<'read>, String)>;

/// The version that a name takes.
struct Chosen<'read> {
    number: Number,
    digests: Digests<'read>,
}

/// By the start of what it replaces, its end and what is written there.
type Edits = BTreeMap<usize, (usize, String)>;

struct Upgrade<'config> {
    network: Network,
    now: OffsetDateTime,
    no_major: bool,
    repository: Repository<'config>,
    /// What has been decided for each file.
    edits: BTreeMap<PathBuf, Edits>,
}

impl Upgrade<'_> {
    fn row(&mut self, name: &str) -> Row {
        let from = self.repository.places(name).map(|places| {
            let versions = places.iter().map(|(reference, _, version, _)| comparable(reference, version).to_owned());
            unique(versions)
        });
        let from = from.unwrap_or_default();
        match self.upgrade(name) {
            Ok(row) => Row { from, ..row },
            Err(Stop::Left(reason)) => Row::new(name, Status::Left, from, Some(reason)),
            Err(Stop::Failed(reason)) => Row::new(name, Status::Failed, from, Some(reason)),
        }
    }

    fn upgrade(&mut self, name: &str) -> Result<Row, Stop> {
        let Upgrade { network, now, no_major, repository, edits } = self;
        let spots = spots(repository, name)?;
        let current: BTreeSet<&Number> = spots.iter().map(|spot| &spot.written.number).collect();
        let asked = ask(repository, name, &spots, network)?;
        let (chosen, reason) = choose(&current, &asked, *no_major, *now, network)?;
        let Some(chosen) = chosen else {
            return match reason {
                Some(reason) => Err(Stop::Left(reason)),
                None => Ok(Row::new(name, Status::UpToDate, Vec::new(), None)),
            };
        };
        let mut moved = edits.clone();
        let mut places = Vec::new();
        for spot in &spots {
            let text = chosen.written_in(spot);
            places.push(Place {
                file: spot.file.to_owned(),
                line: spot.position.line,
                from: spot.position.text.clone(),
                to: text.clone(),
            });
            let position = spot.position;
            moved.entry(spot.path.to_owned()).or_default().insert(position.start, (position.end, text));
        }
        verify(repository, name, &spots, &chosen, &moved)?;
        *edits = moved;
        Ok(Row {
            to: Some(chosen.number.to_string()),
            major: current.iter().any(|current| chosen.number.is_major_from(current)),
            places,
            ..Row::new(name, Status::Upgraded, Vec::new(), reason)
        })
    }

    /// Each file that changes, as it is and as it has to be.
    fn changed(&self) -> Vec<(&Path, &str, String)> {
        let files = self.edits.iter().map(|(path, edits)| {
            let original = self.repository.files[path].text.as_str();
            (path.as_path(), original, edited(original, edits))
        });
        files.filter(|(_, original, text)| original != text).collect()
    }
}

fn edited(text: &str, edits: &Edits) -> String {
    let mut edited = String::new();
    let mut kept = 0;
    for (start, (end, new)) in edits {
        edited += &text[kept..*start];
        edited += new;
        kept = *end;
    }
    edited + &text[kept..]
}

/// Every place of a name that can move, or why it cannot.
fn spots<'read>(repository: &'read Repository, name: &str) -> Result<Vec<Spot<'read>>, Stop> {
    let places = repository.places(name)?;
    if let Some(exception) = repository.config.exceptions.iter().find(|exception| exception.name == name) {
        return Err(Stop::Left(format!("it has an exception until {}: {}", exception.until, exception.reason)));
    }
    let mut spots: Vec<Spot> = Vec::new();
    for (reference, path, _, position) in places {
        if let Some(other) = repository.sharer(name, path, position) {
            let line = position.line;
            return Err(Stop::Left(format!("`{other}` is written in the same place, {}:{line}", reference.file)));
        }
        // Two components can name the same place.
        if spots.iter().any(|spot| spot.path == path && spot.position == position) {
            continue;
        }
        spots.push(Spot::new(&repository.files[path], &reference.file, path, position).map_err(Stop::Left)?);
    }
    if spots.iter().any(|spot| !spot.written.number.has_form_of(&spots[0].written.number)) {
        return Err(Stop::Left("its versions are written with a different count of numbers".to_owned()));
    }
    Ok(spots)
}

/// Asks the sources of a name: its images and what `sources` says, or else its type, or else what sbomer knows.
fn ask<'read>(
    repository: &Repository,
    name: &str,
    spots: &'read [Spot<'read>],
    network: &mut Network,
) -> Result<Vec<Asked<'read>>, Stop> {
    let mut tags: Vec<&Tag> = Vec::new();
    for tag in spots.iter().flat_map(|spot| &spot.tags) {
        if !tags.iter().any(|known| known.is_asked_as(tag)) {
            tags.push(tag);
        }
    }
    let mut source = repository.config.sources.get(name).cloned();
    if tags.is_empty() && source.is_none() {
        source = match package::typed(name)? {
            Some((kind, package)) => match Source::of(kind, package) {
                Some(source) => Some(source?),
                None => return Err(Stop::Left(format!("sbomer does not ask the registry of `{kind}`"))),
            },
            None => Source::known(name),
        };
        if source.is_none() {
            let reason = format!("sbomer does not know where it is published: say it in `sources` of {FILE}");
            return Err(Stop::Left(reason));
        }
    }
    if let Some(source) = &source
        && let Some(lockfile) = repository.locks(source)?
    {
        return Err(Stop::Left(format!("{source} is also in {lockfile}, which has to move with it")));
    }
    if let Some(tag) = tags.iter().find(|tag| dockerfile::host(tag.repository).is_some()) {
        return Err(Stop::Left(format!(
            "{} is not in Docker Hub, and no other registry dates its tags",
            tag.repository
        )));
    }
    let mut asked = Vec::new();
    for tag in tags {
        let Source { package, .. } = Source::new(Registry::DockerHub, tag.repository).map_err(Stop::Left)?;
        let offer = Offer::of_image(&package, vec![tag.prefix], tag.suffix, network)?;
        asked.push(Asked { label: format!("docker/{package}"), offer, tag: Some(tag) });
    }
    if let Some(source) = source {
        asked.push(Asked { label: source.to_string(), offer: source.offer(network)?, tag: None });
    }
    Ok(asked)
}

/// The newest version that every source has and that is old enough, and why a newer one is not taken.
fn choose<'read>(
    current: &BTreeSet<&Number>,
    asked: &[Asked<'read>],
    no_major: bool,
    now: OffsetDateTime,
    network: &mut Network,
) -> Result<(Option<Chosen<'read>>, Option<String>), Stop> {
    let newest_here = *current.last().expect("a name has one place at least");
    let mut candidates = BTreeSet::new();
    for Asked { label, offer, .. } in asked {
        let mut numbers = offer.numbers();
        numbers.retain(|number| number.has_form_of(newest_here));
        let Some(newest) = numbers.iter().max() else {
            return Err(Stop::Left(format!("{label} has no version with as many numbers as {newest_here}")));
        };
        if newest < newest_here {
            return Err(Stop::Left(format!("the newest of {label} is {newest}, older than the one here")));
        }
        candidates.extend(numbers);
    }
    // Places that differ can all move to the newest of them.
    candidates.retain(|number| number > newest_here || (number == newest_here && current.len() > 1));
    let mut reason = None;
    for number in candidates.into_iter().rev() {
        let refused = if no_major && current.iter().any(|current| number.is_major_from(current)) {
            "is another major version".to_owned()
        } else {
            match ask_all(&number, asked, now, network)? {
                Ok(digests) => return Ok((Some(Chosen { number, digests }), reason)),
                Err(refused) => refused,
            }
        };
        reason.get_or_insert_with(|| format!("{number} {refused}"));
    }
    Ok((None, reason))
}

/// The digest of each image at a version, or why one of the sources refuses it.
fn ask_all<'read>(
    number: &Number,
    asked: &[Asked<'read>],
    now: OffsetDateTime,
    network: &mut Network,
) -> Result<Result<Digests<'read>, String>, String> {
    let mut digests = Vec::new();
    for Asked { offer, tag, .. } in asked {
        match offer.ask(number, now, network)? {
            Answer::Yes(digest) => digests.extend(tag.zip(digest)),
            Answer::No(refused) => return Ok(Err(refused)),
        }
    }
    Ok(Ok(digests))
}

impl Chosen<'_> {
    fn digest(&self, tag: &Tag) -> Option<&str> {
        self.digests.iter().find(|(asked, _)| asked.is_asked_as(tag)).map(|(_, digest)| digest.as_str())
    }

    fn written_in(&self, spot: &Spot) -> String {
        let Written { prefix, suffix, .. } = spot.written;
        let digests = spot.tags.iter().find_map(|tag| tag.digest.zip(self.digest(tag)));
        let suffix = digests.map_or_else(|| suffix.to_owned(), |(old, new)| suffix.replace(old, new));
        format!("{prefix}{}{suffix}", self.number)
    }

    fn version_of(&self, tag: &Tag) -> String {
        let digest = tag.digest.and_then(|_| self.digest(tag)).map(|digest| format!("@{digest}")).unwrap_or_default();
        format!("{}{}{}{digest}", tag.prefix, self.number, tag.suffix)
    }
}

/// Reads the files as they would be left: each reference has the new version, and each image that does not move is the same.
fn verify(
    repository: &Repository,
    name: &str,
    spots: &[Spot],
    chosen: &Chosen,
    edits: &BTreeMap<PathBuf, Edits>,
) -> Result<(), Stop> {
    let stop = |file: &str| {
        Stop::Left(format!("{file} would not read {} after writing it, so it has to be changed by hand", chosen.number))
    };
    for Reading { reference, read } in repository.readings.iter().filter(|reading| reading.reference.name() == name) {
        let Ok((path, versions)) = read else { continue };
        let File { text, images: before } = &repository.files[path];
        let text = edited(text, &edits[path]);
        let after = reference::read_in(&text, reference).map_err(|_| stop(&reference.file))?;
        let count = |versions: &[Version]| versions.iter().map(|version| version.positions.len()).sum::<usize>();
        let has_number = |version: &Version| {
            Written::parse(comparable(reference, version)).is_some_and(|written| written.number == chosen.number)
        };
        if count(&after) != count(versions) || !after.iter().all(has_number) {
            return Err(stop(&reference.file));
        }
        let after = images(&reference.file, &text);
        let in_place =
            |image: &Image| spots.iter().any(|spot| spot.path == path && spot.position.overlaps(&image.bytes));
        let is_right = |(before, after): (&Image, &Image)| {
            let version = match Tag::parse(before) {
                Some(tag) if in_place(before) => chosen.version_of(&tag),
                _ => before.version.clone(),
            };
            (&before.name, &version) == (&after.name, &after.version)
        };
        if before.len() != after.len() || !before.iter().zip(&after).all(is_right) {
            return Err(stop(&reference.file));
        }
    }
    Ok(())
}

impl Row {
    fn new(name: &str, status: Status, from: Vec<String>, reason: Option<String>) -> Self {
        Row { name: name.to_owned(), status, from, to: None, major: false, places: Vec::new(), reason }
    }
}

impl fmt::Display for Row {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = match self.status {
            Status::Upgraded if self.major => "upgraded to another major",
            Status::Upgraded => "upgraded",
            Status::UpToDate => "up to date",
            Status::Left => "left",
            Status::Failed => "failed",
        };
        write!(formatter, "{status}: {}", self.name)?;
        if !self.from.is_empty() {
            write!(formatter, ": {}", self.from.join(", "))?;
        }
        if let Some(to) = &self.to {
            let mut lines: IndexMap<&str, Vec<String>> = IndexMap::new();
            for place in &self.places {
                lines.entry(&place.file).or_default().push(place.line.to_string());
            }
            let places: Vec<_> = lines.iter().map(|(file, lines)| format!("{file}:{}", lines.join(","))).collect();
            write!(formatter, " -> {to} in {}", places.join(", "))?;
        }
        match &self.reason {
            Some(reason) if self.to.is_some() => write!(formatter, " ({reason})"),
            Some(reason) => write!(formatter, ": {reason}"),
            None => Ok(()),
        }
    }
}
