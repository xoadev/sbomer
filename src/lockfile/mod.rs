mod alpine;
mod android;
mod cargo;
mod cargo_manifests;
mod deno;
mod pnpm;
mod pub_dart;
mod swift;
mod terraform;
mod uv;

use crate::package::Packages;
use crate::{address, reference, tracked};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where a lockfile is, for what the files beside it say.
pub struct Directory<'root> {
    /// Nothing is read out of it.
    pub root: &'root Path,
    /// From the root.
    pub path: PathBuf,
}

impl Directory<'_> {
    fn read(&self, file: &str) -> Result<String, String> {
        reference::read_file(self.root, &self.path.join(file).to_string_lossy())
    }

    /// The names of the directories in one of its own.
    fn directories(&self, path: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.root.join(&self.path).join(path)).into_iter().flatten().flatten();
        let directories = entries.filter(|entry| entry.path().is_dir());
        directories.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    }

    /// The same for every way of writing a path.
    fn resolved(&self, path: &str) -> PathBuf {
        let path = self.root.join(&self.path).join(path);
        path.canonicalize().unwrap_or(path)
    }
}

/// What Gradle leaves of a build. It lists what the build downloads, tools included, and not what ships.
pub const VERIFICATION_METADATA: &str = "verification-metadata.xml";
pub const ANDROID_LIBRARIES: &str = "sdkDependencies.txt";
pub const SWIFT_PACKAGES: &str = "Package.resolved";

/// The end of its path, in an image or out of it: its name says little.
pub const ALPINE_LIST: &str = "lib/apk/db/installed";

pub fn is_alpine_list(file: &str) -> bool {
    Path::new(file).ends_with(ALPINE_LIST)
}

/// Adds every package of a lockfile. One that sbomer cannot read is an error, never left out, but for Gradle's
/// `VERIFICATION_METADATA`, which gives none. `named` has the component's named versions.
pub fn read(
    file: &str,
    text: &str,
    directory: &Directory,
    named: &HashMap<String, String>,
    packages: &mut Packages,
) -> Result<(), String> {
    let read = match tracked::name(file) {
        "Cargo.lock" => cargo::read(text, directory, packages),
        "deno.lock" => deno::read(text, packages),
        "pnpm-lock.yaml" => pnpm::read(text, packages),
        "pubspec.lock" => pub_dart::read(text, named, packages),
        "uv.lock" => uv::read(text, packages),
        ".terraform.lock.hcl" => terraform::read(text, packages),
        ANDROID_LIBRARIES => android::read(text, packages),
        SWIFT_PACKAGES => swift::read(text, packages),
        VERIFICATION_METADATA => Ok(()),
        _ if is_alpine_list(file) => alpine::read(text, packages),
        _ => Err("sbomer cannot read this lockfile yet, only .terraform.lock.hcl, Cargo.lock, Package.resolved, \
                  deno.lock, pnpm-lock.yaml, pubspec.lock, sdkDependencies.txt, uv.lock and lib/apk/db/installed"
            .to_owned()),
    };
    read.map_err(address::message)
}
