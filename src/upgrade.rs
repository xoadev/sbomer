//! Moves the versions that have a name, and the packages of the lockfiles, to newer ones. Each name ends in one line of the output, moved or not, and moves in
//! every place or in none.

mod back;
mod cargo;
mod exact;
mod lockfile;
mod pnpm;

use self::lockfile::{Job, LockfileRow};
use crate::check::{comparable, is_pinned, unique};
use crate::config::{Config, FILE, Reference, Target};
use crate::dockerfile::{self, Image};
use crate::network::Network;
use crate::number::{Number, Written};
use crate::package::{self, Packages};
use crate::pattern::pattern;
use crate::problem::Problem;
use crate::reference::{self, Position, Version};
use crate::registry::{Answer, Offer, Registry, Source, Stop, Wait};
use crate::{JSON_FORMAT, Outcome, action};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use time::OffsetDateTime;

pub struct Options {
    pub dry_run: bool,
    pub no_major: bool,
    /// Without waiting for a version to be a week old.
    pub now: bool,
    pub json: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Upgraded,
    UpToDate,
    /// On purpose: nobody knows a newer one, or something says to wait.
    Left,
    Failed,
}

impl fmt::Display for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Status::Upgraded => "upgraded",
            Status::UpToDate => "up to date",
            Status::Left => "left",
            Status::Failed => "failed",
        })
    }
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

pub fn run(root: &Path, config: &Config, names: &[String], options: &Options) -> Result<Outcome, String> {
    let all: IndexSet<&str> =
        config.references().filter(|reference| is_version(reference)).map(Reference::name).collect();
    let repository = Repository::read(root, config);
    for name in names.iter().filter(|name| !all.contains(name.as_str())) {
        if !repository.lockfiles.iter().any(|locked| locked.names(name)) {
            let all = Vec::from_iter(all).join(", ");
            return Err(format!("{FILE} has no version named `{name}`, only {all}, nor does a lockfile have it"));
        }
    }
    let wait = if options.now { Wait::none() } else { Wait::a_week() };
    let mut upgrade = Upgrade {
        network: Network::new()?,
        wait,
        no_major: options.no_major,
        repository,
        edits: BTreeMap::new(),
        originals: RefCell::default(),
    };
    let mut rows = Vec::new();
    for name in all.into_iter().filter(|name| names.is_empty() || names.iter().any(|wanted| wanted == name)) {
        rows.push(upgrade.row(name));
    }
    rows.extend(upgrade.repository.broken_lockfiles());
    let mut network = std::mem::take(&mut upgrade.network);
    let (lockfiles, new) = upgrade.lockfiles(&mut network, root, names);
    if !options.dry_run {
        write(&upgrade.changed(root, new)?)?;
    }
    let stdout = if options.json {
        let document = json!({ "format": JSON_FORMAT, "names": rows, "lockfiles": lockfiles });
        serde_json::to_string_pretty(&document).expect("the rows are only text and numbers") + "\n"
    } else {
        let rows = rows.iter().map(|row| format!("{row}\n"));
        rows.chain(lockfiles.iter().map(|lockfile| format!("{lockfile}\n"))).collect()
    };
    let stderr =
        if options.dry_run { "sbomer: nothing is written, because of --dry-run\n".to_owned() } else { String::new() };
    let statuses = rows.iter().map(|row| row.status).chain(lockfiles.iter().map(|lockfile| lockfile.status));
    let problems = statuses.into_iter().any(|status| status == Status::Failed);
    Ok(Outcome { stdout, stderr, problems })
}

fn is_version(reference: &Reference) -> bool {
    matches!(reference.target, Target::Version { .. })
}

struct Changed {
    path: PathBuf,
    original: String,
    new: String,
}

/// Writes every file, or leaves them all as they were.
fn write(changed: &[Changed]) -> Result<(), String> {
    for Changed { path, original, .. } in changed {
        if !std::fs::read_to_string(path).is_ok_and(|text| text == *original) {
            return Err(format!("{} has changed meanwhile, so nothing is written: try again", path.display()));
        }
    }
    for (index, Changed { path, new, .. }) in changed.iter().enumerate() {
        let Err(error) = std::fs::write(path, new) else { continue };
        let mut message = format!("cannot write {}, so nothing is changed: {error}", path.display());
        // The one that failed can be half written.
        for Changed { path, original, .. } in &changed[..=index] {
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
    /// The one of its names that says what it is.
    name: String,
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

struct Locked<'config> {
    file: &'config str,
    path: PathBuf,
    packages: LockedPackages,
}

impl Locked<'_> {
    /// The name of a package without its type, when it is one of those that this lockfile can have and sbomer moves.
    fn package<'name>(&self, name: &'name str) -> Option<&'name str> {
        let (kind, package) = package::typed(name).ok()??;
        (lockfile::registry(self.file)?.kind() == kind).then_some(package)
    }

    fn names(&self, name: &str) -> bool {
        let LockedPackages::Known { purls, .. } = &self.packages else { return false };
        let purl = self
            .package(name)
            .and_then(|package| package::purl(lockfile::registry(self.file)?.kind(), package, None, &[]).ok());
        purl.is_some_and(|purl| purls.contains(&purl.to_lowercase()))
    }
}

enum LockedPackages {
    Known {
        text: String,
        /// Without their version, in lower case.
        purls: BTreeSet<String>,
    },
    /// The text of one that sbomer cannot read.
    Text(String),
    /// One that is not even text.
    Unknown,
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
        if let Target::Lockfile = reference.target {
            let bytes = std::fs::read(&path).map_err(|error| format!("cannot read the file: {error}"))?;
            // Two components can have the same one.
            if !self.lockfiles.iter().any(|locked| locked.path == path) {
                let packages = locked_packages(&reference.file, bytes);
                self.lockfiles.push(Locked { file: &reference.file, path: path.clone(), packages });
            }
            return Ok((path, Vec::new()));
        }
        let text = reference::read_file(root, &reference.file)?;
        let versions = reference::read_in(&text, reference)?;
        // Through a link, only one of its two names may be a Dockerfile's.
        let linked = root.canonicalize().ok().and_then(|root| path.strip_prefix(root).ok()?.to_str());
        let names = [Some(reference.file.as_str()), linked].into_iter().flatten();
        let name = names.into_iter().find(|name| has_images(name));
        if name.is_some() || !self.files.contains_key(&path) {
            let name = name.unwrap_or(&reference.file).to_owned();
            self.files.insert(path.clone(), File { images: images(&name, &text), name, text });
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

    /// The text of a lockfile.
    fn lockfile(&self, path: &Path) -> Option<String> {
        let locked = self.lockfiles.iter().find(|locked| locked.path == path)?;
        if let LockedPackages::Known { text, .. } = &locked.packages { Some(text.clone()) } else { None }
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

    /// The packages that `sbomer.yaml` names too, with their type.
    fn held(&self) -> BTreeSet<String> {
        let names = self.readings.iter().map(|reading| reading.reference).filter(|reference| is_version(reference));
        let sources = names.filter_map(|reference| {
            let name = reference.name();
            let typed = || package::typed(name).ok()?.and_then(|(kind, package)| Source::of(kind, package)?.ok());
            self.config.sources.get(name).cloned().or_else(typed).or_else(|| Source::known(name))
        });
        sources.map(|source| source.to_string()).collect()
    }

    /// Why the package of a source cannot move without a lockfile.
    fn lock(&self, source: &Source) -> Result<Option<String>, String> {
        if !matches!(source.registry, Registry::Npm | Registry::Cargo | Registry::PyPi) {
            return Ok(None);
        }
        let purl = package::purl(source.registry.kind(), &source.package, None, &[])?.to_lowercase();
        let reason = self.lockfiles.iter().find_map(|Locked { file, packages, .. }| {
            let may_have_it = match packages {
                LockedPackages::Known { purls, .. } if purls.contains(&purl) => {
                    return Some(format!("{source} is also in {file}, which has to move with it"));
                }
                LockedPackages::Known { .. } => false,
                LockedPackages::Text(text) => source.is_named_in(text),
                // Bun's old one, which only has packages of npm.
                LockedPackages::Unknown => source.registry == Registry::Npm || !file.ends_with("bun.lockb"),
            };
            may_have_it.then(|| format!("{source} may be in {file}, which sbomer cannot read"))
        });
        Ok(reason)
    }
}

fn locked_packages(file: &str, bytes: Vec<u8>) -> LockedPackages {
    let Ok(text) = String::from_utf8(bytes) else { return LockedPackages::Unknown };
    let mut packages = Packages::default();
    match crate::lockfile::read(file, &text, &HashMap::new(), &mut packages) {
        Ok(()) => {
            let purls = packages.iter().map(|package| without_version(&package.purl).to_lowercase()).collect();
            LockedPackages::Known { text, purls }
        }
        Err(_) => LockedPackages::Text(text),
    }
}

/// An `@` or a `?` in a name is encoded.
fn without_version(purl: &str) -> &str {
    purl.split(['@', '?']).next().unwrap_or(purl)
}

fn has_images(file: &str) -> bool {
    dockerfile::is_dockerfile(file) || action::is_action(file)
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
        if tags.is_empty()
            && let Some(beside) = what_it_belongs_to(&file.text, position)
        {
            return Err(format!("in {name}:{} {beside}, which would not move with it", position.line));
        }
        Ok(Spot { file: name, path, position, written, tags })
    }
}

/// What is beside a number that nothing else reads, and would no longer be true with another one.
fn what_it_belongs_to(text: &str, position: &Position) -> Option<&'static str> {
    static LONGER_AFTER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:[\w+@${-]|\.[\dxX*])"));
    static LONGER_BEFORE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\d\.?$"));
    static HASH: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(?i)\b(?:md5|sha-?(?:1|224|256|384|512))\b|(?:@|\b(?:rev|ref|commit)\W{1,3})[0-9a-f]{7,}\b")
    });
    static HEXADECIMAL: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b[0-9a-f]{7,}\b"));
    // A date has only digits, and a word only letters.
    let is_hash = |word: &str| {
        let digits = word.bytes().filter(u8::is_ascii_digit).count();
        word.len() >= 40 || (digits > 0 && digits < word.len())
    };
    if LONGER_AFTER.is_match(&text[position.end..]) || LONGER_BEFORE.is_match(&text[..position.start]) {
        return Some("it is a part of a longer version");
    }
    let line = whole_line(text, position);
    let has_hash = HASH.is_match(&line) || HEXADECIMAL.find_iter(&line).any(|word| is_hash(word.as_str()));
    has_hash.then_some("there is a digest, a hash or a commit in its line")
}

/// The line of a position, with those that a `\` joins to it. A comment between them does not part them.
fn whole_line(text: &str, position: &Position) -> String {
    let own = position.line - 1;
    let mut whole = Vec::new();
    let mut continues = false;
    for (index, line) in text.lines().enumerate() {
        if !continues {
            if index > own {
                break;
            }
            whole.clear();
        }
        whole.push(line);
        let is_between = continues && (line.trim().is_empty() || line.trim_start().starts_with('#'));
        continues = is_between || line.trim_end().ends_with('\\');
    }
    whole.join("\n")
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
    wait: Wait,
    no_major: bool,
    repository: Repository<'config>,
    /// What has been decided for each file.
    edits: BTreeMap<PathBuf, Edits>,
    /// The manifests of the lockfiles, as they were.
    originals: RefCell<HashMap<String, String>>,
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
        let Upgrade { network, wait, no_major, repository, edits, .. } = self;
        let spots = spots(repository, name)?;
        let current: BTreeSet<&Number> = spots.iter().map(|spot| &spot.written.number).collect();
        let asked = ask(repository, name, &spots, network)?;
        let (chosen, reason) = choose(&current, &asked, *no_major, *wait, network)?;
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
        verify(repository, name, &spots, &chosen, edits, &moved)?;
        *edits = moved;
        Ok(Row {
            to: Some(chosen.number.to_string()),
            major: current.iter().any(|current| chosen.number.is_major_from(current)),
            places,
            ..Row::new(name, Status::Upgraded, Vec::new(), reason)
        })
    }

    /// What happens to each lockfile, and the new text of those that change.
    fn lockfiles(
        &self,
        network: &mut Network,
        root: &Path,
        names: &[String],
    ) -> (Vec<LockfileRow>, HashMap<String, String>) {
        let mut changed = self.changed_files();
        let mut new = HashMap::new();
        let held = self.repository.held();
        let Upgrade { wait, no_major, repository, .. } = self;
        let mut rows = Vec::new();
        for locked in repository
            .lockfiles
            .iter()
            .filter(|locked| names.is_empty() || names.iter().any(|name| locked.names(name) && !held.contains(name)))
        {
            let LockedPackages::Known { text, .. } = &locked.packages else {
                let reason = "sbomer cannot read it".to_owned();
                rows.push(LockfileRow::still(locked.file, Status::Left, 0, reason));
                continue;
            };
            let before = match lockfile::read(locked.file, text) {
                Ok(contents) => contents,
                Err(Stop::Left(reason) | Stop::Failed(reason)) => {
                    rows.push(LockfileRow::still(locked.file, Status::Left, 0, reason));
                    continue;
                }
            };
            // By the name that the lockfile gives them: a registry does not tell capitals apart.
            let packages = |names: &mut dyn Iterator<Item = &String>| {
                let asked: Vec<_> = names.filter_map(|name| locked.package(name)).collect();
                let is_asked = |name: &&String| asked.iter().any(|asked| asked.eq_ignore_ascii_case(name));
                before.versions.keys().filter(is_asked).cloned().collect::<BTreeSet<_>>()
            };
            let job = Job {
                root,
                file: locked.file,
                text,
                before: &before,
                names: &packages(&mut names.iter()),
                held: &packages(&mut held.iter()),
                now: wait.is_none(),
                no_major: *no_major,
                changed: &changed,
                originals: &self.originals,
            };
            let (row, own) = lockfile::upgrade(&job, *wait, network);
            rows.push(row);
            // Two lockfiles can share a manifest.
            changed.extend(own.clone());
            new.extend(own);
        }
        (rows, new)
    }

    /// The new text of each file that changes, by every name that a reference gives it.
    fn changed_files(&self) -> HashMap<String, String> {
        let readings = self.repository.readings.iter().filter_map(|Reading { reference, read }| {
            let (path, _) = read.as_ref().ok()?;
            let edits = self.edits.get(path)?;
            Some((reference.file.clone(), edited(&self.repository.files[path].text, edits)))
        });
        readings.collect()
    }

    /// Each file that changes, as it is and as it has to be. What a lockfile does to its manifests goes after what the
    /// names do, which it has already.
    fn changed(&self, root: &Path, by_lockfiles: HashMap<String, String>) -> Result<Vec<Changed>, String> {
        let by_names = self.edits.iter().map(|(path, edits)| {
            let original = self.repository.files[path].text.clone();
            (path.clone(), (edited(&original, edits), original))
        });
        let mut changed: BTreeMap<PathBuf, (String, String)> = by_names.collect();
        for (file, text) in by_lockfiles {
            let path = reference::inside(root, &file)?;
            let original = match changed.remove(&path) {
                Some((_, original)) => original,
                None => {
                    let read = self.originals.borrow().get(&file).cloned();
                    read.or_else(|| self.repository.lockfile(&path)).expect("what changes has been read")
                }
            };
            changed.insert(path, (text, original));
        }
        let changed = changed.into_iter().map(|(path, (new, original))| Changed { path, original, new });
        Ok(changed.filter(|changed| changed.original != changed.new).collect())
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
        let bytes = position.start..position.end;
        if spots.iter().any(|spot| spot.path == path && spot.position.overlaps(&bytes)) {
            let line = position.line;
            return Err(Stop::Left(format!(
                "two of its references read a part of the same, {}:{line}",
                reference.file
            )));
        }
        spots.push(Spot::new(&repository.files[path], &reference.file, path, position).map_err(Stop::Left)?);
    }
    if spots.iter().any(|spot| !spot.written.number.has_form_of(&spots[0].written.number)) {
        return Err(Stop::Left("its versions are written with a different count of numbers".to_owned()));
    }
    let numbers = || spots.iter().map(|spot| &spot.written.number);
    if numbers().any(|one| numbers().any(|other| one != other && one.is_same_version(other))) {
        return Err(Stop::Left("it has the same version written in two ways".to_owned()));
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
        && let Some(reason) = repository.lock(source)?
    {
        return Err(Stop::Left(reason));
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
    wait: Wait,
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
        if newest_here.is_newer_than(newest) {
            return Err(Stop::Left(format!("the newest of {label} is {newest}, older than the one here")));
        }
        candidates.extend(numbers);
    }
    // Places that differ can all move to the newest of them.
    candidates.retain(|number| number.is_newer_than(newest_here) || (number == newest_here && current.len() > 1));
    let mut reason = None;
    for number in candidates.iter().rev() {
        let is_twin = |other: &Number| other != number && other.is_same_version(number);
        let refused = if candidates.iter().any(is_twin) {
            "is written in two ways in its registry".to_owned()
        } else if no_major && current.iter().any(|current| number.is_major_from(current)) {
            "is another major version".to_owned()
        } else {
            match ask_all(number, asked, wait, network)? {
                Ok((digests, published)) => {
                    // Without the wait, its age is said.
                    let age = wait.is_none().then(|| format!("{number} is {}", wait.age(published)));
                    let reason = [age, reason].into_iter().flatten().collect::<Vec<_>>().join("; ");
                    let chosen = Chosen { number: number.clone(), digests };
                    return Ok((Some(chosen), Some(reason).filter(|reason| !reason.is_empty())));
                }
                Err(refused) => refused,
            }
        };
        reason.get_or_insert_with(|| format!("{number} {refused}"));
    }
    if reason.is_none() && current.len() > 1 {
        reason = Some(format!("its places differ, and no source has {newest_here} written like that"));
    }
    Ok((None, reason))
}

/// The digest of each image at a version and the last date of all its sources, or why one of the sources refuses it.
fn ask_all<'read>(
    number: &Number,
    asked: &[Asked<'read>],
    wait: Wait,
    network: &mut Network,
) -> Result<Result<(Digests<'read>, Option<OffsetDateTime>), String>, String> {
    let mut digests = Vec::new();
    let mut last = None;
    for Asked { offer, tag, .. } in asked {
        match offer.ask(number, wait, network)? {
            Answer::Yes { digest, published } => {
                digests.extend(tag.zip(digest));
                last = last.max(published);
            }
            Answer::No(refused) => return Ok(Err(refused)),
        }
    }
    Ok(Ok((digests, last)))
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

/// Reads the files as they would be left, after what was `decided` for the names before: each reference has the new version, and each image that does not move is the same.
fn verify(
    repository: &Repository,
    name: &str,
    spots: &[Spot],
    chosen: &Chosen,
    decided: &BTreeMap<PathBuf, Edits>,
    edits: &BTreeMap<PathBuf, Edits>,
) -> Result<(), Stop> {
    let stop = |file: &str| {
        Stop::Left(format!("{file} would not read {} after writing it, so it has to be changed by hand", chosen.number))
    };
    for Reading { reference, read } in repository.readings.iter().filter(|reading| reading.reference.name() == name) {
        let Ok((path, versions)) = read else { continue };
        let File { text, name: file, images: original } = &repository.files[path];
        let before = match decided.get(path) {
            Some(decided) => &images(file, &edited(text, decided)),
            None => original,
        };
        let text = edited(text, &edits[path]);
        let after = reference::read_in(&text, reference).map_err(|_| stop(&reference.file))?;
        let count = |versions: &[Version]| versions.iter().map(|version| version.positions.len()).sum::<usize>();
        let has_number = |version: &Version| {
            Written::parse(comparable(reference, version)).is_some_and(|written| written.number == chosen.number)
        };
        if count(&after) != count(versions) || !after.iter().all(has_number) {
            return Err(stop(&reference.file));
        }
        let after = images(file, &text);
        let in_place =
            |image: &Image| spots.iter().any(|spot| spot.path == path && spot.position.overlaps(&image.bytes));
        let is_right = |((original, before), after): ((&Image, &Image), &Image)| {
            let version = match Tag::parse(original) {
                Some(tag) if in_place(original) => chosen.version_of(&tag),
                _ => before.version.clone(),
            };
            (&before.name, &version) == (&after.name, &after.version)
        };
        if before.len() != after.len() || !original.iter().zip(before).zip(&after).all(is_right) {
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
        let major = if self.major { " to another major" } else { "" };
        write!(formatter, "{}{major}: {}", self.status, self.name)?;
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
