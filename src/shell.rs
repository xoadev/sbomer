//! What the commands of a shell install in a system, as a Dockerfile's `RUN` has them.

use crate::pattern::pattern;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

pub const ALPINE_INSTALL: &str = "apk add";

static DELETE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?:^|[\s;&|(/])apk\s(?:[^;&|\n]*?\s)?del\s"));
/// `>`, and the file is the next word.
static REDIRECTION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d*(?:>{1,2}|<)$"));
/// `2>/dev/null`.
static REDIRECTED: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d*[<>]"));
/// A system's package manager as a command, and its verb as a word of the same command, whatever is between them. The
/// commas and the quotes are those of the exec form.
static INSTALL: LazyLock<Regex> = LazyLock::new(|| {
    let (before, between) = (r#"(?:^|[\s;&|()'"`/])"#, r#"[ \t",'](?:[^;&|\n]*?[ \t",'])??"#);
    let after = r#"(?:$|[\s;&|()'",`])"#;
    pattern(&format!("{before}(?:(apk){between}(add)|(apt-get|apt|microdnf|dnf|yum){between}(install)){after}"))
});
/// A command that installs packages.
pub struct Install {
    /// In bytes, from the start of the shell.
    pub offset: usize,
    /// `apk add`.
    pub command: String,
    /// The packages that it names, for `ALPINE_INSTALL`, without their versions.
    pub names: Vec<String>,
    /// The words that only the build can tell the packages of.
    pub variables: Vec<String>,
}

pub fn installs(shell: &str) -> Vec<Install> {
    let shell = without_comments(shell);
    let found = INSTALL.captures_iter(&shell).filter_map(|command| {
        let tool = command.get(1).or(command.get(3)).expect("one of the tools always matches");
        let verb = command.get(2).or(command.get(4)).expect("a tool has its verb");
        let command = format!("{} {}", tool.as_str(), verb.as_str());
        let (names, variables) = if command == ALPINE_INSTALL {
            AlpineCommand::parse(&shell[tool.end()..], "add").left(&shell[verb.end()..])?
        } else {
            (Vec::new(), Vec::new())
        };
        Some(Install { offset: tool.start(), command, names, variables })
    });
    found.collect()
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

    /// The names and the variables that it leaves installed once the commands after it in the same `RUN` have deleted their own, if it is something.
    fn left(self, after: &str) -> Option<(Vec<String>, Vec<String>)> {
        let deleted = DELETE.find_iter(after).flat_map(|delete| Self::parse(&after[delete.end()..], "").names);
        let deleted: HashSet<String> = deleted.collect();
        let had_names = !self.names.is_empty();
        let is_deleted = self.group.is_some_and(|group| deleted.contains(&group));
        let left = self.names.into_iter().filter(|name| !is_deleted && !deleted.contains(name));
        let (variables, names): (Vec<_>, Vec<_>) = left.partition(|name| name.contains(['$', '`']));
        let is_all_deleted = had_names && names.is_empty() && variables.is_empty();
        (!is_all_deleted).then_some((names, variables))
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

#[cfg(test)]
mod tests {
    use super::*;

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
            ("apk add --virtual=.deps a", vec!["a"], vec![]),
            ("apk add -t .deps a; apk add b; apk --no-cache del .other", vec!["a"], vec![]),
        ] {
            let install = &installs(run)[0];
            assert_eq!(
                (&install.names, &install.variables),
                (
                    &names.iter().map(|name| (*name).to_owned()).collect(),
                    &variables.iter().map(|name| (*name).to_owned()).collect()
                ),
                "{run}"
            );
        }
        for run in [
            "apk add --virtual=.deps gcc && make && apk del .deps",
            "apk add --virtual .deps gcc && make && apk del .deps",
            "apk add gcc; make; apk del --purge gcc",
        ] {
            assert!(installs(run).is_empty(), "{run}");
        }
        assert_eq!(installs("[\"apk\", \"add\", \"a\"]")[0].names, ["a"]);
    }
}
