//! The images a Dockerfile takes from outside, and where it writes the version of each.

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

static ARG: LazyLock<Regex> = LazyLock::new(|| pattern(r#"(?i)^ARG\s+(\w+)=(?:"([^"]*)"|'([^']*)'|(\S*))"#));
static FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^FROM\s+(?:--\S+\s+)*(\S+)(?:\s+AS\s+(\S+))?"));
static COPY_FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^(?:COPY|ADD)\s+(?:--\S+\s+)*?--from=(\S+)"));
static MOUNT_FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"--mount=(?:\S*,)?from=([^\s,]+)"));
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| pattern(r#"<<-?["']?(\w+)["']?"#));
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\$(?:(\w+)|\{(\w+)(?::?-([^}]*))?\})"));

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("a fixed expression")
}

pub fn is_dockerfile(file: &str) -> bool {
    let name = Path::new(file).file_name().and_then(|name| name.to_str()).unwrap_or_default().to_ascii_lowercase();
    ["dockerfile", "containerfile"]
        .iter()
        .any(|kind| name == *kind || name.starts_with(&format!("{kind}.")) || name.ends_with(&format!(".{kind}")))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Image {
    /// In full, but for Docker Hub's own prefixes: `node`, `denoland/deno`, `gcr.io/distroless/static`.
    pub name: String,
    /// What follows the name: `1.2.3-slim`, `1.2.3@sha256:…`, `sha256:…`, or nothing.
    pub version: String,
    /// Where the version is written: an ARG's default, when the image takes it from one.
    pub bytes: Range<usize>,
}

/// Every image from outside, in order: the bases of the stages, and what is copied or mounted from an image. A variable
/// with no default before the first FROM stays as it is written.
pub fn images(text: &str) -> Vec<Image> {
    let mut images = Vec::new();
    let mut arguments: HashMap<&str, Range<usize>> = HashMap::new();
    let mut stages: HashSet<String> = HashSet::new();
    let mut in_a_stage = false;
    for bytes in instructions(text) {
        let instruction = &text[bytes.clone()];
        let in_text = |found: regex::Match<'_>| bytes.start + found.start()..bytes.start + found.end();
        if let Some(from) = FROM.captures(instruction) {
            in_a_stage = true;
            let reference =
                Expanded::new(text, in_text(from.get(1).expect("FROM's group 1 always matches")), &arguments);
            if reference.text != "scratch" && !stages.contains(&reference.text.to_lowercase()) {
                images.push(reference.image());
            }
            if let Some(stage) = from.get(2) {
                stages.insert(stage.as_str().to_lowercase());
            }
        } else if let Some(argument) = ARG.captures(instruction).filter(|_| !in_a_stage) {
            let name = argument.get(1).expect("ARG's group 1 always matches").as_str();
            let default = argument.iter().skip(2).flatten().next().expect("one of ARG's values always matches");
            arguments.insert(name, in_text(default));
        } else {
            for copied in COPY_FROM.captures_iter(instruction).chain(MOUNT_FROM.captures_iter(instruction)) {
                let source = copied.get(1).expect("the group always matches");
                let is_stage = stages.contains(&source.as_str().to_lowercase())
                    || source.as_str().bytes().all(|byte| byte.is_ascii_digit());
                if !is_stage {
                    images.push(Expanded::new(text, in_text(source), &HashMap::new()).image());
                }
            }
        }
    }
    images
}

/// The bytes of each instruction, with the lines it continues on: a `FROM` inside a RUN or a heredoc is not one.
fn instructions(text: &str) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = Vec::new();
    let mut continues = false;
    let mut heredoc: Option<&str> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let trimmed = line.trim();
        if let Some(word) = heredoc {
            if trimmed == word {
                heredoc = None;
            }
        } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
            match found.last_mut().filter(|_| continues) {
                Some(instruction) => instruction.end = end,
                None => found.push(start + (line.len() - line.trim_start().len())..end),
            }
            continues = trimmed.ends_with('\\');
            heredoc = HEREDOC.captures(line).and_then(|word| word.get(1)).map(|word| word.as_str());
        }
        start = end;
    }
    found
}

/// An image's reference with its variables replaced, which remembers where each piece of it is written.
struct Expanded {
    text: String,
    pieces: Vec<(Range<usize>, Range<usize>)>,
}

impl Expanded {
    fn new(text: &str, reference: Range<usize>, arguments: &HashMap<&str, Range<usize>>) -> Self {
        let mut expanded = Expanded { text: String::new(), pieces: Vec::new() };
        let written = &text[reference.clone()];
        let mut end = 0;
        for variable in VARIABLE.captures_iter(written) {
            let whole = variable.get(0).expect("group 0 always matches");
            let name = variable.get(1).or(variable.get(2)).expect("a variable has a name").as_str();
            let fallback =
                || variable.get(3).map(|value| reference.start + value.start()..reference.start + value.end());
            let value = arguments.get(name).filter(|value| !value.is_empty()).cloned().or_else(fallback);
            let Some(value) = value else { continue };
            expanded.push(text, reference.start + end..reference.start + whole.start());
            expanded.push(text, value);
            end = whole.end();
        }
        expanded.push(text, reference.start + end..reference.end);
        expanded
    }

    fn push(&mut self, text: &str, source: Range<usize>) {
        let start = self.text.len();
        self.text.push_str(&text[source.clone()]);
        self.pieces.push((start..self.text.len(), source));
    }

    fn image(self) -> Image {
        let (tagged, digest) =
            self.text.split_once('@').map_or((self.text.as_str(), None), |(name, digest)| (name, Some(digest)));
        let last_part = tagged.rfind('/').map_or(0, |slash| slash + 1);
        let (name, start) = match (tagged[last_part..].find(':'), digest) {
            (Some(colon), _) => (&tagged[..last_part + colon], last_part + colon + 1),
            (None, Some(_)) => (tagged, tagged.len() + 1),
            (None, None) => (tagged, tagged.len()),
        };
        let name = name.trim_start_matches("docker.io/").trim_start_matches("library/").to_owned();
        let version = self.text[start..].to_owned();
        let bytes = self.source(start..self.text.len());
        Image { name, version, bytes }
    }

    /// Where a range of the expanded text is written: in the variable it takes something from, if there is one.
    fn source(&self, wanted: Range<usize>) -> Range<usize> {
        let overlaps = |expanded: &Range<usize>| expanded.start < wanted.end && wanted.start < expanded.end;
        let from_variable = self.pieces.iter().skip(1).step_by(2).find(|(expanded, _)| overlaps(expanded));
        let literal = || self.pieces.iter().find(|(expanded, _)| overlaps(expanded));
        let last = self.pieces.last().expect("a reference has at least one piece");
        let (expanded, source) = from_variable.or_else(literal).unwrap_or(last);
        let start = wanted.start.clamp(expanded.start, expanded.end) - expanded.start;
        let end = wanted.end.clamp(expanded.start, expanded.end) - expanded.start;
        source.start + start..source.start + end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, String, &str)> {
        images(text).into_iter().map(|image| (image.name, image.version, &text[image.bytes])).collect()
    }

    fn image<'text>(name: &str, version: &str, written: &'text str) -> (String, String, &'text str) {
        (name.to_owned(), version.to_owned(), written)
    }

    #[test]
    fn a_reference_is_split_into_its_name_and_version() {
        let text = "FROM node:1.2.3-slim\nFROM docker.io/library/node:1.2.3\nFROM localhost:5000/tool@sha256:abc\n\
                    from --platform=$BUILDPLATFORM docker.io/denoland/deno:2.0.1@sha256:def as build\nFROM alpine\n";
        assert_eq!(
            found(text),
            [
                image("node", "1.2.3-slim", "1.2.3-slim"),
                image("node", "1.2.3", "1.2.3"),
                image("localhost:5000/tool", "sha256:abc", "sha256:abc"),
                image("denoland/deno", "2.0.1@sha256:def", "2.0.1@sha256:def"),
                image("alpine", "", ""),
            ]
        );
    }

    #[test]
    fn stages_and_scratch_are_not_from_outside_but_copies_and_mounts_are() {
        let text = "FROM node:1.2.3 AS Build\nRUN --mount=type=bind,from=tools:4.5.6,target=/t true\nFROM build\n\
                    COPY --from=build /a /a\nCOPY --chown=1 --from=ghcr.io/a/b:7.8.9 /b /b\nCOPY --from=0 /c /c\nFROM scratch\n";
        assert_eq!(
            found(text),
            [image("node", "1.2.3", "1.2.3"), image("tools", "4.5.6", "4.5.6"), image("ghcr.io/a/b", "7.8.9", "7.8.9")]
        );
    }

    #[test]
    fn a_version_in_an_argument_is_where_its_default_is_written() {
        let text = "ARG NODE=1.2.3\nARG BASE=\"deno:4.5.6\"\nARG UNSET\nFROM node:${NODE}-slim\nFROM $BASE\n\
                    FROM a:${OTHER:-7.8.9}\nFROM b:$UNSET\n";
        assert_eq!(
            found(text),
            [
                image("node", "1.2.3-slim", "1.2.3"),
                image("deno", "4.5.6", "4.5.6"),
                image("a", "7.8.9", "7.8.9"),
                image("b", "$UNSET", "$UNSET"),
            ]
        );
    }

    #[test]
    fn a_from_inside_another_instruction_is_not_a_stage() {
        let text =
            "FROM node:1.2.3\nRUN query \\\n  # why\n  FROM users\nRUN <<EOF\nFROM people\nEOF\nFROM deno:4.5.6\n";
        assert_eq!(found(text), [image("node", "1.2.3", "1.2.3"), image("deno", "4.5.6", "4.5.6")]);
    }

    #[test]
    fn a_dockerfile_is_known_by_its_name() {
        for name in ["Dockerfile", "a/Dockerfile", "Dockerfile.dev", "etc/web.Dockerfile", "Containerfile"] {
            assert!(is_dockerfile(name), "{name}");
        }
        for name in ["Dockerfile/a.sh", "dockerfiles.md", ".dockerignore"] {
            assert!(!is_dockerfile(name), "{name}");
        }
    }
}
