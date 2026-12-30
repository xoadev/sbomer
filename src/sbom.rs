use crate::config::{Component, Config, FILE, Field, Reference, Target};
use crate::cyclonedx::Product;
use crate::dockerfile::{self, Dockerfile, Image};
use crate::missing::Missing;
use crate::package::{self, Hash, Kind, Package, Packages, Relations, Scope};
use crate::problem::Problem;
use crate::reference::{self, Version};
use crate::{Outcome, action, built_with, cyclonedx, lockfile, tracked};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

/// Names of what builds or tests a component and does not ship in it. Any other name is taken as shipping.
const TOOLS: [&str; 24] = [
    "agp",
    "android-gradle-plugin",
    "bazel",
    "buf",
    "cargo",
    "chromium",
    "cmake",
    "cocoapods",
    "corepack",
    "cypress",
    "fastlane",
    "gradle",
    "make",
    "maven",
    "npm",
    "opentofu",
    "playwright",
    "pnpm",
    "protoc",
    "rust",
    "terraform",
    "uv",
    "xcode",
    "yarn",
];

/// Those that are given apart from what the component names.
pub struct Files<'path> {
    /// Its other lockfiles.
    pub add: &'path [PathBuf],
    /// The SBOMs of what built it.
    pub built_with: &'path [PathBuf],
}

pub fn run(root: &Path, config: &Config, name: &str, version: Option<&str>, files: &Files) -> Result<Outcome, String> {
    let made = made(std::env::var("SOURCE_DATE_EPOCH").ok().as_deref())?;
    let component = config.components.iter().find(|component| component.name == name).ok_or_else(|| {
        let names: Vec<_> = config.components.iter().map(|component| component.name.as_str()).collect();
        format!("{FILE} has no component `{name}`, only {}", names.join(", "))
    })?;
    let written = packages(root, component, files).and_then(|(packages, warnings)| {
        let document = cyclonedx::write(&Product { name, version, made }, &packages);
        document.map(|document| (document, warnings)).map_err(|error| format!("sbomer: {error}\n"))
    });
    Ok(match written {
        Ok((stdout, stderr)) => Outcome { stdout, stderr, problems: false },
        Err(stderr) => Outcome { stdout: String::new(), stderr, problems: true },
    })
}

/// When the SBOM is made: now, unless `SOURCE_DATE_EPOCH` says it, so that the same files can give the same SBOM.
/// See <https://reproducible-builds.org/specs/source-date-epoch/>.
fn made(source_date_epoch: Option<&str>) -> Result<OffsetDateTime, String> {
    let Some(seconds) = source_date_epoch else { return Ok(OffsetDateTime::now_utc()) };
    let time = seconds.parse().ok().and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok());
    time.ok_or_else(|| format!("SOURCE_DATE_EPOCH is `{seconds}`, and not the seconds since 1970"))
}

/// Everything a component names and is added to it, and the lines that warn of what it does not have. An error is the
/// lines that say all that is wrong.
fn packages(root: &Path, component: &Component, files: &Files) -> Result<(Packages, String), String> {
    let mut gathered = Gathered::default();
    let mut readings = Vec::new();
    for reference in &component.references {
        match reference::read(root, reference) {
            Ok(versions) => readings.push((reference, versions)),
            Err(reason) => gathered.errors += &format!("{}\n", Problem::broken(reference, &reason)),
        }
    }
    gathered.named = named(&readings);
    for (reference, versions) in &readings {
        let read = reference::read_file(root, &reference.file);
        gathered.keep_error(&reference.file, |gathered| gathered.reference(reference, versions, &read?));
    }
    for (file, dockerfile) in std::mem::take(&mut gathered.dockerfiles) {
        gathered.keep_error(&file, |gathered| {
            dockerfile.images.iter().try_for_each(|image| add_image(image, &mut gathered.packages))
        });
        let installs = dockerfile.installs.into_iter().map(|(line, install)| (format!("{file}:{line}"), install));
        gathered.missing.installs.extend(installs);
    }
    for path in files.add {
        gathered.given(path, |gathered, file, text| gathered.lockfile(file, text));
    }
    for path in files.built_with {
        gathered.given(path, |gathered, _, text| built_with::read(text, &mut gathered.packages));
    }
    let missing = gathered.missing.warnings(component, files.add);
    gathered.packages.direct_is_partial |= !missing.is_empty();
    let warnings = gathered.packages.warnings.concat() + &missing;
    if gathered.errors.is_empty() { Ok((gathered.packages, warnings)) } else { Err(gathered.errors) }
}

/// What has been read of a component so far.
#[derive(Default)]
struct Gathered {
    packages: Packages,
    /// One line each.
    errors: String,
    /// The component's named versions.
    named: HashMap<String, String>,
    /// Those that a reference names, which are read once.
    dockerfiles: BTreeMap<String, Dockerfile>,
    missing: Missing,
}

impl Gathered {
    /// Does something with a file, and goes on with the others when it cannot be done.
    fn keep_error(&mut self, file: &str, read: impl FnOnce(&mut Self) -> Result<(), String>) {
        if let Err(error) = read(self) {
            self.errors += &format!("sbomer: {file}: {error}\n");
        }
    }

    /// The same with a file that is not of the repository.
    fn given(&mut self, path: &Path, read: impl FnOnce(&mut Self, &str, &str) -> Result<(), String>) {
        let file = path.to_string_lossy();
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string());
        self.keep_error(&file, |gathered| read(gathered, &file, &text?));
    }

    fn reference(&mut self, reference: &Reference, versions: &[Version], text: &str) -> Result<(), String> {
        let file = reference.file.as_str();
        let Target::Version { name, field } = &reference.target else { return self.lockfile(file, text) };
        if dockerfile::is_dockerfile(file) {
            let dockerfile = self.dockerfiles.entry(file.to_owned()).or_insert_with(|| dockerfile::read(text));
            // All its images are added, whichever ones are named.
            if matches!(field, Field::Image(_)) || dockerfile.images.iter().any(|image| reads(versions, image)) {
                return Ok(());
            }
        }
        let uses = if action::is_action(file) { action::uses(text)? } else { Vec::new() };
        match uses.iter().find(|used| used.is_image && reads(versions, &used.from)) {
            Some(used) => add_image(&used.from, &mut self.packages),
            None => add_named(name, versions, &mut self.packages),
        }
    }

    fn lockfile(&mut self, file: &str, text: &str) -> Result<(), String> {
        let mut own = Packages::default();
        lockfile::read(file, text, &self.named, &mut own)?;
        if !own.is_empty() {
            self.missing.with_packages.insert(tracked::name(file).to_owned());
        }
        if lockfile::is_alpine_list(file) {
            self.missing.alpine_lists.push(lockfile::alpine::names(text)?);
        }
        for warning in &mut own.warnings {
            *warning = format!("sbomer: warning: {file}: {warning}\n");
        }
        self.packages.merge(own)
    }
}

/// The version of each name, without an image's variant. A name with several has none.
fn named(readings: &[(&Reference, Vec<Version>)]) -> HashMap<String, String> {
    let mut found: HashMap<String, BTreeSet<&str>> = HashMap::new();
    for (reference, versions) in readings {
        if let Target::Version { name, field } = &reference.target {
            let is_image = matches!(field, Field::Image(_));
            let versions = versions.iter().map(|version| version.text.as_str());
            let versions = versions.map(|version| if is_image { reference::without_variant(version) } else { version });
            found.entry(name.clone()).or_default().extend(versions);
        }
    }
    found.retain(|_, versions| versions.len() == 1);
    found.into_iter().map(|(name, versions)| (name, versions.into_iter().collect())).collect()
}

/// Whether an expression reads the version of an image, which is then the image's and not another package's.
fn reads(versions: &[Version], image: &Image) -> bool {
    versions.iter().flat_map(|version| &version.positions).any(|position| position.overlaps(&image.bytes))
}

fn add_named(name: &str, versions: &[Version], packages: &mut Packages) -> Result<(), String> {
    let typed = package::typed(name)?;
    let (kind, package) = typed.unwrap_or(("generic", name));
    for version in versions {
        if version.text.contains('$') {
            return Err(format!("`{name}` is `{}`, a variable and not a version", version.text));
        }
        let text = Some(version.text.as_str()).filter(|text| !text.is_empty());
        packages.add(Package {
            purl: package::purl(kind, package, text, &[])?,
            hidden: None,
            kind: if typed.is_some() { Kind::Library } else { Kind::Program },
            name: package.to_owned(),
            version: text.map(str::to_owned),
            hashes: BTreeSet::new(),
            downloads: BTreeMap::new(),
            patches: BTreeSet::new(),
            direct: true,
            scope: if TOOLS.contains(&package) { Scope::Excluded } else { Scope::Required },
            license: None,
            needs: BTreeSet::new(),
            relations: Relations::Unknown,
        })?;
    }
    Ok(())
}

fn add_image(image: &Image, packages: &mut Packages) -> Result<(), String> {
    if let Some(variable) = image.unknown_variable() {
        let reason = if image.takes_variables {
            "has no value in the file"
        } else {
            "is in a `from`, where Docker replaces no variable: name a stage that starts from the image"
        };
        return Err(format!("which image `{}` is cannot be known: `{variable}` {reason}", image.reference()));
    }
    let (tag, digest) = match image.version.split_once('@') {
        Some((tag, digest)) => (Some(tag), Some(digest)),
        None if image.version.starts_with("sha256:") => (None, Some(image.version.as_str())),
        None => (Some(image.version.as_str()).filter(|tag| !tag.is_empty()), None),
    };
    let hash = digest.and_then(|digest| digest.strip_prefix("sha256:"));
    packages.add(Package {
        purl: image_purl(&image.name, tag, digest)?,
        hidden: None,
        kind: Kind::Image,
        name: image.name.clone(),
        version: tag.or(digest).map(str::to_owned),
        hashes: hash.map(|hex| Hash { algorithm: "SHA-256", hex: hex.to_owned() }).into_iter().collect(),
        downloads: BTreeMap::new(),
        patches: BTreeSet::new(),
        direct: true,
        scope: if image.ships { Scope::Required } else { Scope::Excluded },
        license: None,
        needs: BTreeSet::new(),
        relations: Relations::Unknown,
    })
}

/// An `oci` one with the digest, or else a `docker` one with the tag: each type identifies an image by one of them.
fn image_purl(name: &str, tag: Option<&str>, digest: Option<&str>) -> Result<String, String> {
    let host = name.split_once('/').filter(|(host, _)| host.contains(['.', ':']) || *host == "localhost");
    if let Some(digest) = digest {
        let repository = match host {
            Some(_) => name.to_owned(),
            None if name.contains('/') => format!("docker.io/{name}"),
            None => format!("docker.io/library/{name}"),
        };
        let mut qualifiers = vec![("repository_url", repository.as_str())];
        qualifiers.extend(tag.map(|tag| ("tag", tag)));
        return package::purl("oci", name.rsplit('/').next().unwrap_or(name), Some(digest), &qualifiers);
    }
    match host {
        Some((host, path)) => package::purl("docker", path, tag, &[("repository_url", host)]),
        None => package::purl("docker", name, tag, &[]),
    }
}
