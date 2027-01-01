//! The images a Dockerfile takes from outside, and where it writes the version of each.

use crate::graph;
use crate::pattern::pattern;
use crate::reference::{BYTE_ORDER_MARK, line_at};
use crate::shell::{self, Install};
use regex::{Captures, Regex};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

static ARG: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^ARG\s"));
static DEFAULT: LazyLock<Regex> = LazyLock::new(|| pattern(r#"\s(\w+)=(?:"([^"]*)"|'([^']*)'|(\S*))"#));
static FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^FROM\s+(?:--\S+\s+)*(\S+)(?:\s+AS\s+(\S+))?"));
static COPY_FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^(?:COPY|ADD)\s+(?:--\S+\s+)*?--from=(\S+)"));
static MOUNT_FROM: LazyLock<Regex> = LazyLock::new(|| pattern(r"--mount=(?:\S*,)?from=([^\s,]+)"));
/// A whole word: `<<<` is a string for the command, and the `<<` of `$((1<<2))` is inside a word.
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| pattern(r#"^\d*<<(-?)["']?([^<"']+)["']?$"#));
static RUN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^RUN\s"));
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\$(?:(\w+)|\{(\w+)(?::?-([^}]*))?\})"));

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
    /// Whether what it has can end in the image: the last stage starts from it, copies from it, or does either with a
    /// stage that does.
    pub ships: bool,
    /// Whether it can take a variable: only the `FROM` of a stage, and not a `--from` nor a mount.
    pub takes_variables: bool,
}

impl Image {
    pub fn reference(&self) -> String {
        let separator = match self.version.as_str() {
            "" => "",
            version if version.starts_with("sha256:") => "@",
            _ => ":",
        };
        format!("{}{separator}{}", self.name, self.version)
    }

    /// The variable with no value that leaves unknown which image it is.
    pub fn unknown_variable(&self) -> Option<&str> {
        let part = [&self.name, &self.version].into_iter().find(|part| part.contains('$'))?;
        let variable = VARIABLE.find(part).map(|variable| variable.as_str());
        variable.or_else(|| part.find('$').map(|start| &part[start..]))
    }
}

struct Stage {
    name: Option<String>,
    /// The stage it starts from, when it is not an image from outside.
    base: Option<usize>,
    /// The stages it copies from.
    copies: Vec<usize>,
}

pub struct Dockerfile {
    /// Every image from outside, in order: the bases of the stages, and what is copied or mounted from an image.
    pub images: Vec<Image>,
    /// Where a stage that ends in the image installs packages of its system, which only the build knows, each with its line.
    pub installs: Vec<(usize, Install)>,
}

/// The images a name stands for: those with that full name, or else those whose last part it is.
pub fn named<'images>(images: &'images [Image], name: &str) -> Vec<&'images Image> {
    let full: Vec<_> = images.iter().filter(|image| image.name == name).collect();
    if full.is_empty() {
        images.iter().filter(|image| image.name.rsplit('/').next() == Some(name)).collect()
    } else {
        full
    }
}

/// The registry of an image, when its name has one, and the rest of it.
pub fn host(name: &str) -> Option<(&str, &str)> {
    name.split_once('/').filter(|(host, _)| host.contains(['.', ':']) || *host == "localhost")
}

pub fn images(text: &str) -> Vec<Image> {
    read(text).images
}

/// A variable with no default before the first FROM stays as it is written.
pub fn read(text: &str) -> Dockerfile {
    let mut reader = Reader { text, ..Reader::default() };
    for instruction in instructions(text) {
        if let Some(from) = FROM.captures(&instruction.text) {
            reader.stage(&instruction, &from);
        } else if ARG.is_match(&instruction.text) {
            reader.arguments(&instruction);
        } else {
            reader.sources(&instruction);
            if RUN.is_match(&instruction.text) {
                reader.installs(&instruction);
            }
        }
    }
    reader.finish()
}

/// What is known of a Dockerfile while its instructions are read in order.
#[derive(Default)]
struct Reader<'text> {
    text: &'text str,
    /// The defaults of those before the first FROM.
    arguments: HashMap<&'text str, Expanded>,
    stages: Vec<Stage>,
    /// Each with the stage that starts from it or copies from it, or none when it is only mounted for a RUN.
    images: Vec<(Option<usize>, Image)>,
    /// Each with its stage.
    installs: Vec<(Option<usize>, (usize, Install))>,
}

impl Reader<'_> {
    fn current_stage(&self) -> Option<usize> {
        self.stages.len().checked_sub(1)
    }

    fn stage(&mut self, instruction: &Instruction, from: &Captures) {
        let written = instruction.in_file(from.get(1).expect("FROM's group 1 always matches"));
        let reference = Expanded::new(self.text, written, &self.arguments);
        let base = stage_named(&self.stages, &reference.text);
        if reference.text != "scratch" && base.is_none() {
            self.images.push((Some(self.stages.len()), reference.image()));
        }
        let name = from.get(2).map(|name| name.as_str().to_lowercase());
        self.stages.push(Stage { name, base, copies: Vec::new() });
    }

    fn arguments(&mut self, instruction: &Instruction) {
        if !self.stages.is_empty() {
            return;
        }
        for argument in DEFAULT.captures_iter(&instruction.text) {
            let name = instruction.in_file(argument.get(1).expect("the name always matches"));
            let default = argument.iter().skip(2).flatten().next().expect("one of the values always matches");
            let default = Expanded::new(self.text, instruction.in_file(default), &self.arguments);
            self.arguments.insert(&self.text[name], default);
        }
    }

    /// What it copies or mounts from another stage or from an image.
    fn sources(&mut self, instruction: &Instruction) {
        let stage = self.current_stage();
        let copied = COPY_FROM.captures_iter(&instruction.text).map(|copied| (copied, stage));
        let mounted = MOUNT_FROM.captures_iter(&instruction.text).map(|mounted| (mounted, None));
        for (source, stage) in copied.chain(mounted) {
            let source = source.get(1).expect("the group always matches");
            let number = source.as_str().parse().ok();
            if let Some(copied) = number.or_else(|| stage_named(&self.stages, source.as_str())) {
                if let Some(stage) = stage {
                    self.stages[stage].copies.push(copied);
                }
            } else {
                let image = Expanded::new(self.text, instruction.in_file(source), &HashMap::new()).image();
                self.images.push((stage, Image { takes_variables: false, ..image }));
            }
        }
    }

    fn installs(&mut self, instruction: &Instruction) {
        let heredocs = instruction.heredocs.clone();
        let parts = [(instruction.text.as_str(), instruction.start), (&self.text[heredocs.clone()], heredocs.start)];
        for (shell, start) in parts {
            for install in shell::installs(shell) {
                let line = line_at(self.text, start + install.offset);
                self.installs.push((self.current_stage(), (line, install)));
            }
        }
    }

    fn finish(self) -> Dockerfile {
        let shipping = shipping(&self.stages);
        let ships = |stage: Option<usize>| stage.is_some_and(|stage| shipping.contains(&stage));
        let images = self.images.into_iter().map(|(stage, image)| Image { ships: ships(stage), ..image });
        let installs = self.installs.into_iter().filter(|(stage, _)| ships(*stage)).map(|(_, install)| install);
        Dockerfile { images: images.collect(), installs: installs.collect() }
    }
}

/// The last stage, and those it takes something from, directly or through another.
fn shipping(stages: &[Stage]) -> HashSet<usize> {
    let sources = |index: usize| {
        let stage = stages.get(index).into_iter();
        Ok(stage.flat_map(|stage| stage.base.iter().chain(&stage.copies)).copied())
    };
    graph::reachable(stages.len().checked_sub(1).into_iter().collect(), sources).expect("a stage is always read")
}

/// The image that a reference on its own names, with its variables that have a default replaced.
pub fn image(reference: &str) -> Image {
    Expanded::new(reference, 0..reference.len(), &HashMap::new()).image()
}

fn stage_named(stages: &[Stage], name: &str) -> Option<usize> {
    let name = name.to_lowercase();
    stages.iter().rposition(|stage| stage.name.as_ref() == Some(&name))
}

struct Instruction {
    start: usize,
    /// As written, but with spaces for what only continues it on the next line, so that each byte keeps its place.
    text: String,
    /// The bytes of the heredocs after it.
    heredocs: Range<usize>,
}

impl Instruction {
    fn in_file(&self, found: regex::Match<'_>) -> Range<usize> {
        self.start + found.start()..self.start + found.end()
    }
}

/// The instructions, apart from the heredocs after them: a `FROM` inside a RUN or a heredoc is not one.
fn instructions(text: &str) -> Vec<Instruction> {
    let mut found: Vec<Instruction> = Vec::new();
    let without_mark = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
    let mut lines = without_mark.split_inclusive('\n');
    let mut start = text.len() - without_mark.len();
    let mut continues = false;
    while let Some(line) = lines.next() {
        let written = line.trim();
        let is_blank = written.is_empty() || written.starts_with('#');
        if !continues && !is_blank {
            found.push(Instruction { start, text: String::new(), heredocs: 0..0 });
        }
        if let Some(instruction) = found.last_mut().filter(|_| continues || !is_blank) {
            let kept = if is_blank { "" } else { line.trim_end().trim_end_matches('\\') };
            instruction.text += kept;
            instruction.text += &" ".repeat(line.len() - kept.len());
            continues = is_blank || written.ends_with('\\');
            if !continues {
                let first = start + line.len();
                for heredoc in heredocs(&instruction.text) {
                    start += skip_heredoc(&mut lines, &heredoc);
                }
                instruction.heredocs = first..start + line.len();
            }
        }
        start += line.len();
    }
    for instruction in &mut found {
        let indented = instruction.text.len() - instruction.text.trim_start().len();
        instruction.start += indented;
        instruction.text.drain(..indented);
    }
    found
}

struct Heredoc {
    word: String,
    indented: bool,
}

fn heredocs(instruction: &str) -> Vec<Heredoc> {
    let takes_them = ["RUN", "COPY", "ADD"].iter().any(|name| {
        instruction.split_whitespace().next().is_some_and(|instruction| instruction.eq_ignore_ascii_case(name))
    });
    let words = instruction.split_whitespace().filter(|_| takes_them).filter_map(|word| HEREDOC.captures(word));
    words.map(|word| Heredoc { word: word[2].to_owned(), indented: !word[1].is_empty() }).collect()
}

/// Moves past a heredoc and says how many bytes it takes. One that never ends was not one.
fn skip_heredoc(lines: &mut std::str::SplitInclusive<'_, char>, heredoc: &Heredoc) -> usize {
    let mut ahead = lines.clone();
    let mut length = 0;
    while let Some(line) = ahead.next() {
        length += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if heredoc.word == if heredoc.indented { line.trim_start_matches('\t') } else { line } {
            *lines = ahead;
            return length;
        }
    }
    0
}

/// An image's reference with its variables replaced, which remembers where each piece of it is written.
#[derive(Clone)]
struct Expanded {
    text: String,
    pieces: Vec<Piece>,
}

#[derive(Clone)]
struct Piece {
    expanded: Range<usize>,
    written: Range<usize>,
    is_variable: bool,
}

impl Expanded {
    fn new(text: &str, reference: Range<usize>, arguments: &HashMap<&str, Expanded>) -> Self {
        let mut expanded = Expanded { text: String::new(), pieces: Vec::new() };
        let mut end = reference.start;
        for variable in VARIABLE.captures_iter(&text[reference.clone()]) {
            let in_text = |found: regex::Match<'_>| reference.start + found.start()..reference.start + found.end();
            let whole = in_text(variable.get(0).expect("group 0 always matches"));
            let name = variable.get(1).or(variable.get(2)).expect("a variable has a name").as_str();
            let argument = arguments.get(name).filter(|value| !value.text.is_empty());
            if argument.is_none() && variable.get(3).is_none() {
                continue;
            }
            expanded.push(text, end..whole.start, false);
            if let Some(argument) = argument {
                let start = expanded.text.len();
                expanded.text += &argument.text;
                expanded.pieces.extend(argument.pieces.iter().map(|piece| Piece {
                    expanded: start + piece.expanded.start..start + piece.expanded.end,
                    written: piece.written.clone(),
                    is_variable: true,
                }));
            } else if let Some(fallback) = variable.get(3) {
                expanded.push(text, in_text(fallback), true);
            }
            end = whole.end;
        }
        expanded.push(text, end..reference.end, false);
        expanded
    }

    fn push(&mut self, text: &str, written: Range<usize>, is_variable: bool) {
        let start = self.text.len();
        self.text.push_str(&text[written.clone()]);
        self.pieces.push(Piece { expanded: start..self.text.len(), written, is_variable });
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
        Image { name, version, bytes, ships: false, takes_variables: true }
    }

    /// Where a range of the expanded text is written: in the variable it takes something from, if there is one.
    fn source(&self, wanted: Range<usize>) -> Range<usize> {
        let overlaps = |piece: &&Piece| piece.expanded.start < wanted.end && wanted.start < piece.expanded.end;
        let from_variable = self.pieces.iter().filter(|piece| piece.is_variable).find(overlaps);
        let last = self.pieces.last().expect("a reference has at least one piece");
        let piece = from_variable.or_else(|| self.pieces.iter().find(overlaps)).unwrap_or(last);
        let Range { start, end } = piece.expanded;
        let offset = |place: usize| piece.written.start + place.clamp(start, end) - start;
        offset(wanted.start)..offset(wanted.end)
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
    fn an_argument_of_a_stage_is_not_for_the_next_from() {
        let text = "ARG V=1.2.3\nFROM node:$V\nARG V=4.5.6\nFROM deno:$V\n";
        assert_eq!(found(text), [image("node", "1.2.3", "1.2.3"), image("deno", "1.2.3", "1.2.3")]);
    }

    #[test]
    fn an_argument_can_use_the_ones_before_it() {
        let text = "ARG V=1.2.3\nARG V=$V\nARG BASE=node:${V}-slim\nARG LOST=a:$UNSET\nFROM $BASE\nFROM $LOST\n";
        assert_eq!(found(text), [image("node", "1.2.3-slim", "1.2.3"), image("a", "$UNSET", "$UNSET")]);
        let unknown: Vec<_> = images(text).iter().map(|image| image.unknown_variable().map(str::to_owned)).collect();
        assert_eq!(unknown, [None, Some("$UNSET".to_owned())]);
    }

    #[test]
    fn a_from_inside_another_instruction_is_not_a_stage() {
        let text =
            "FROM node:1.2.3\nRUN query \\\n  # why\n  FROM users\nRUN <<EOF\nFROM people\nEOF\nFROM deno:4.5.6\n";
        assert_eq!(found(text), [image("node", "1.2.3", "1.2.3"), image("deno", "4.5.6", "4.5.6")]);
    }

    #[test]
    fn what_looks_like_a_heredoc_does_not_hide_the_next_images() {
        for run in ["cat <<<\"word\"", "x=$((1<<2))", "echo \"a <<b c\"", "cat <<EOF > /a\nFROM users\nEOF"] {
            assert_eq!(found(&format!("RUN {run}\nFROM node:1.2.3\n")), [image("node", "1.2.3", "1.2.3")], "{run}");
        }
        let two = "COPY <<-one <<'two' /a/\nFROM a\n\tone\nFROM b\ntwo\nFROM node:1.2.3\n";
        assert_eq!(found(two), [image("node", "1.2.3", "1.2.3")]);
    }

    #[test]
    fn an_instruction_can_continue_on_the_next_line() {
        let text = "ARG A=4.5.6 \\\n  B=7.8.9\nFROM --platform=$BUILDPLATFORM \\\n  # why\n\n  node:1.2.3 \\ \n  AS build\n\
                    COPY \\\n  --from=build /a /a\n  FROM deno:$A\nFROM bun:$B";
        assert_eq!(
            found(text),
            [image("node", "1.2.3", "1.2.3"), image("deno", "4.5.6", "4.5.6"), image("bun", "7.8.9", "7.8.9")]
        );
    }

    #[test]
    fn what_the_last_stage_starts_from_or_copies_ships() {
        let ships = |text: &str| {
            images(text).into_iter().filter(|image| image.ships).map(|image| image.name).collect::<Vec<_>>()
        };
        assert_eq!(ships("FROM build:1 AS a\nCOPY --from=tool:1 / /\nFROM base:1\n"), ["base"]);
        assert_eq!(
            ships("FROM build:1 AS a\nCOPY --from=tool:1 / /\nFROM a AS b\nFROM base:1\nCOPY --from=b / /\n"),
            ["build", "tool", "base"]
        );
        assert_eq!(ships("FROM build:1\nFROM base:1\nCOPY --from=0 / /\n"), ["build", "base"]);
        assert_eq!(ships("FROM build:1 AS a\nFROM base:1\nRUN --mount=from=a,target=/a true\n"), ["base"]);
        assert_eq!(ships("FROM base:1 AS a\nFROM other:1\nFROM a\nCOPY --from=tool:1 / /\n"), ["base", "tool"]);
        assert_eq!(ships("FROM base:1\nRUN --mount=from=tool:1,target=/t true\n"), ["base"]);
    }

    #[test]
    fn what_a_stage_that_ships_installs_is_found_in_its_line() {
        let installs = |text: &str| {
            let installs = read(text).installs.into_iter().map(|(line, install)| (line, install.command));
            installs.collect::<Vec<_>>()
        };
        for (run, line, command) in [
            ("RUN apk add openssh", 2, "apk add"),
            ("RUN apk --no-cache add a", 2, "apk add"),
            ("RUN set -e; \\\n  # why\n  apt-get -y -o A::B=c \\\n  install a", 4, "apt-get install"),
            ("RUN [\"microdnf\", \"-y\", \"install\", \"a\"]", 2, "microdnf install"),
            ("RUN <<EOF\nset -e\ndnf install -y a\nEOF", 4, "dnf install"),
            ("RUN yum install a && true", 2, "yum install"),
            ("RUN apt-get -t bookworm install x", 2, "apt-get install"),
            ("RUN apk --repository http://h.example/a add x", 2, "apk add"),
            ("RUN dnf -c f install x", 2, "dnf install"),
            ("RUN apt-get -o Dpkg::Options::=\"--force-confold\" install x", 2, "apt-get install"),
            ("RUN echo \"a # b\" 'it # is' a#b; /sbin/apk add x", 2, "apk add"),
            ("RUN <<EOF\n# don't\napt-get -y \\\n  install a\nEOF", 4, "apt-get install"),
        ] {
            let expected = [(line, command.to_owned())];
            assert_eq!(installs(&format!("FROM a:1\n{run}\n")), expected, "{run}");
            assert_eq!(
                installs(&format!("FROM a:1 AS b\n{run}\nFROM scratch\nCOPY --from=b / /\n")),
                expected,
                "{run}"
            );
            assert_eq!(installs(&format!("FROM a:1 AS b\n{run}\nFROM scratch\n")), [], "{run}");
        }
        for run in [
            "RUN apt-get update && ./install",
            "RUN apt-get update; install a b",
            "RUN apt-get update \\\n  | install a b",
            "RUN <<EOF\napt-get update\ninstall a b\nEOF",
            "RUN snapk add a",
            "RUN apk info added",
            "COPY apk add",
            "RUN npm install",
            "RUN echo ok # apk add x",
            "RUN echo ok;# apk add x",
            "RUN <<EOF\n# apt-get install x\ntrue # ñ apk add x\nEOF",
        ] {
            assert_eq!(installs(&format!("FROM a:1\n{run}\n")), [], "{run}");
        }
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
