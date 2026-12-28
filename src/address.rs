//! Where a lockfile says that a package comes from. An SBOM is handed over, so what is private in an address never leaves
//! this module: credentials, queries, which carry tokens, and the paths of a machine.

use regex::Regex;
use std::fmt;
use std::sync::LazyLock;

/// What is written for a place in the machine that made the lockfile.
pub const LOCAL: &str = "file://.";

static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^((?:[a-z0-9.-]+\+)?([a-z][a-z0-9.-]*)://)(?:([^/?#]*)@)?([^/?#]*)([^?#]*)")
        .expect("a fixed expression")
});
static ABSOLUTE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:[a-z0-9.-]+\+)?file:)?(?:[/\\~]|[a-z]:[/\\])").expect("a fixed expression")
});
/// The addresses in a message, which end where its quotes do.
static IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s`"]*|\bfile:[/\\~][^\s`"]*"#).expect("a fixed expression")
});

/// An address that can be written: what it shows has nothing private.
#[derive(Clone, Debug)]
pub struct Address {
    shown: String,
    /// The address as it is, when it is not what it shows. It only tells two addresses apart.
    original: Option<String>,
}

impl Address {
    pub fn new(written: &str) -> Self {
        let shown = without_secrets(written);
        let original = (shown != written).then(|| written.to_owned());
        Address { shown, original }
    }

    pub fn as_str(&self) -> &str {
        &self.shown
    }

    pub fn original(&self) -> Option<&str> {
        self.original.as_deref()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.shown)
    }
}

/// A message, with each address in it as it can be written.
pub fn redacted(message: &str) -> String {
    IN_TEXT.replace_all(message, |address: &regex::Captures<'_>| without_secrets(&address[0])).into_owned()
}

fn without_secrets(written: &str) -> String {
    if ABSOLUTE_PATH.is_match(written) {
        return LOCAL.to_owned();
    }
    let Some(url) = URL.captures(written) else { return written.to_owned() };
    let (scheme, protocol, host, path) = (&url[1], &url[2], &url[4], &url[5]);
    // In ssh, the user is part of the address: `git`.
    let user = url.get(3).filter(|_| !protocol.to_ascii_lowercase().starts_with("http"));
    let user = user.map(|user| user.as_str().split(':').next().unwrap_or_default()).filter(|user| !user.is_empty());
    let user = user.map(|user| format!("{user}@")).unwrap_or_default();
    format!("{scheme}{user}{host}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_has_nothing_private() {
        for (written, shown) in [
            ("https://user:secret@a.example/b.git", "https://a.example/b.git"),
            ("https://secret@a.example:8080/b", "https://a.example:8080/b"),
            ("https://user:se@cret@a.example/std@1.0.0/b", "https://a.example/std@1.0.0/b"),
            ("HTTPS://user:secret@a.example", "HTTPS://a.example"),
            ("git+https://user:secret@a.example/b?token=secret#secret", "git+https://a.example/b"),
            ("ssh://git:secret@a.example/b", "ssh://git@a.example/b"),
            ("git@a.example:b/c.git", "git@a.example:b/c.git"),
            ("https://a.example/b@1.0.0/c", "https://a.example/b@1.0.0/c"),
            ("file:///home/secret/a", LOCAL),
            ("file:/home/secret/a", LOCAL),
            ("git+file:///home/secret/a#0123abc", LOCAL),
            ("/home/secret/a", LOCAL),
            ("file:C:\\Users\\secret", LOCAL),
            ("file:../a", "file:../a"),
            ("../a", "../a"),
        ] {
            let address = Address::new(written);
            assert_eq!(address.as_str(), shown);
            assert_eq!(address.original().is_some(), written != shown);
        }
    }

    #[test]
    fn a_message_has_nothing_private_either() {
        assert_eq!(
            redacted("`a@https://u:p'(s)@h.example/b?c=d` and \"git+ssh://g:p@h/i\", or file:/home/a"),
            "`a@https://h.example/b` and \"git+ssh://g@h/i\", or file://."
        );
    }
}
