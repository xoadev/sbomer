//! The registries that `upgrade` asks for the versions of a name. What they answer is text from outside: only a plain
//! number, a date and a digest leave this module.

use crate::network::Network;
use crate::number::{Number, Written};
use crate::pattern::pattern;
use crate::reference;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const MINIMUM_AGE: Duration = Duration::days(7);

/// How long a version has to be out before it is taken.
#[derive(Clone, Copy)]
pub struct Wait {
    now: OffsetDateTime,
    minimum_age: Duration,
}

impl Wait {
    pub fn a_week() -> Self {
        Wait { now: OffsetDateTime::now_utc(), minimum_age: MINIMUM_AGE }
    }

    pub fn none() -> Self {
        Wait { minimum_age: Duration::ZERO, ..Wait::a_week() }
    }

    pub fn is_none(&self) -> bool {
        self.minimum_age.is_zero()
    }

    /// Why a version is not taken, as the end of a sentence.
    pub fn refuses(&self, published: Option<OffsetDateTime>) -> Option<String> {
        match published {
            None => Some("has no date in its registry".to_owned()),
            Some(published) if self.now - published < self.minimum_age => {
                Some(format!("is from {}, less than a week ago", published.date()))
            }
            Some(_) => None,
        }
    }

    /// To follow a version.
    pub fn age(&self, published: Option<OffsetDateTime>) -> String {
        let Some(published) = published else { return "of an unknown date".to_owned() };
        match (self.now - published).whole_days() {
            0 => format!("from {}, less than a day ago", published.date()),
            1 => format!("from {}, 1 day ago", published.date()),
            days => format!("from {}, {days} days ago", published.date()),
        }
    }
}

/// Names without a type whose source sbomer knows. One is here only if its registry has all its releases, with their
/// dates.
const KNOWN: [(&str, Registry, &str); 11] = [
    ("bun", Registry::GitHub, "oven-sh/bun"),
    ("deno", Registry::GitHub, "denoland/deno"),
    ("flutter", Registry::Flutter, "flutter"),
    ("gradle", Registry::GitHub, "gradle/gradle"),
    ("node", Registry::GitHub, "nodejs/node"),
    ("npm", Registry::Npm, "npm"),
    ("opentofu", Registry::GitHub, "opentofu/opentofu"),
    ("pnpm", Registry::Npm, "pnpm"),
    ("rust", Registry::GitHub, "rust-lang/rust"),
    ("terraform", Registry::GitHub, "hashicorp/terraform"),
    ("uv", Registry::PyPi, "uv"),
];

/// Images of Docker Hub whose newest number may not be a release to take, each with the reason.
const LEFT_IMAGES: [(&str, &str); 1] = [(
    "ubuntu",
    "Docker Hub has its versions before they are out and does not mark them, and whoever uses it decides when to leave an LTS",
)];

// None of them lets a part start with a dot or a dash, nor have what means something in an address.
static NPM_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^(?:@[A-Za-z0-9_][\w.-]*/)?[A-Za-z0-9_][\w.-]*$"));
static CARGO_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^[A-Za-z][\w-]*$"));
static PYPI_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^[A-Za-z0-9](?:[\w.-]*[A-Za-z0-9])?$"));
static GITHUB_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_][\w.-]*$"));
static DOCKER_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9_.-]*(?:/[a-z0-9][a-z0-9_.-]*)?$"));
static FLUTTER_NAME: LazyLock<Regex> = LazyLock::new(|| pattern("^flutter$"));

static TAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^\w[\w.-]{0,127}$"));
static DIGEST: LazyLock<Regex> = LazyLock::new(|| pattern(r"^sha256:[0-9a-f]{64}$"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u)^[\w.~+/=-]+$"));
static PYPI_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| pattern(r"[-_.]+"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registry {
    Npm,
    Cargo,
    PyPi,
    GitHub,
    DockerHub,
    /// It only has Flutter.
    Flutter,
}

impl Registry {
    /// By the type of its packages.
    fn of(kind: &str) -> Option<Self> {
        Some(match kind {
            "npm" => Registry::Npm,
            "cargo" => Registry::Cargo,
            "pypi" => Registry::PyPi,
            "github" => Registry::GitHub,
            "docker" => Registry::DockerHub,
            _ => return None,
        })
    }

    pub fn kind(self) -> &'static str {
        match self {
            Registry::Npm => "npm",
            Registry::Cargo => "cargo",
            Registry::PyPi => "pypi",
            Registry::GitHub => "github",
            Registry::DockerHub => "docker",
            Registry::Flutter => "flutter",
        }
    }

    fn names(self) -> &'static Regex {
        match self {
            Registry::Npm => &NPM_NAME,
            Registry::Cargo => &CARGO_NAME,
            Registry::PyPi => &PYPI_NAME,
            Registry::GitHub => &GITHUB_NAME,
            Registry::DockerHub => &DOCKER_NAME,
            Registry::Flutter => &FLUTTER_NAME,
        }
    }
}

/// Where the versions of a name are published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub registry: Registry,
    /// Checked: it can go in an address, but for the `/` of npm.
    pub package: String,
}

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.registry.kind(), self.package)
    }
}

impl Source {
    /// None for a type whose registry sbomer does not ask.
    pub fn of(kind: &str, package: &str) -> Option<Result<Self, String>> {
        Registry::of(kind).map(|registry| Source::new(registry, package))
    }

    pub fn known(name: &str) -> Option<Self> {
        let (_, registry, package) = KNOWN.into_iter().find(|(known, ..)| *known == name)?;
        Some(Source { registry, package: package.to_owned() })
    }

    pub fn new(registry: Registry, package: &str) -> Result<Self, String> {
        if !registry.names().is_match(package) {
            return Err(format!("`{package}` is not a name that {} can have", registry.kind()));
        }
        let package = match registry {
            Registry::PyPi => in_pypi(package),
            _ => package.to_owned(),
        };
        Ok(Source { registry, package })
    }

    /// Whether a text has the name of the package, in any of the forms that its registry takes as the same.
    pub fn is_named_in(&self, text: &str) -> bool {
        let text = if self.registry == Registry::PyPi { in_pypi(text) } else { text.to_lowercase() };
        text.contains(&self.package.to_lowercase())
    }

    /// When each version was published, whatever version it is. Only of npm and Cargo, whose lockfiles are moved.
    pub fn dates(&self, network: &mut Network) -> Result<HashMap<String, OffsetDateTime>, String> {
        let dates = match self.registry {
            Registry::Npm => npm_document(&self.package, network)?.time,
            Registry::Cargo => cargo_index(&self.package, network)?
                .into_iter()
                .filter_map(|CargoVersion { vers, pubtime, .. }| Some((vers, pubtime?.into())))
                .collect(),
            _ => HashMap::new(),
        };
        Ok(dates.into_iter().filter_map(|(version, text)| Some((version, date(text.as_str()?)?))).collect())
    }

    /// What the registry has, but for what its authors took back or mark as a pre-release.
    pub fn offer(&self, network: &mut Network) -> Result<Offer, Stop> {
        let package = self.package.as_str();
        Ok(Offer::Releases(match self.registry {
            Registry::Npm => npm(package, network)?,
            Registry::Cargo => cargo(package, network)?,
            Registry::PyPi => pypi(package, network)?,
            Registry::GitHub => github(package, network)?,
            Registry::Flutter => flutter(network)?,
            Registry::DockerHub => return Offer::of_image(package, vec!["", "v"], "", network),
        }))
    }
}

/// Why a name does not move.
pub enum Stop {
    /// On purpose.
    Left(String),
    Failed(String),
}

/// What a registry or a file says of what is wrong.
impl From<String> for Stop {
    fn from(reason: String) -> Self {
        Stop::Failed(reason)
    }
}

pub struct Release {
    number: Number,
    /// None when its registry does not say it.
    published: Option<OffsetDateTime>,
}

/// The versions of a name that one source has.
pub enum Offer {
    Releases(Vec<Release>),
    Tags {
        repository: String,
        tags: HashSet<String>,
        /// What a tag has before its number, the first that there is, and after it.
        prefixes: Vec<&'static str>,
        suffix: String,
    },
}

/// See <https://packaging.python.org/en/latest/specifications/name-normalization/>.
fn in_pypi(name: &str) -> String {
    PYPI_SEPARATOR.replace_all(name, "-").to_lowercase()
}

/// What is said of a version when it is asked for.
pub enum Answer {
    /// It can be taken.
    Yes {
        /// Of an image.
        digest: Option<String>,
        published: Option<OffsetDateTime>,
    },
    /// Why it is left, as the end of a sentence.
    No(String),
}

impl Offer {
    /// The tags of an image that have the variant of `suffix`: `-slim`, or nothing.
    pub fn of_image(
        repository: &str,
        prefixes: Vec<&'static str>,
        suffix: &str,
        network: &mut Network,
    ) -> Result<Self, Stop> {
        let name = repository.strip_prefix("library/").unwrap_or(repository);
        if let Some((_, reason)) = LEFT_IMAGES.iter().find(|(left, _)| *left == name) {
            return Err(Stop::Left((*reason).to_owned()));
        }
        let tags = tags(repository, network)?;
        Ok(Offer::Tags { repository: repository.to_owned(), tags, prefixes, suffix: suffix.to_owned() })
    }

    /// Of an image, those of any variant.
    pub fn numbers(&self) -> Vec<Number> {
        match self {
            Offer::Releases(releases) => releases.iter().map(|release| release.number.clone()).collect(),
            Offer::Tags { tags, .. } => tags.iter().filter_map(|tag| number_of_tag(tag)).collect(),
        }
    }

    /// The newest release and why it would be refused, or the newest that would not. Not of an image.
    pub fn newest(&self, wait: Wait) -> [Option<(&Number, Option<String>)>; 2] {
        let releases = if let Offer::Releases(releases) = self { releases.as_slice() } else { &[] };
        let with_refusal = || releases.iter().map(|release| (&release.number, wait.refuses(release.published)));
        let newest = |releases: &mut dyn Iterator<Item = _>| releases.max_by_key(|(number, _): &(&Number, _)| *number);
        [newest(&mut with_refusal().filter(|(_, refusal)| refusal.is_none())), newest(&mut with_refusal())]
    }

    pub fn ask(&self, number: &Number, wait: Wait, network: &mut Network) -> Result<Answer, String> {
        match self {
            Offer::Releases(releases) => {
                let Some(release) = releases.iter().find(|release| release.number == *number) else {
                    return Ok(Answer::No("is not in all its sources".to_owned()));
                };
                let yes = Answer::Yes { digest: None, published: release.published };
                Ok(wait.refuses(release.published).map_or(yes, Answer::No))
            }
            Offer::Tags { repository, tags, prefixes, suffix } => {
                let mut names = prefixes.iter().map(|prefix| format!("{prefix}{number}{suffix}"));
                let Some(tag) = names.find(|tag| tags.contains(tag)) else {
                    return Ok(Answer::No(format!("has no image {repository}:{}{number}{suffix}", prefixes[0])));
                };
                let Pushed { digest, published } = pushed(repository, &tag, network)?;
                let refused = wait.refuses(published);
                Ok(refused.map_or(Answer::Yes { digest: Some(digest), published }, Answer::No))
            }
        }
    }
}

fn date(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

fn read<Answer: DeserializeOwned>(host: &str, text: &str) -> Result<Answer, String> {
    // The error of the parser could say what the registry wrote.
    serde_json::from_str(text).map_err(|_| format!("{host} answered something that sbomer does not understand"))
}

#[derive(Deserialize)]
struct NpmVersion {
    #[serde(default)]
    deprecated: serde_json::Value,
}

#[derive(Deserialize)]
struct NpmDocument {
    #[serde(rename = "dist-tags")]
    tags: HashMap<String, String>,
    versions: HashMap<String, NpmVersion>,
    time: HashMap<String, serde_json::Value>,
}

fn npm_document(package: &str, network: &mut Network) -> Result<NpmDocument, String> {
    const HOST: &str = "registry.npmjs.org";
    read(HOST, &network.get(HOST, &package.replace('/', "%2f"), &[])?)
}

fn npm(package: &str, network: &mut Network) -> Result<Vec<Release>, Stop> {
    let document = npm_document(package, network)?;
    // What is above it is published for whoever asks for it by its tag.
    let latest = document.tags.get("latest").and_then(|latest| Number::parse(latest));
    let latest = latest.ok_or_else(|| Stop::Left(format!("npm/{package} has no `latest` that is only numbers")))?;
    let releases = document.versions.iter().filter_map(|(version, NpmVersion { deprecated })| {
        let number = Number::parse(version)?;
        let is_deprecated = !matches!(deprecated, serde_json::Value::Null | serde_json::Value::Bool(false))
            && deprecated.as_str() != Some("");
        let is_ahead = number.is_newer_than(&latest);
        let published = document.time.get(version).and_then(|time| date(time.as_str()?));
        (!is_deprecated && !is_ahead).then_some(Release { number, published })
    });
    Ok(releases.collect())
}

#[derive(Deserialize)]
struct CargoVersion {
    vers: String,
    yanked: bool,
    pubtime: Option<String>,
}

fn cargo_index(package: &str, network: &mut Network) -> Result<Vec<CargoVersion>, String> {
    const HOST: &str = "index.crates.io";
    // See <https://doc.rust-lang.org/cargo/reference/registry-index.html#index-files>.
    let name = package.to_ascii_lowercase();
    let directory = match name.len() {
        1 => "1".to_owned(),
        2 => "2".to_owned(),
        3 => format!("3/{}", &name[..1]),
        _ => format!("{}/{}", &name[..2], &name[2..4]),
    };
    let answer = network.get(HOST, &format!("{directory}/{name}"), &[])?;
    answer.lines().filter(|line| !line.is_empty()).map(|line| read(HOST, line)).collect()
}

fn cargo(package: &str, network: &mut Network) -> Result<Vec<Release>, String> {
    let versions = cargo_index(package, network)?.into_iter().filter(|version| !version.yanked);
    let releases = versions.filter_map(|CargoVersion { vers, pubtime, .. }| {
        Some(Release { number: Number::without_build(&vers)?, published: pubtime.as_deref().and_then(date) })
    });
    Ok(releases.collect())
}

fn pypi(package: &str, network: &mut Network) -> Result<Vec<Release>, String> {
    #[derive(Deserialize)]
    struct File {
        upload_time_iso_8601: String,
        yanked: bool,
    }
    #[derive(Deserialize)]
    struct Document {
        releases: HashMap<String, Vec<File>>,
    }
    const HOST: &str = "pypi.org";
    let document: Document = read(HOST, &network.get(HOST, &format!("pypi/{package}/json"), &[])?)?;
    let releases = document.releases.iter().filter(|(_, files)| !files.iter().any(|file| file.yanked));
    let releases = releases.filter_map(|(version, files)| {
        // A file can be added to a version that is already out.
        let dates: Option<Vec<_>> = files.iter().map(|file| date(&file.upload_time_iso_8601)).collect();
        Some(Release { number: Number::parse(version)?, published: dates?.into_iter().max() })
    });
    Ok(releases.collect())
}

fn github(repository: &str, network: &mut Network) -> Result<Vec<Release>, String> {
    #[derive(Deserialize)]
    struct Published {
        tag_name: String,
        draft: bool,
        prerelease: bool,
        published_at: Option<String>,
    }
    const HOST: &str = "api.github.com";
    let answer = network.get(HOST, &format!("repos/{repository}/releases?per_page=100"), &[])?;
    let published: Vec<Published> = read(HOST, &answer)?;
    let prefix = repository.split('/').next_back().map(|name| format!("{name}-")).unwrap_or_default();
    let releases = published.iter().filter(|release| !release.draft && !release.prerelease).filter_map(|release| {
        let tag = release.tag_name.strip_prefix(&prefix).unwrap_or(&release.tag_name);
        let number = Number::parse(tag.strip_prefix('v').unwrap_or(tag))?;
        Some(Release { number, published: release.published_at.as_deref().and_then(date) })
    });
    Ok(releases.collect())
}

/// Its file for Linux: the three systems get each version at once.
fn flutter(network: &mut Network) -> Result<Vec<Release>, String> {
    #[derive(Deserialize)]
    struct Published {
        channel: String,
        version: String,
        release_date: String,
    }
    #[derive(Deserialize)]
    struct Document {
        releases: Vec<Published>,
    }
    const HOST: &str = "storage.googleapis.com";
    let path = "flutter_infra_release/releases/releases_linux.json";
    let Document { releases } = read(HOST, &network.get(HOST, path, &[])?)?;
    let releases = releases.iter().filter(|release| release.channel == "stable").filter_map(|release| {
        Some(Release { number: Number::parse(&release.version)?, published: date(&release.release_date) })
    });
    Ok(releases.collect())
}

/// Docker Hub names its own images with a `library/` that a Dockerfile leaves out.
fn in_docker_hub(repository: &str) -> String {
    if repository.contains('/') { repository.to_owned() } else { format!("library/{repository}") }
}

/// Every tag of an image, which its registry gives at once and without dates.
fn tags(repository: &str, network: &mut Network) -> Result<HashSet<String>, String> {
    #[derive(Deserialize)]
    struct Access {
        token: String,
    }
    #[derive(Deserialize)]
    struct List {
        tags: Vec<String>,
    }
    const ACCESS: &str = "auth.docker.io";
    const HOST: &str = "registry-1.docker.io";
    let repository = in_docker_hub(repository);
    // Anybody gets it: the registry answers nothing without one.
    let access = format!("token?service=registry.docker.io&scope=repository:{repository}:pull");
    let Access { token } = read(ACCESS, &network.get(ACCESS, &access, &[])?)?;
    if !TOKEN.is_match(&token) {
        return Err(format!("{ACCESS} answered something that sbomer does not understand"));
    }
    let header = format!("Authorization: Bearer {token}");
    let answer = network.ask(HOST, &format!("v2/{repository}/tags/list"), &[&header])?;
    if !answer.is_whole().map_err(|reason| format!("{HOST} {reason}"))? {
        return Err(format!("{HOST} gives a page of {repository}, and not its whole list of tags"));
    }
    let List { tags } = read(HOST, &answer.body)?;
    Ok(tags.into_iter().filter(|tag| TAG.is_match(tag)).collect())
}

/// The number of a tag without its variant, unless it is a pre-release.
fn number_of_tag(tag: &str) -> Option<Number> {
    let Written { number, suffix, .. } = Written::parse(reference::without_variant(tag))?;
    suffix.is_empty().then_some(number)
}

/// What a tag points at now.
struct Pushed {
    digest: String,
    published: Option<OffsetDateTime>,
}

/// `tag` is one that `tags` gave.
fn pushed(repository: &str, tag: &str, network: &mut Network) -> Result<Pushed, String> {
    #[derive(Deserialize)]
    struct Document {
        digest: String,
        tag_last_pushed: Option<String>,
    }
    const HOST: &str = "hub.docker.com";
    let path = format!("v2/repositories/{}/tags/{tag}", in_docker_hub(repository));
    let Document { digest, tag_last_pushed } = read(HOST, &network.get(HOST, &path, &[])?)?;
    if !DIGEST.is_match(&digest) {
        return Err(format!("{HOST} gives no digest for {tag}"));
    }
    Ok(Pushed { digest, published: tag_last_pushed.as_deref().and_then(date) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_tries_to_get_out_of_its_address_is_refused() {
        let all = [Registry::Npm, Registry::Cargo, Registry::PyPi, Registry::GitHub, Registry::DockerHub];
        for registry in all {
            for bad in [
                "",
                "..",
                "../a",
                "a/../b",
                "a/..",
                "-a",
                "-a/b",
                "a/-b",
                "a@b",
                "@b.example/a/c",
                "a?b",
                "a/b?c",
                "a#b",
                "a/b#c",
                "a%2e",
                "a/b%2f",
                "a b",
                "a/b c",
                "a\nb",
                "a/b\n",
                "a\\b",
                "a:b",
                "a/b:c",
                "a/b/c",
                "ñ",
                "a/ñ",
            ] {
                assert!(Source::new(registry, bad).is_err(), "{registry:?} {bad:?}");
            }
        }
        for (kind, name) in [
            ("npm", "@acme/a.b-c_d"),
            ("npm", "JSONStream"),
            ("cargo", "serde_json"),
            ("pypi", "a.b-c"),
            ("github", "acme/a.b"),
            ("docker", "node"),
            ("docker", "denoland/deno"),
        ] {
            assert!(Source::of(kind, name).unwrap().is_ok(), "{kind}/{name}");
        }
        assert!(Source::of("maven", "a/b").is_none());
    }

    #[test]
    fn the_names_it_knows_are_in_order_and_can_be_asked_for() {
        assert!(KNOWN.is_sorted_by_key(|(name, ..)| *name));
        assert!(KNOWN.iter().all(|(_, registry, package)| Source::new(*registry, package).is_ok()));
    }

    #[test]
    fn the_number_of_a_tag_is_without_its_variant() {
        for (tag, number) in [
            ("1.2.3", Some("1.2.3")),
            ("v1.2.3-slim", Some("1.2.3")),
            ("1.2.3-rc.1", None),
            ("1.2.3-beta-slim", None),
            ("latest", None),
            ("alpine-1.2.3", None),
        ] {
            assert_eq!(number_of_tag(tag).as_ref().map(Number::as_str), number, "{tag}");
        }
    }
}
