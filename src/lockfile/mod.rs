mod cargo;
mod deno;
mod pnpm;
mod pub_dart;
mod terraform;

use crate::address;
use crate::package::Packages;
use std::collections::HashMap;
use std::path::Path;

/// Adds every package of a lockfile. One that sbomer cannot read is an error, never left out, but for Gradle's, which
/// is a warning. `named` has the component's named versions.
pub fn read(
    file: &str,
    text: &str,
    named: &HashMap<String, String>,
    packages: &mut Packages,
) -> Result<Option<&'static str>, String> {
    read_as_written(file, text, named, packages).map_err(|error| address::redacted(&error))
}

fn read_as_written(
    file: &str,
    text: &str,
    named: &HashMap<String, String>,
    packages: &mut Packages,
) -> Result<Option<&'static str>, String> {
    match Path::new(file).file_name().and_then(|name| name.to_str()) {
        Some("Cargo.lock") => cargo::read(text, packages)?,
        Some("deno.lock") => deno::read(text, packages)?,
        Some("pnpm-lock.yaml") => pnpm::read(text, packages)?,
        Some("pubspec.lock") => pub_dart::read(text, named, packages)?,
        Some(".terraform.lock.hcl") => terraform::read(text, packages)?,
        Some("verification-metadata.xml") => {
            packages.direct_is_partial = true;
            return Ok(Some(
                "it lists what the build downloads and not what ships, so the SBOM has none of its packages and says \
                 that it is incomplete",
            ));
        }
        _ => {
            return Err("sbomer cannot read this lockfile yet, only .terraform.lock.hcl, Cargo.lock, deno.lock, \
                        pnpm-lock.yaml and pubspec.lock"
                .to_owned());
        }
    }
    Ok(None)
}
