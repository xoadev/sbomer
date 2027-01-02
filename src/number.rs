//! A version that is only numbers, which are the ones that `upgrade` takes.

use crate::pattern::pattern;
use regex::Regex;
use std::fmt;
use std::sync::LazyLock;

static NUMBER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9]+(?:\.[0-9]+)*$"));
static WRITTEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)^(v?)([0-9]+(?:\.[0-9]+)*)(.*)$"));

/// In order, by its parts. Two that are written in another way, `1.04` and `1.4`, are the same version but not equal.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Number {
    parts: Vec<u64>,
    text: String,
}

impl Number {
    pub fn parse(text: &str) -> Option<Self> {
        if !NUMBER.is_match(text) {
            return None;
        }
        let parts = text.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
        Some(Number { parts, text: text.to_owned() })
    }

    /// The one of a version that can say, after a `+`, what it was built with. Its registry has one of each number.
    pub fn without_build(version: &str) -> Option<Self> {
        Number::parse(version.split_once('+').map_or(version, |(number, _)| number))
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_newer_than(&self, other: &Number) -> bool {
        self.parts > other.parts
    }

    pub fn is_same_version(&self, other: &Number) -> bool {
        self.parts == other.parts
    }

    /// `1.2` is not written as `1.2.3` is, and can mean all of its patches.
    pub fn has_form_of(&self, other: &Number) -> bool {
        self.parts.len() == other.parts.len()
    }

    /// Whether the first number that is not zero, or one before it, is another.
    pub fn is_major_from(&self, current: &Number) -> bool {
        let first = current.parts.iter().position(|part| *part != 0).unwrap_or(current.parts.len() - 1);
        self.parts.get(..=first) != current.parts.get(..=first)
    }
}

impl fmt::Display for Number {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

/// A version as a file has it, around its number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written<'text> {
    /// A `v`, or nothing.
    pub prefix: &'text str,
    pub number: Number,
    pub suffix: &'text str,
}

impl<'text> Written<'text> {
    pub fn parse(text: &'text str) -> Option<Self> {
        let parts = WRITTEN.captures(text)?;
        let [prefix, number, suffix] = parts.extract().1;
        Some(Written { prefix, number: Number::parse(number)?, suffix })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(text: &str) -> Number {
        Number::parse(text).unwrap()
    }

    #[test]
    fn only_plain_numbers_are_one() {
        for text in ["", "v1.2.3", "1.2.3-rc.1", "1..2", "1.2.3+a", "1.2.3\n", "1.x", "99999999999999999999.1", "١.٢"]
        {
            assert!(Number::parse(text).is_none(), "{text}");
        }
    }

    #[test]
    fn numbers_are_in_order_by_their_parts() {
        assert!(number("1.10.0") > number("1.9.9"));
        assert!(number("2.0") > number("1.10"));
    }

    #[test]
    fn a_major_is_the_first_number_that_is_not_zero() {
        for (current, next, is_major) in [
            ("1.2.3", "1.3.0", false),
            ("1.2.3", "2.0.0", true),
            ("0.1.2", "0.1.3", false),
            ("0.1.2", "0.2.0", true),
            ("0.1.2", "1.1.0", true),
            ("0.0.1", "0.0.2", true),
        ] {
            assert_eq!(number(next).is_major_from(&number(current)), is_major, "{current} {next}");
        }
    }
}
