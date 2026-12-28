mod cargo;
mod pnpm;

use crate::package::Packages;
use std::path::Path;

/// Adds every package of a lockfile. One that sbomer cannot read is an error, never left out.
pub fn read(file: &str, text: &str, packages: &mut Packages) -> Result<(), String> {
    match Path::new(file).file_name().and_then(|name| name.to_str()) {
        Some("Cargo.lock") => cargo::read(text, packages),
        Some("pnpm-lock.yaml") => pnpm::read(text, packages),
        _ => Err("sbomer cannot read this lockfile yet, only Cargo.lock and pnpm-lock.yaml".to_owned()),
    }
}
