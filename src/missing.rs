//! What a component has that its SBOM cannot say, as far as its files tell, and what to add for it.

use crate::config::{Component, Target};
use crate::lockfile::{ALPINE_LIST, ANDROID_LIBRARIES, SWIFT_PACKAGES, VERIFICATION_METADATA};
use crate::shell::{ALPINE_INSTALL, Install};
use crate::tracked;
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Default)]
pub struct Missing {
    /// The names of the lockfiles that gave some package.
    pub with_packages: HashSet<String>,
    /// What the packages of each of Alpine's lists are called.
    pub alpine_lists: Vec<HashSet<String>>,
    /// What the Dockerfiles install in what they deliver, each with its file and line.
    pub installs: Vec<(String, Install)>,
}

impl Missing {
    pub fn warnings(&self, component: &Component, added: &[PathBuf]) -> String {
        self.without_installed() + &self.without_native_libraries(component, added)
    }

    /// A warning for each place where a Dockerfile installs packages that are not in the SBOM. Alpine's are when one of its
    /// lists has every package that the place names.
    fn without_installed(&self) -> String {
        let warning = |(place, Install { command, names, variables, .. }): &(String, Install)| {
            let has_all = |list: &HashSet<String>| names.iter().all(|name| list.contains(name));
            let how = if command != ALPINE_INSTALL {
                String::new()
            } else if !variables.is_empty() {
                format!(": what {} is cannot be known, and no list takes this warning away", variables.join(" "))
            } else if self.alpine_lists.is_empty() {
                format!(": add the {ALPINE_LIST} of its stage with --add")
            } else if self.alpine_lists.iter().any(has_all) {
                return None;
            } else {
                format!(": add the {ALPINE_LIST} of its stage with --add, since no list has {}", names.join(" "))
            };
            Some(format!(
                "sbomer: warning: {place}: what `{command}` installs is not in the SBOM, which says that it is \
                 incomplete{how}\n"
            ))
        };
        self.installs.iter().filter_map(warning).collect()
    }

    /// A warning for each platform that the component is built for, as far as it says, and whose native libraries it does not
    /// have: no file of a repository lists them until it is built.
    fn without_native_libraries(&self, component: &Component, added: &[PathBuf]) -> String {
        let is_named = |name: &str| {
            let mut references = component.references.iter();
            references.any(|reference| matches!(reference.target, Target::Version { .. }) && reference.name() == name)
        };
        let has_metadata =
            component.references.iter().any(|reference| tracked::name(&reference.file) == VERIFICATION_METADATA)
                || added.iter().any(|file| file.ends_with(VERIFICATION_METADATA));
        // A server can be built with Gradle too.
        let android = if has_metadata { "Android" } else { "Android, if it is an Android app," };
        let platforms = [
            (has_metadata || is_named("gradle"), android, ANDROID_LIBRARIES),
            (is_named("xcode"), "iOS", SWIFT_PACKAGES),
        ];
        let missing =
            platforms.into_iter().filter(|(is_built, _, file)| *is_built && !self.with_packages.contains(*file));
        let warning = |(_, platform, file): (bool, &str, &str)| {
            format!(
                "sbomer: warning: {}: the native libraries of {platform} are not in the SBOM, which says that it is \
                 incomplete: add the {file} of its build with --add\n",
                component.name
            )
        };
        missing.map(warning).collect()
    }
}
