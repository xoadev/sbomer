pub mod alpine;
mod android;
mod cargo;
mod deno;
mod pnpm;
mod pub_dart;
mod runners;
mod swift;
mod terraform;
mod uv;

use crate::package::Packages;
use crate::{address, tracked};
use std::collections::HashMap;
use std::path::Path;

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
pub fn read(file: &str, text: &str, named: &HashMap<String, String>, packages: &mut Packages) -> Result<(), String> {
    let read = match tracked::name(file) {
        "Cargo.lock" => cargo::read(text, packages),
        "deno.lock" => deno::read(text, packages),
        "pnpm-lock.yaml" => pnpm::read(text, packages),
        "runners.lock" => runners::read(text, packages),
        "pubspec.lock" => pub_dart::read(text, named, packages),
        "uv.lock" => uv::read(text, packages),
        ".terraform.lock.hcl" => terraform::read(text, packages),
        ANDROID_LIBRARIES => android::read(text, packages),
        SWIFT_PACKAGES => swift::read(text, packages),
        VERIFICATION_METADATA => Ok(()),
        _ if is_alpine_list(file) => alpine::read(text, packages),
        _ => Err("sbomer cannot read this lockfile yet, only .terraform.lock.hcl, Cargo.lock, Package.resolved, \
                  deno.lock, pnpm-lock.yaml, pubspec.lock, runners.lock, sdkDependencies.txt, uv.lock and lib/apk/db/installed"
            .to_owned()),
    };
    read.map_err(address::message)
}
