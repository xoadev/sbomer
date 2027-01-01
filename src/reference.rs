//! Reads the version a reference points at.

use crate::config::{Field, Reference, Target};
use crate::pattern::pattern;
use crate::{address, dockerfile, document, tracked};
use regex::Regex;
use serde::Serialize;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const BYTE_ORDER_MARK: char = '\u{feff}';

/// A version as a file writes it, and each place where it does.
#[derive(Debug, PartialEq, Eq)]
pub struct Version {
    pub text: String,
    pub positions: Vec<Position>,
}

/// Where a version is written: enough to change it and leave the rest of the file as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Position {
    /// From 1, as `column`, which counts characters.
    pub line: usize,
    pub column: usize,
    /// In bytes from the start of the file, as `end`.
    pub start: usize,
    pub end: usize,
    /// What is written there, but for the secrets of an address: only a part of the version when an image takes that part from an `ARG`.
    pub text: String,
}

/// The line of a byte of a text, from 1.
pub fn line_at(text: &str, offset: usize) -> usize {
    text.as_bytes()[..offset].iter().filter(|byte| **byte == b'\n').count() + 1
}

impl Position {
    fn new(text: &str, bytes: &Range<usize>) -> Self {
        let before = &text[..bytes.start];
        let before = before.strip_prefix(BYTE_ORDER_MARK).unwrap_or(before);
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        Position {
            line: line_at(text, bytes.start),
            column: before[line_start..].chars().count() + 1,
            start: bytes.start,
            end: bytes.end,
            text: text[bytes.clone()].to_owned(),
        }
    }

    pub fn overlaps(&self, bytes: &Range<usize>) -> bool {
        self.start < bytes.end && bytes.start < self.end
    }
}

/// A version, and the bytes where it is.
type Found = (String, Range<usize>);

/// The versions a reference reads, none for a lockfile. More than one only for an image's variants (`1.2.3` and
/// `1.2.3-slim`). An error says why the reference is broken.
pub fn read(root: &Path, reference: &Reference) -> Result<Vec<Version>, String> {
    if let Target::Lockfile = reference.target {
        let path = inside(root, &reference.file)?;
        return if path.is_file() { Ok(Vec::new()) } else { Err("it is not a file".to_owned()) };
    }
    read_in(&read_file(root, &reference.file)?, reference)
}

/// The same, in the text of its file.
pub fn read_in(text: &str, reference: &Reference) -> Result<Vec<Version>, String> {
    let Target::Version { field, .. } = &reference.target else { return Ok(Vec::new()) };
    let found = match field {
        Field::Path(format, keys) => {
            let bytes = document::locate(*format, text, keys)?;
            vec![plain(text, bytes)?]
        }
        Field::Image(name) => image(text, name)?,
        Field::Variable(name) => variable(&reference.file, text, name)?,
        Field::Expression(expression) => matches(text, expression),
    };
    let versions = grouped(text, found)?;
    let is_image = matches!(field, Field::Image(_));
    let all_same = versions.iter().enumerate().all(|(index, version)| {
        // `grouped` leaves no two with the same text.
        versions[..index].iter().all(|before| is_image && same_image_version(&before.text, &version.text))
    });
    if versions.is_empty() {
        Err("nothing matches in the file".to_owned())
    } else if !all_same {
        let texts: Vec<_> = versions.iter().map(|version| version.text.as_str()).collect();
        Err(format!("it matches several versions: {}", texts.join(", ")))
    } else {
        Ok(versions)
    }
}

/// The path of a file, with its links followed, which must not lead out of the repository.
pub fn inside(root: &Path, file: &str) -> Result<PathBuf, String> {
    let resolve = |path: &Path| {
        path.canonicalize().map_err(|error| match error.kind() {
            ErrorKind::NotFound => "the file does not exist".to_owned(),
            _ => format!("cannot read the file: {error}"),
        })
    };
    let path = resolve(&root.join(file))?;
    if path.starts_with(resolve(root)?) { Ok(path) } else { Err("it is a link out of the repository".to_owned()) }
}

/// The text of a file of the repository.
pub fn read_file(root: &Path, file: &str) -> Result<String, String> {
    std::fs::read_to_string(inside(root, file)?).map_err(|error| format!("cannot read the file: {error}"))
}

fn grouped(text: &str, found: Vec<Found>) -> Result<Vec<Version>, String> {
    let mut versions: Vec<Version> = Vec::new();
    for (version, bytes) in found {
        let version = address::version(&version)?;
        let mut position = Position::new(text, &bytes);
        position.text = address::version(&position.text)?;
        match versions.iter_mut().find(|known| known.text == version) {
            Some(known) if known.positions.contains(&position) => {}
            Some(known) => known.positions.push(position),
            None => versions.push(Version { text: version, positions: vec![position] }),
        }
    }
    Ok(versions)
}

/// The bytes of a value without its quotes, if it has them.
pub fn unquoted(text: &str, bytes: Range<usize>) -> Range<usize> {
    let written = &text[bytes.clone()];
    let is_in = |quote: char| written.len() > 1 && written.starts_with(quote) && written.ends_with(quote);
    if is_in('"') || is_in('\'') { bytes.start + 1..bytes.end - 1 } else { bytes }
}

/// A value as it is written, without its quotes. What is not a plain word (a list, an escape, a variable) is an error.
fn plain(text: &str, bytes: Range<usize>) -> Result<Found, String> {
    let bytes = unquoted(text, bytes);
    let value = &text[bytes.clone()];
    if value.contains(['\\', '\n', '{', '[', '$', '"', '\'']) {
        return Err("what is there is not a version: use an expression between slashes".to_owned());
    }
    Ok((value.to_owned(), bytes))
}

/// The image `name` stands for, which can only be one, as many times as the file takes it.
fn image(text: &str, name: &str) -> Result<Vec<Found>, String> {
    let images = dockerfile::images(text);
    let matching = dockerfile::named(&images, name);
    if let Some(other) = matching.iter().find(|image| image.name != matching[0].name) {
        return Err(format!("it is short for `{}` and `{}`: write the one it is", matching[0].name, other.name));
    }
    if matching.is_empty() {
        return Err(format!("the file has no image `{name}`"));
    }
    Ok(matching.into_iter().map(|image| (image.version.clone(), image.bytes.clone())).collect())
}

fn is_makefile(file: &str) -> bool {
    let name = tracked::name(file).to_ascii_lowercase();
    ["makefile", "gnumakefile"].contains(&name.as_str()) || name.ends_with(".mk")
}

/// In a script the value is a word, that a `;` ends. In a Makefile it is the rest of the line, but for a recipe's, which
/// starts with a tab and is a script.
fn variable(file: &str, text: &str, name: &str) -> Result<Vec<Found>, String> {
    let script = r"[^\s#;]*";
    let forms = if is_makefile(file) {
        vec![(" *", r"[^\s#](?:[^\n#]*[^\s#])?|"), (r"\t[ \t@+-]*", script)]
    } else {
        vec![(r"[ \t]*", script)]
    };
    let mut found = Vec::new();
    for (start, value) in forms {
        let assignment = format!(
            r#"(?m)^{start}(?:(?:export|readonly|local|declare|override)[ \t]+(?:-\w+[ \t]+)*)*{}[ \t]*(?:\?|:{{1,3}})?=[ \t]*("[^"\n]*"|'[^'\n]*'|{value})"#,
            regex::escape(name)
        );
        let assignment = Regex::new(&assignment).map_err(|error| error.to_string())?;
        let values = assignment.captures_iter(text).filter_map(|assigned| assigned.get(1));
        found.extend(values.map(|value| plain(text, value.range())).collect::<Result<Vec<_>, _>>()?);
    }
    found.sort_by_key(|(_, bytes)| bytes.start);
    if found.is_empty() { Err(format!("the file does not set `{name}`")) } else { Ok(found) }
}

fn matches(text: &str, expression: &Regex) -> Vec<Found> {
    let groups = expression.captures_iter(text).filter_map(|matched| matched.get(1));
    groups.map(|version| (version.as_str().to_owned(), version.range())).collect()
}

static NUMBERED_TAG: LazyLock<Regex> = LazyLock::new(|| {
    let pre_release = "alpha|beta|canary|ea|next|nightly|pre|preview|rc|snapshot";
    let tag = format!(r"(?i)^(v?\d[^-@]*(?:-(?:{pre_release})[.\d]*)?)(?:[-@]|$)");
    pattern(&tag)
});

/// `1.2.3` for `1.2.3-slim@sha256:…`, but `1.2.3-rc.1` is a version of its own. A tag that is no number (`nonroot`) has
/// no version but itself, nor does a digest alone.
pub fn without_variant(image_version: &str) -> &str {
    let tag = NUMBERED_TAG.captures(image_version).and_then(|tag| tag.get(1));
    tag.map_or_else(|| image_version.split('@').next().unwrap_or_default(), |tag| tag.as_str())
}

/// Whether two images have the same version. The digests decide when they are of the same tag, which has then moved.
pub fn same_image_version(one: &str, other: &str) -> bool {
    let split = |version: &str| match version.split_once('@') {
        Some((tag, digest)) => (Some(tag.to_owned()), Some(digest.to_owned())),
        None if version.starts_with("sha256:") => (None, Some(version.to_owned())),
        None => (Some(version.to_owned()), None),
    };
    let ((tag, digest), (other_tag, other_digest)) = (split(one), split(other));
    match (digest, other_digest) {
        (Some(digest), Some(other_digest)) if digest == other_digest => true,
        (Some(_), Some(_)) if tag == other_tag => false,
        _ => without_variant(one) == without_variant(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    fn read_text(file: &str, field: &str, text: &str) -> Result<Vec<Version>, String> {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(file), text).unwrap();
        let config = config::parse(&format!("components:\n  one:\n    - tool: '{file}#{field}'\n")).unwrap();
        read(root.path(), &config.components[0].references[0])
    }

    /// Reads one version and checks that its position is exactly where the file writes it.
    #[track_caller]
    fn assert_reads(file: &str, field: &str, text: &str, version: &str, line: usize, column: usize) {
        let versions = read_text(file, field, text).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].text, version);
        let position = &versions[0].positions[0];
        assert_eq!((position.line, position.column), (line, column));
        assert_eq!((&text[position.start..position.end], position.text.as_str()), (version, version));
    }

    #[test]
    fn a_path_in_yaml() {
        assert_reads("a.yaml", "environment.flutter", "# ñ\nenvironment:\n  flutter: 1.10 # why\n", "1.10", 3, 12);
        assert_reads("a.yml", "jobs.1.xcode", "jobs:\n  - xcode: 1\n  - xcode: \"26.1\"\n", "26.1", 3, 13);
        assert_reads("a.yaml", "ñ", "ñ: 'é'\n", "é", 1, 5);
    }

    #[test]
    fn a_yaml_value_with_an_anchor_an_alias_or_a_merge() {
        let text =
            "base: &base\n  flutter: &version 1.2.3\n  dart: 4.5.6\napp:\n  <<: *base\n  dart: 7.8.9\nweb: *version\n";
        assert_reads("a.yaml", "base.flutter", text, "1.2.3", 2, 21);
        assert_reads("a.yaml", "web", text, "1.2.3", 2, 21);
        assert_reads("a.yaml", "app.flutter", text, "1.2.3", 2, 21);
        assert_reads("a.yaml", "app.dart", text, "7.8.9", 6, 9);
        assert_reads("a.yaml", "a", "a: &quoted '1.2.3'\n", "1.2.3", 1, 13);
    }

    #[test]
    fn a_path_in_json() {
        assert_reads("a.JSON", "node", "{\"node\": \"1.2.3\"}", "1.2.3", 1, 11);
        assert_reads(
            "a.json",
            "engines.node",
            "{\n\t\"engines\": {\"node\": \"1.2.3\"},\n\t\"b\": [1]\n}\n",
            "1.2.3",
            2,
            23,
        );
        assert_reads("a.json", "tools.1", "{\"tools\": [1, 1.10, {}]}", "1.10", 1, 15);
    }

    #[test]
    fn a_path_in_toml() {
        assert_reads("a.toml", "toolchain.channel", "[toolchain]\nchannel = \"1.2.3\"\n", "1.2.3", 2, 12);
        assert_reads("a.toml", "tools.node", "tools = { node = '4.5.6' }\n", "4.5.6", 1, 19);
    }

    #[test]
    fn an_image_in_a_dockerfile() {
        assert_reads("Dockerfile", "node", "# a\nFROM node:1.2.3-slim AS b\n", "1.2.3-slim", 2, 11);
        assert_reads("Dockerfile", "denoland/deno", "FROM denoland/deno:1.2.3\n", "1.2.3", 1, 20);
        assert_reads("a.Dockerfile", "deno", "FROM denoland/deno:1.2.3\n", "1.2.3", 1, 20);
    }

    #[test]
    fn a_variable_in_a_script_or_a_makefile() {
        assert_reads("a.sh", "TOOL", "#!/bin/sh\nMY_TOOL=9\nexport TOOL=\"1.2.3\" # why\n", "1.2.3", 3, 14);
        assert_reads("a.sh", "TOOL", "TOOL=1.2.3; echo\n", "1.2.3", 1, 6);
        assert_reads("Makefile", "TOOL", "TOOL ?= 1.2.3\nTOOL_B := 2\n", "1.2.3", 1, 9);
        let image = "images;android-36;apis";
        for file in ["Makefile", "GNUmakefile", "a.mk"] {
            assert_reads(file, "TOOL", &format!("export TOOL ?= {image} \t# why\n"), image, 1, 16);
        }
        assert_reads("a.sh", "TOOL", &format!("TOOL={image}\n"), "images", 1, 6);
        assert_reads("Makefile", "TOOL", "TOOL =\nOTHER = 1\n", "", 1, 7);
        assert_reads("Makefile", "TOOL", "a:\n\tTOOL=1.2.3; echo ok\n", "1.2.3", 2, 7);
        assert_reads("Makefile", "TOOL", "a:\n\t@export TOOL=1.2.3 && echo ok\n", "1.2.3", 2, 15);
    }

    #[test]
    fn an_expression_in_any_file() {
        assert_reads("a.sh", r"/tool@(\S+)/", "npm i tool@1.2.3 other\n", "1.2.3", 1, 12);
        assert_reads("Dockerfile", r"/tool@(\S+)/", "RUN npm i tool@1.2.3\n", "1.2.3", 1, 16);
    }

    #[test]
    fn the_same_version_twice_is_one_with_two_positions() {
        let versions = read_text("a.txt", r"/tool@(\S+)/", "tool@1.2.3\ntool@1.2.3\n").unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].positions.iter().map(|position| position.line).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_version_from_an_argument_says_what_is_written_there() {
        let text = "ARG NODE=1.2.3\nFROM node:${NODE}-slim AS a\nFROM node:${NODE}-slim\n";
        let versions = read_text("Dockerfile", "node", text).unwrap();
        assert_eq!((versions.len(), versions[0].text.as_str()), (1, "1.2.3-slim"));
        let written: Vec<_> = versions[0].positions.iter().map(|position| (position.line, &*position.text)).collect();
        assert_eq!(written, [(1, "1.2.3")]);
    }

    #[test]
    fn a_link_is_followed_only_inside_the_repository() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("a.txt"), "tool@1.2.3").unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("b.txt"), "tool@4.5.6").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("out")).unwrap();
        std::os::unix::fs::symlink("b.txt", root.path().join("in.txt")).unwrap();
        let read = |reference: &str| {
            let config = config::parse(&format!("components:\n  one:\n    - {reference}\n")).unwrap();
            super::read(root.path(), &config.components[0].references[0])
        };
        assert_eq!(read("tool: out/a.txt#/tool@(.*)/").unwrap_err(), "it is a link out of the repository");
        assert_eq!(read("out/a.txt").unwrap_err(), "it is a link out of the repository");
        assert_eq!(read("tool: in.txt#/tool@(.*)/").unwrap()[0].text, "4.5.6");
    }

    #[test]
    fn a_variant_is_left_out_but_a_pre_release_is_not() {
        for (tag, version) in [
            ("1.2.3-slim", "1.2.3"),
            ("v1.2.3-alpine3.20@sha256:ab", "v1.2.3"),
            ("1.2.3-rc.1", "1.2.3-rc.1"),
            ("1.2.3-rc1-slim", "1.2.3-rc1"),
            ("1.2.3-beta-slim", "1.2.3-beta"),
            ("nonroot@sha256:ab", "nonroot"),
            ("sha256:ab", "sha256:ab"),
            ("", ""),
        ] {
            assert_eq!(without_variant(tag), version, "{tag}");
        }
    }

    #[test]
    fn the_same_tag_with_two_digests_is_two_versions() {
        for (one, other, is_same) in [
            ("1.2.3@sha256:aa", "1.2.3@sha256:bb", false),
            ("1.2.3-slim@sha256:aa", "1.2.3@sha256:bb", true),
            ("1.2.3@sha256:aa", "1.2.3", true),
            ("nonroot@sha256:aa", "nonroot@sha256:bb", false),
            ("nonroot@sha256:aa", "nonroot", true),
            ("sha256:aa", "sha256:bb", false),
            ("sha256:aa", "1.2.3@sha256:aa", true),
            ("1.2.3", "1.2.4", false),
        ] {
            assert_eq!(same_image_version(one, other), is_same, "{one} {other}");
            assert_eq!(same_image_version(other, one), is_same, "{other} {one}");
        }
        let error = read_text("Dockerfile", "node", "FROM node:1@sha256:aa\nFROM node:1-slim\nFROM node:1@sha256:bb\n");
        assert!(error.unwrap_err().contains("several versions"));
    }

    #[test]
    fn a_version_that_is_an_address_has_no_secret() {
        let text =
            r#"{"x": "git+https://user:s3cret@h.example/r.git?token=s3cret", "y": "https://user:s3/key9@h.example/r"}"#;
        let version = &read_text("a.json", "x", text).unwrap()[0];
        let shown = "git+https://h.example/r.git";
        assert_eq!((version.text.as_str(), version.positions[0].text.as_str()), (shown, shown));
        assert!(!read_text("a.json", "y", text).unwrap_err().contains("key9"));
        assert!(!read_text("a.sh", "X", "X='https://user:key9$@h.example'").unwrap_err().contains("key9"));
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line() {
        let versions = read_text("Dockerfile", "node", "\u{feff}FROM node:1.2.3\n").unwrap();
        assert_eq!((versions[0].text.as_str(), versions[0].positions[0].column), ("1.2.3", 11));
    }

    #[test]
    fn an_image_and_its_variant_are_the_same_version() {
        let versions =
            read_text("Dockerfile", "node", "FROM node:1.2.3 AS a\nFROM node:1.2.3-slim@sha256:ab\n").unwrap();
        let texts: Vec<_> = versions.iter().map(|version| version.text.as_str()).collect();
        assert_eq!(texts, ["1.2.3", "1.2.3-slim@sha256:ab"]);
    }

    #[test]
    fn a_broken_reference_says_why() {
        for (file, field, text, reason) in [
            ("a.txt", "/tool@(.*)/", "nothing", "nothing matches"),
            ("a.txt", "/tool@(.*)/", "tool@1\ntool@2", "several versions: 1, 2"),
            ("Dockerfile", "node", "FROM node:1.2.3\nFROM node:1.2.4", "several versions: 1.2.3, 1.2.4"),
            ("Dockerfile", "node", "FROM a/node:1\nFROM b/node:1", "short for `a/node` and `b/node`"),
            ("Dockerfile", "node", "FROM deno:1", "no image `node`"),
            ("a.sh", "TOOL", "OTHER=1", "does not set `TOOL`"),
            ("a.sh", "TOOL", "TOOL=${OTHER}", "is not a version"),
            ("a.yaml", "a.b", "a: {c: 1}", "there is no `b`"),
            ("a.yaml", "a.b", "a: 1", "something with `b` inside"),
            ("a.json", "a", "{\"a\": [1]}", "is not a version"),
            ("a.json", "a.3", "{\"a\": [1]}", "there is no `3` in the list"),
            ("a.toml", "a.b", "[a]\nc = 1", "there is no `b`"),
            ("a.toml", "a", "a = ", ""),
        ] {
            let error = read_text(file, field, text).unwrap_err();
            assert!(error.contains(reason), "{file}#{field}: {error}");
            assert!(!error.contains('\n'), "{file}#{field}: {error}");
        }
    }
}
