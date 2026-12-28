//! What a published GitHub Action uses from outside. An `action.yml` inside `.github/` is the repository's own, as its
//! workflows are.

use crate::dockerfile::{self, Image};
use crate::document::{self, Format};
use crate::{reference, tracked};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub fn is_action(file: &str) -> bool {
    ["action.yml", "action.yaml"].contains(&tracked::name(file)) && !file.split('/').any(|part| part == ".github")
}

/// Another action or an image, which GitHub runs alike.
pub struct Use {
    /// An action is named by its repository, `github/owner/name`, whatever directory of it is used.
    pub from: Image,
    pub is_image: bool,
}

/// Whether the version of an action always means the same: a whole commit, or a number with two parts at least, which
/// its author does not move. A branch and a short commit can have a number too.
pub fn is_pinned(version: &str) -> bool {
    static PINNED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[0-9a-f]{40}|[0-9a-f]{64}|v?\d+(?:\.\d+)+(?:[-+][\w.+-]+)?)$").expect("a fixed expression")
    });
    PINNED.is_match(version)
}

pub fn uses(text: &str) -> Result<Vec<Use>, String> {
    let document: Value = serde_saphyr::from_str(text)
        .map_err(|error: serde_saphyr::Error| format!("it cannot be read: {}", error.without_snippet()))?;
    let steps = document["runs"]["steps"].as_array().map_or(0, Vec::len);
    let steps = (0..steps).map(|step| ["runs", "steps", &step.to_string(), "uses"].map(str::to_owned).to_vec());
    let image = ["runs", "image"].map(str::to_owned).to_vec();
    let read = |path: Vec<String>| {
        let written = document::locate(Format::Yaml, text, &path).ok()?;
        let bytes = reference::unquoted(text, written);
        let used = &text[bytes.clone()];
        if let Some(image) = used.strip_prefix("docker://") {
            let start = bytes.end - image.len();
            let image = dockerfile::image(image);
            let bytes = start + image.bytes.start..start + image.bytes.end;
            return Some(Use { from: Image { bytes, ships: true, ..image }, is_image: true });
        }
        // `runs.image` is a file of the repository when it is not an image.
        if used.starts_with("./") || path.len() == 2 {
            return None;
        }
        let (place, version) = used.split_once('@').unwrap_or((used, ""));
        let repository: Vec<_> = place.split('/').take(2).collect();
        let from = Image {
            // GitHub does not tell capitals apart.
            name: format!("github/{}", repository.join("/").to_lowercase()),
            version: version.to_owned(),
            bytes: bytes.end - version.len()..bytes.end,
            ships: true,
            takes_variables: false,
        };
        Some(Use { from, is_image: false })
    };
    Ok(steps.chain([image]).filter_map(read).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_from_outside_is_found_where_it_is_written() {
        let text = "runs:\n  using: composite\n  steps:\n    - uses: Actions/Cache@0123abc # v1.2.3\n    - run: a\n    \
                    - uses: \"acme/tools/lint/fix@v4\"\n    - uses: ./own\n    - {uses: 'docker://a.example/b:4.5.6'}\n    \
                    - uses: acme/none\n";
        let found = uses(text).unwrap();
        let found: Vec<_> = found
            .iter()
            .map(|used| {
                (used.from.name.as_str(), used.from.version.as_str(), &text[used.from.bytes.clone()], used.is_image)
            })
            .collect();
        assert_eq!(
            found,
            [
                ("github/actions/cache", "0123abc", "0123abc", false),
                ("github/acme/tools", "v4", "v4", false),
                ("a.example/b", "4.5.6", "4.5.6", true),
                ("github/acme/none", "", "", false),
            ]
        );
        let docker = |image: &str| uses(&format!("runs: {{using: docker, image: '{image}'}}\n")).unwrap();
        assert_eq!(docker("docker://a:1.2.3")[0].from.version, "1.2.3");
        assert!(docker("Dockerfile").is_empty());
        assert!(uses("name: a\n").unwrap().is_empty());
        assert!(uses("a: [").is_err());
    }

    #[test]
    fn only_a_whole_commit_or_number_is_pinned() {
        for version in ["0123456789abcdef0123456789abcdef01234567", "v1.2", "1.2.3", "v1.2.3-beta.1"] {
            assert!(is_pinned(version), "{version}");
        }
        for version in ["", "v4", "main", "release-2", "releases/v1.2", "0123abc", "1.x"] {
            assert!(!is_pinned(version), "{version}");
        }
    }

    #[test]
    fn only_an_action_outside_the_repository_s_own_is_one() {
        for file in ["action.yml", "a/b/action.yaml", "a.github/action.yml"] {
            assert!(is_action(file), "{file}");
        }
        for file in [".github/action.yml", ".github/actions/a/action.yml", "a/.github/b/action.yml", "my-action.yml"] {
            assert!(!is_action(file), "{file}");
        }
    }
}
