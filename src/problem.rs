use crate::config::{FILE, Reference};
use serde::Serialize;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    BrokenReference,
    Different,
    Unpinned,
    Undeclared,
    ExpiredException,
    UnusedException,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Kind::BrokenReference => "broken reference",
            Kind::Different => "different",
            Kind::Unpinned => "unpinned",
            Kind::Undeclared => "undeclared",
            Kind::ExpiredException => "expired exception",
            Kind::UnusedException => "unused exception",
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Problem {
    pub kind: Kind,
    pub name: String,
    pub files: Vec<String>,
    pub versions: Vec<String>,
    pub message: String,
}

impl Problem {
    pub fn broken(reference: &Reference, reason: &str) -> Self {
        Problem {
            kind: Kind::BrokenReference,
            name: reference.name().to_owned(),
            files: vec![reference.file.clone()],
            versions: Vec::new(),
            message: format!("{reference} ({FILE}:{}): {reason}", reference.line),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}: {}", self.kind, self.name, self.message)
    }
}
