use crate::config::{Component, Config, FILE, Field, Reference, Target};
use crate::cyclonedx::Product;
use crate::dockerfile::{self, ALPINE_INSTALL, Dockerfile, Image, Install};
use crate::lockfile::{ALPINE_LIST, ANDROID_LIBRARIES, Directory, SWIFT_PACKAGES, VERIFICATION_METADATA};
use crate::package::{self, Hash, Kind, Package, Packages, Relations, Scope};
use crate::problem::Problem;
use crate::reference::{self, Version};
use crate::{Outcome, action, cyclonedx, lockfile, tracked};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

pub fn run(
    root: &Path,
    config: &Config,
    name: &str,
    version: Option<&str>,
    added: &[PathBuf],
) -> Result<Outcome, String> {
    let made = made(std::env::var("SOURCE_DATE_EPOCH").ok().as_deref())?;
    let component = config.components.iter().find(|component| component.name == name).ok_or_else(|| {
        let names: Vec<_> = config.components.iter().map(|component| component.name.as_str()).collect();
        format!("{FILE} has no component `{name}`, only {}", names.join(", "))
    })?;
    let written = packages(root, component, added).and_then(|(packages, warnings)| {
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
fn packages(root: &Path, component: &Component, added: &[PathBuf]) -> Result<(Packages, String), String> {
    let mut packages = Packages::default();
    let mut errors = String::new();
    let mut readings = Vec::new();
    for reference in &component.references {
        match reference::read(root, reference) {
            Ok(versions) => readings.push((reference, versions)),
            Err(reason) => errors += &format!("{}\n", Problem::broken(reference, &reason)),
        }
    }
    let named = named(&readings);
    let mut images: BTreeMap<&str, Dockerfile> = BTreeMap::new();
    let mut with_packages = HashSet::new();
    let mut alpine_lists = 0;
    let mut read_lockfile = |file: &str, text: &str, directory: &Directory, packages: &mut Packages| {
        let mut own = Packages::default();
        lockfile::read(file, text, directory, &named, &mut own)?;
        for warning in &mut own.warnings {
            *warning = format!("sbomer: warning: {file}: {warning}\n");
        }
        if !own.is_empty() {
            with_packages.insert(tracked::name(file).to_owned());
            alpine_lists += usize::from(lockfile::is_alpine_list(file));
        }
        packages.merge(own)
    };
    for (reference, versions) in &readings {
        let file = reference.file.as_str();
        let added = reference::read_file(root, file).and_then(|text| match &reference.target {
            Target::Lockfile => {
                let path = Path::new(file).parent().map(Path::to_owned).unwrap_or_default();
                read_lockfile(file, &text, &Directory { root, path }, &mut packages)
            }
            Target::Version { name, field } => {
                let is_image = dockerfile::is_dockerfile(file) && {
                    let images = &images.entry(file).or_insert_with(|| dockerfile::read(&text)).images;
                    matches!(field, Field::Image(_)) || images.iter().any(|image| reads(versions, image))
                };
                if is_image {
                    return Ok(());
                }
                let uses = if action::is_action(file) { action::uses(&text)? } else { Vec::new() };
                match uses.iter().find(|used| used.is_image && reads(versions, &used.from)) {
                    Some(used) => add_image(&used.from, &mut packages),
                    None => add_named(name, versions, &mut packages),
                }
            }
        });
        if let Err(error) = added {
            errors += &format!("sbomer: {file}: {error}\n");
        }
    }
    let mut warnings = String::new();
    let mut installs = Vec::new();
    let mut alpine_stages = 0;
    for (file, dockerfile) in images {
        installs.extend(dockerfile.installs.into_iter().map(|install| (file, install)));
        alpine_stages += dockerfile.alpine_stages;
        if let Err(error) = dockerfile.images.iter().try_for_each(|image| add_image(image, &mut packages)) {
            errors += &format!("sbomer: {file}: {error}\n");
        }
    }
    for file in added {
        let text = std::fs::read_to_string(file).map_err(|error| error.to_string());
        let read = text.and_then(|text| {
            // `parent` of a file's name alone is empty, and not the current directory.
            let parent = file.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
            read_lockfile(
                &file.to_string_lossy(),
                &text,
                &Directory { root: parent, path: PathBuf::new() },
                &mut packages,
            )
        });
        if let Err(error) = read {
            errors += &format!("sbomer: {}: {error}\n", file.display());
        }
    }
    warnings += &without_installed(&installs, alpine_stages, alpine_lists);
    warnings += &without_native_libraries(component, added, &with_packages);
    packages.direct_is_partial |= !warnings.is_empty();
    warnings.insert_str(0, &packages.warnings.concat());
    if errors.is_empty() { Ok((packages, warnings)) } else { Err(errors) }
}

/// A warning for each place where a Dockerfile installs packages that are not in the SBOM. Alpine's are when there is a
/// list for each stage that installs some.
fn without_installed(installs: &[(&str, Install)], alpine_stages: usize, alpine_lists: usize) -> String {
    let warning = |(file, Install { line, command }): &(&str, Install)| {
        let is_alpine = command == ALPINE_INSTALL;
        let how = match (is_alpine, alpine_stages) {
            (true, _) if alpine_lists >= alpine_stages => return None,
            (true, 1) => format!(": add the {ALPINE_LIST} of its stage with --add"),
            (true, stages) => {
                format!(": add the {ALPINE_LIST} of each of the {stages} stages that install some with --add")
            }
            _ => String::new(),
        };
        Some(format!(
            "sbomer: warning: {file}:{line}: what `{command}` installs is not in the SBOM, which says that it is \
             incomplete{how}\n"
        ))
    };
    installs.iter().filter_map(warning).collect()
}

/// A warning for each platform that the component is built for, as far as it says, and whose native libraries it does not
/// have: no file of a repository lists them until it is built.
fn without_native_libraries(component: &Component, added: &[PathBuf], with_packages: &HashSet<String>) -> String {
    let is_named = |name: &str| {
        let mut references = component.references.iter();
        references.any(|reference| matches!(reference.target, Target::Version { .. }) && reference.name() == name)
    };
    let has_metadata =
        component.references.iter().any(|reference| tracked::name(&reference.file) == VERIFICATION_METADATA)
            || added.iter().any(|file| file.ends_with(VERIFICATION_METADATA));
    // A server can be built with Gradle too.
    let android = if has_metadata { "Android" } else { "Android, if it is an Android app," };
    let platforms =
        [(has_metadata || is_named("gradle"), android, ANDROID_LIBRARIES), (is_named("xcode"), "iOS", SWIFT_PACKAGES)];
    let missing = platforms.into_iter().filter(|(is_built, _, file)| *is_built && !with_packages.contains(*file));
    let warning = |(_, platform, file): (bool, &str, &str)| {
        format!(
            "sbomer: warning: {}: the native libraries of {platform} are not in the SBOM, which says that it is \
             incomplete: add the {file} of its build with --add\n",
            component.name
        )
    };
    missing.map(warning).collect()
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
