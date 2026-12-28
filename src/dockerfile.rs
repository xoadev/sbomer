//! The images a Dockerfile takes from outside, and where it writes the version of each.

use crate::reference::BYTE_ORDER_MARK;
use regex::Regex;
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
static DELETE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?:^|[\s;&|(/])apk\s(?:[^;&|\n]*?\s)?del\s"));
/// `>`, and the file is the next word.
static REDIRECTION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d*(?:>{1,2}|<)$"));
/// `2>/dev/null`.
static REDIRECTED: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d*[<>]"));
static RUN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^RUN\s"));
/// A system's package manager as a command, and its verb as a word of the same command, whatever is between them. The
/// commas and the quotes are those of the exec form.
static INSTALL: LazyLock<Regex> = LazyLock::new(|| {
    let (before, between) = (r#"(?:^|[\s;&|()'"`/])"#, r#"[ \t",'](?:[^;&|\n]*?[ \t",'])??"#);
    let after = r#"(?:$|[\s;&|()'",`])"#;
    pattern(&format!("{before}(?:(apk){between}(add)|(apt-get|apt|microdnf|dnf|yum){between}(install)){after}"))
});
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
    /// Where a stage that ends in the image installs packages of its system, which only the build knows.
    pub installs: Vec<Install>,
}

pub const ALPINE_INSTALL: &str = "apk add";

pub struct Install {
    pub line: usize,
    /// `apk add`.
    pub command: String,
    /// The packages that it names, for `ALPINE_INSTALL`, without their versions.
    pub names: Vec<String>,
    /// The words that only the build can tell the packages of.
    pub variables: Vec<String>,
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

pub fn images(text: &str) -> Vec<Image> {
    read(text).images
}

/// A variable with no default before the first FROM stays as it is written.
pub fn read(text: &str) -> Dockerfile {
    let mut images = Vec::new();
    let mut arguments: HashMap<&str, Expanded> = HashMap::new();
    let mut stages: Vec<Stage> = Vec::new();
    // The stage of each image that is copied into it or its base, and not only mounted for a RUN.
    let mut stage_of: Vec<Option<usize>> = Vec::new();
    let mut installs: Vec<(Option<usize>, Install)> = Vec::new();
    for Instruction { start, text: instruction, heredocs } in instructions(text) {
        let in_text = |found: regex::Match<'_>| start + found.start()..start + found.end();
        if let Some(from) = FROM.captures(&instruction) {
            let reference =
                Expanded::new(text, in_text(from.get(1).expect("FROM's group 1 always matches")), &arguments);
            let base = stage_named(&stages, &reference.text);
            if reference.text != "scratch" && base.is_none() {
                images.push(reference.image());
                stage_of.push(Some(stages.len()));
            }
            stages.push(Stage { name: from.get(2).map(|name| name.as_str().to_lowercase()), base, copies: Vec::new() });
        } else if ARG.is_match(&instruction) {
            for argument in DEFAULT.captures_iter(&instruction).filter(|_| stages.is_empty()) {
                let name = in_text(argument.get(1).expect("the name always matches"));
                let default = argument.iter().skip(2).flatten().next().expect("one of the values always matches");
                let default = Expanded::new(text, in_text(default), &arguments);
                arguments.insert(&text[name], default);
            }
        } else {
            let current = stages.len().checked_sub(1);
            let copied = COPY_FROM.captures_iter(&instruction).map(|copied| (copied, current));
            let mounted = MOUNT_FROM.captures_iter(&instruction).map(|mounted| (mounted, None));
            for (source, stage) in copied.chain(mounted) {
                let source = source.get(1).expect("the group always matches");
                let number = source.as_str().parse().ok();
                if let Some(copied) = number.or_else(|| stage_named(&stages, source.as_str())) {
                    if let Some(stage) = stage {
                        stages[stage].copies.push(copied);
                    }
                } else {
                    let image = Expanded::new(text, in_text(source), &HashMap::new()).image();
                    images.push(Image { takes_variables: false, ..image });
                    stage_of.push(stage);
                }
            }
            for (part, start) in [(instruction.as_str(), start), (&text[heredocs.clone()], heredocs.start)] {
                let shell = without_comments(part);
                let found = INSTALL.captures_iter(&shell).filter(|_| RUN.is_match(&instruction));
                for command in found {
                    let tool = command.get(1).or(command.get(3)).expect("one of the tools always matches");
                    let verb = command.get(2).or(command.get(4)).expect("a tool has its verb");
                    let line = text[..start + tool.start()].matches('\n').count() + 1;
                    let install = Install {
                        line,
                        command: format!("{} {}", tool.as_str(), verb.as_str()),
                        names: Vec::new(),
                        variables: Vec::new(),
                    };
                    let install = if install.command == ALPINE_INSTALL {
                        AlpineCommand::parse(&shell[tool.end()..], "add").install(install, &shell[verb.end()..])
                    } else {
                        Some(install)
                    };
                    installs.extend(install.map(|install| (current, install)));
                }
            }
        }
    }
    let shipping = shipping(&stages);
    for (image, stage) in images.iter_mut().zip(stage_of) {
        image.ships = stage.is_some_and(|stage| shipping.contains(&stage));
    }
    let installs = installs.into_iter().filter(|(stage, _)| stage.is_some_and(|stage| shipping.contains(&stage)));
    Dockerfile { images, installs: installs.map(|(_, install)| install).collect() }
}

/// An `apk add` or an `apk del`.
#[derive(Default)]
struct AlpineCommand {
    /// Its words that are neither options nor files.
    names: Vec<String>,
    /// The name that `add` gives to all of them.
    group: Option<String>,
}

impl AlpineCommand {
    /// The options whose value is the next word.
    const WITH_VALUE: [&str; 14] = [
        "-X",
        "--repository",
        "-p",
        "--root",
        "-t",
        "--virtual",
        "--arch",
        "--cache-dir",
        "--cache-max-age",
        "--keys-dir",
        "--progress-fd",
        "--repositories-file",
        "--timeout",
        "--wait",
    ];

    /// From what follows `apk`, up to the end of the command.
    fn parse(shell: &str, verb: &str) -> Self {
        let command = shell.split([';', '&', '|', '\n', ')']).next().unwrap_or_default();
        let mut words = command.split(|character: char| character.is_whitespace() || "\",'[]".contains(character));
        let mut found = AlpineCommand::default();
        let mut has_verb = false;
        while let Some(word) = words.next() {
            let mut value = || words.by_ref().find(|word| !word.is_empty());
            if let Some(group) = word.strip_prefix("--virtual=") {
                found.group = Some(group.to_owned());
            } else if ["-t", "--virtual"].contains(&word) {
                found.group = value().map(str::to_owned);
            } else if Self::WITH_VALUE.contains(&word) || REDIRECTION.is_match(word) {
                value();
            } else if word == verb && !has_verb {
                has_verb = true;
            } else if !word.is_empty() && !word.starts_with('-') && !REDIRECTED.is_match(word) && !is_file(word) {
                found.names.push(word.split(['=', '<', '>', '~', '@']).next().unwrap_or(word).to_owned());
            }
        }
        found
    }

    /// What it leaves installed once the commands after it in the same `RUN` have deleted their own, if it is something.
    fn install(self, install: Install, after: &str) -> Option<Install> {
        let deleted = DELETE.find_iter(after).flat_map(|delete| Self::parse(&after[delete.end()..], "").names);
        let deleted: HashSet<String> = deleted.collect();
        let had_names = !self.names.is_empty();
        let is_deleted = self.group.is_some_and(|group| deleted.contains(&group));
        let left = self.names.into_iter().filter(|name| !is_deleted && !deleted.contains(name));
        let (variables, names): (Vec<_>, Vec<_>) = left.partition(|name| name.contains(['$', '`']));
        let is_all_deleted = had_names && names.is_empty() && variables.is_empty();
        (!is_all_deleted).then_some(Install { names, variables, ..install })
    }
}

/// A package's file, which `apk` takes only with a path or its extension.
fn is_file(word: &str) -> bool {
    !word.contains('$') && (word.contains('/') || word.ends_with(".apk"))
}

/// The commands of a shell, each byte in its place, with spaces for the comments and for what continues a line.
fn without_comments(shell: &str) -> String {
    let mut quote = None;
    let mut in_comment = false;
    let mut before = ' ';
    let mut text = String::with_capacity(shell.len());
    let mut characters = shell.chars().peekable();
    while let Some(character) = characters.next() {
        in_comment = in_comment && character != '\n';
        if character == '\\' && !in_comment && quote != Some('\'') {
            let escaped = characters.next_if(|next| *next != '\r');
            let is_line = escaped.is_none_or(|escaped| escaped == '\n');
            text.push(if is_line { ' ' } else { character });
            text.extend(escaped.map(|escaped| if escaped == '\n' { ' ' } else { escaped }));
            before = if is_line { ' ' } else { 'x' };
            continue;
        }
        match quote {
            Some(open) if open == character => quote = None,
            None if !in_comment && matches!(character, '"' | '\'') => quote = Some(character),
            None if character == '#' && (before.is_whitespace() || ";&|(".contains(before)) => in_comment = true,
            _ => {}
        }
        if in_comment {
            text.extend(std::iter::repeat_n(' ', character.len_utf8()));
        } else {
            text.push(character);
        }
        before = character;
    }
    text
}

/// The last stage, and those it takes something from, directly or through another.
fn shipping(stages: &[Stage]) -> HashSet<usize> {
    let mut found = HashSet::new();
    let mut pending: Vec<_> = stages.len().checked_sub(1).into_iter().collect();
    while let Some(index) = pending.pop() {
        if let Some(stage) = stages.get(index).filter(|_| found.insert(index)) {
            pending.extend(stage.base.iter().chain(&stage.copies));
        }
    }
    found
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
            let installs = read(text).installs.into_iter().map(|install| (install.line, install.command));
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
    fn the_packages_that_an_apk_add_names_are_found() {
        for (run, names, variables) in [
            ("apk add openssh", vec!["openssh"], vec![]),
            ("apk add -U --no-cache 'a=1.2.3-r0' \"b>1\" c@edge d~2 && e", vec!["a", "b", "c", "d"], vec![]),
            ("apk --repository http://h.example/a -X b add c > /dev/null 2>&1", vec!["c"], vec![]),
            ("apk add --virtual .deps a b \\\n  c; true", vec!["a", "b", "c"], vec![]),
            ("apk add ./a.apk b.apk /c/d e", vec!["e"], vec![]),
            ("apk add a $PACKAGES ${B}=1", vec!["a"], vec!["$PACKAGES", "${B}"]),
            ("apk add a b && make && apk del b", vec!["a"], vec![]),
            ("apk add -t .deps a; apk add b; apk --no-cache del .other", vec!["a"], vec![]),
        ] {
            let install = &read(&format!("FROM a:1\nRUN {run}\n")).installs[0];
            assert_eq!(
                (&install.names, &install.variables),
                (
                    &names.iter().map(|name| (*name).to_owned()).collect(),
                    &variables.iter().map(|name| (*name).to_owned()).collect()
                ),
                "{run}"
            );
        }
        for run in ["apk add --virtual .deps gcc && make && apk del .deps", "apk add gcc; make; apk del --purge gcc"] {
            assert!(read(&format!("FROM a:1\nRUN {run}\n")).installs.is_empty(), "{run}");
        }
        let exec = read("FROM a:1\nRUN [\"apk\", \"add\", \"a\"]\n");
        assert_eq!(exec.installs[0].names, ["a"]);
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
