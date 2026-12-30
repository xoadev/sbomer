//! Where a package comes from. What sbomer writes is handed over, so what is private in an address never leaves this module:
//! credentials, queries, which carry tokens, and the paths of a machine. Only an address of a known form is written; any
//! other is an error that does not say it.

use crate::pattern::pattern;
use regex::Regex;
use std::fmt;
use std::sync::LazyLock;

/// What is written for a place in the machine that made the lockfile.
pub const LOCAL: &str = "file://.";

const UNKNOWN: &str = "it has an address of a form that sbomer does not know, which is not written here since it may have \
                       a secret";

/// `scheme://user@host:port/path?query#fragment`.
static URL: LazyLock<Regex> = LazyLock::new(|| {
    let host = r"[a-z0-9._-]+|\[[0-9a-f:.]+\]";
    pattern(&format!(
        r"(?i)^((?:[a-z]+\+)?([a-z][a-z0-9.-]*)://)(?:([^/?#\s]*)@)?((?:{host})(?::\d*)?)(/[^?#\s\\]*)?(?:[?#].*)?$"
    ))
});
static GIT_OVER_SSH: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^git@[a-z0-9._-]+:([^?#\s:@\\]+)$"));
/// Also a registry's host, with its port, and an image there. An `@` only starts a part, as npm's scopes do.
static RELATIVE_PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:file:)?(?:@?[^/?#:@\\]+(?:/|$))+$|^[A-Za-z0-9._-]+:\d+(?:/[^?#:@\\]*)?$"));
static ABSOLUTE_PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^(?:(?:[a-z]+\+)?file:)?(?:[/\\~]|[a-z]:[/\\])"));

/// A path of a machine where it could be a name or a version: `~1.2` is one.
static MACHINE_PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^(?:(?:[a-z]+\+)?file:)?(?:[/\\]|~[^/\\]*[/\\]|[a-z]:[/\\])"));

/// What has an `@` or a `:/` where only an address does, once `NOT_ADDRESSES` are out.
static LIKE_AN_ADDRESS: LazyLock<Regex> = LazyLock::new(|| pattern(r":/|:[^@]*@|@[^@]*:"));
static NOT_ADDRESSES: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"@sha(?:256|512):[0-9a-f]*|(?:npm|jsr|runtime|workspace|pkg):"));
static COMMIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"#([0-9a-f]{40}|[0-9a-f]{64})$"));

/// An address that can be written: what it shows has nothing private.
#[derive(Clone, Debug)]
pub struct Address {
    shown: String,
    /// The address as it is, when it is not what it shows. It only tells two addresses apart.
    original: Option<String>,
}

impl Address {
    pub fn new(written: &str) -> Result<Self, String> {
        let shown = without_secrets(written).ok_or(UNKNOWN)?;
        let original = (shown != written).then(|| written.to_owned());
        Ok(Address { shown, original })
    }

    pub fn as_str(&self) -> &str {
        &self.shown
    }

    pub fn original(&self) -> Option<&str> {
        self.original.as_deref()
    }

    /// Without its port. There is none for a path.
    pub fn host(&self) -> Option<&str> {
        let host = URL.captures(&self.shown).and_then(|url| url.get(4)).map(|host| host.as_str());
        let host = host.or_else(|| {
            let address = GIT_OVER_SSH.is_match(&self.shown).then_some(self.shown.as_str())?;
            address.strip_prefix("git@")?.split(':').next()
        });
        let host = host.map(|host| host.rsplit_once(':').map_or(host, |(host, _)| host));
        host.filter(|_| self.shown != LOCAL)
    }

    /// What follows the host.
    pub fn path(&self) -> Option<&str> {
        let of_url = URL.captures(&self.shown).map(|url| url.get(5));
        let path = of_url.unwrap_or_else(|| GIT_OVER_SSH.captures(&self.shown).and_then(|address| address.get(1)));
        path.map(|path| path.as_str().trim_matches('/')).filter(|path| !path.is_empty())
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.shown)
    }
}

pub fn is_like_one(text: &str) -> bool {
    LIKE_AN_ADDRESS.is_match(&NOT_ADDRESSES.replace_all(text, ""))
}

pub fn is_machine_path(text: &str) -> bool {
    MACHINE_PATH.is_match(text)
}

/// Whether a text that should have neither is an address or a path of a machine.
pub fn is_private(text: &str) -> bool {
    is_like_one(text) || is_machine_path(text)
}

/// A name as it can be written: the last part of it, when it is a path of a machine. There may be none.
pub fn name(written: &str) -> Option<&str> {
    let Some(start) = MACHINE_PATH.find(written) else { return Some(written) };
    written[start.end()..].rsplit(['/', '\\']).find(|part| !part.is_empty())
}

/// A version as it can be written, since a manifest can have an address in its place. It keeps the commit, which is then
/// the version.
pub fn version(written: &str) -> Result<String, String> {
    if !is_like_one(written) {
        return Ok(written.to_owned());
    }
    let commit = COMMIT.find(written).map(|commit| commit.as_str()).unwrap_or_default();
    Ok(format!("{}{commit}", Address::new(written)?))
}

/// The value of a purl's qualifier as it can be written. One that is an address, by its key or by its form, is cleaned.
pub fn qualifier(key: &str, value: &str) -> Result<String, String> {
    match key {
        "vcs_url" => git(value),
        _ if key.ends_with("_url") || is_like_one(value) || ABSOLUTE_PATH.is_match(value) => {
            Ok(Address::new(value)?.to_string())
        }
        _ => Ok(value.to_owned()),
    }
}

/// `git+<address>@<commit>#<directory>`, as the purl of a package from git has it.
fn git(written: &str) -> Result<String, String> {
    let (prefix, rest) = written.strip_prefix("git+").map_or(("", written), |rest| ("git+", rest));
    let (place, directory) = rest.split_once('#').map_or((rest, None), |(place, directory)| (place, Some(directory)));
    let has_commit = |start: &str| start == LOCAL || GIT_OVER_SSH.is_match(start);
    let shown = match place.rsplit_once('@') {
        Some((start, commit)) if has_commit(start) && !commit.contains(['/', ':', '?']) => place.to_owned(),
        _ => Address::new(place)?.to_string(),
    };
    let directory = directory.filter(|directory| RELATIVE_PATH.is_match(directory));
    Ok(format!("{prefix}{shown}{}", directory.map(|directory| format!("#{directory}")).unwrap_or_default()))
}

/// The key of a package in a message. An address in it is not said, only the name before it.
pub fn key(written: &str) -> &str {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(@?[^@:/\s]+(?:/[^@:/\s]+)?)@(?:git\+|https?:|ssh:|git:|file:)"));
    if is_like_one(written) {
        NAME.captures(written).and_then(|key| key.get(1)).map_or("(an address)", |name| name.as_str())
    } else {
        written
    }
}

/// A message that may have been made by someone else. If it has an address, it is not said at all.
pub fn message(written: String) -> String {
    if written.split_whitespace().any(is_like_one) || is_like_one(&written.replace(": ", " ")) {
        "it cannot be read, and the reason has an address, which is not written here since it may have a secret"
            .to_owned()
    } else {
        written
    }
}

fn without_secrets(written: &str) -> Option<String> {
    if ABSOLUTE_PATH.is_match(written) {
        return Some(LOCAL.to_owned());
    }
    if GIT_OVER_SSH.is_match(written) || RELATIVE_PATH.is_match(written) {
        return Some(written.to_owned());
    }
    let url = URL.captures(written)?;
    let (scheme, protocol, host) = (&url[1], &url[2], &url[4]);
    let path = url.get(5).map_or("", |path| path.as_str());
    // The start of a password can look like a port, with the real host after it.
    let is_local = host.to_ascii_lowercase().starts_with("localhost:");
    let may_be_a_user = host.contains(':') && !host.contains(['.', '[']) && !is_local;
    let after_host = &written[url.get(4)?.end()..];
    let has_another = path.split_once("://").is_some_and(|(_, inner)| inner.contains('@'));
    if (may_be_a_user && after_host.contains('@')) || has_another {
        return None;
    }
    let is_git = url.get(3).is_some_and(|user| user.as_str().split(':').next() == Some("git"));
    let user = if is_git && !protocol.to_ascii_lowercase().starts_with("http") { "git@" } else { "" };
    Some(format!("{scheme}{user}{host}{path}"))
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
            ("git+ssh://secret@a.example/b", "git+ssh://a.example/b"),
            ("git@a.example:b/c.git", "git@a.example:b/c.git"),
            ("https://a.example/b@1.0.0/c", "https://a.example/b@1.0.0/c"),
            ("http://localhost:80/b@1.0.0/c", "http://localhost:80/b@1.0.0/c"),
            ("http://[::1]:80/b", "http://[::1]:80/b"),
            ("file:///home/secret/a", LOCAL),
            ("file:/home/secret/a", LOCAL),
            ("git+file:///home/secret/a#0123abc", LOCAL),
            ("/home/secret/a", LOCAL),
            ("file:C:\\Users\\secret", LOCAL),
            ("file:../a", "file:../a"),
            ("../@a/b c", "../@a/b c"),
            ("registry.example", "registry.example"),
            ("registry.example:8443", "registry.example:8443"),
            ("localhost:5000/a/b", "localhost:5000/a/b"),
        ] {
            let address = Address::new(written).unwrap();
            assert_eq!(address.as_str(), shown);
            assert_eq!(address.original().is_some(), written != shown);
        }
    }

    #[test]
    fn an_address_of_an_unknown_form_is_an_error_that_does_not_say_it() {
        for written in [
            "https://user:s3/cret@a.example/m.ts",
            "https://user:s3#cret@a.example/m.ts",
            "https://user:s3?cret@a.example/m.ts",
            "https://user:12/cret@a.example/m.ts",
            "https://user:12#cret@a.example/m.ts",
            "https://user:s3 cret@a.example/m.ts",
            "https:/user:cret@a.example/m.ts",
            "https:user:cret@a.example/m.ts",
            "user:cret@a.example/m.ts",
            "cret@a.example/m.ts",
            "cret@a.example:m.ts",
            "https://proxy.example/https://user:cret@a.example/m.ts",
            "user:12/cret@a.example",
            "",
        ] {
            assert_eq!(Address::new(written).unwrap_err(), UNKNOWN, "{written}");
        }
    }

    #[test]
    fn a_version_is_only_changed_when_it_is_an_address() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for version in ["1.2.3", "lts/*", "1.2.3-slim@sha256:ab", "a:1.2.3@sha256:ab", "npm:a@1.2.3", "a:b:1.2.3", ""] {
            assert_eq!(super::version(version).unwrap(), version);
        }
        let written = format!("git+https://user:secret@a.example/b#{commit}");
        assert_eq!(super::version(&written).unwrap(), format!("git+https://a.example/b#{commit}"));
        assert_eq!(super::version("https://a.example/b?token=secret#secret").unwrap(), "https://a.example/b");
        assert!(super::version("https://user:s3/cret@a.example").is_err());
    }

    #[test]
    fn a_path_of_a_machine_is_known_and_its_last_part_is_its_name() {
        for (path, last) in [
            ("/usr/local/bin/jq", Some("jq")),
            ("/usr/local/bin/", Some("bin")),
            ("~/jq", Some("jq")),
            ("~someone/bin/jq", Some("jq")),
            ("C:\\Users\\someone\\jq.exe", Some("jq.exe")),
            ("c:/jq.exe", Some("jq.exe")),
            ("\\\\server\\share\\jq", Some("jq")),
            ("file:///home/someone/jq", Some("jq")),
            ("/", None),
            ("~/", None),
            ("C:\\", None),
        ] {
            assert_eq!((is_private(path), name(path)), (true, last), "{path}");
        }
        for text in ["jq", "@a/b", "a/b", "~1.2", "1.2.3", "a:b", "org.a:b", "sha256:ab", "c:d"] {
            assert_eq!((is_private(text), name(text)), (false, Some(text)));
        }
    }

    #[test]
    fn a_qualifier_has_nothing_private_and_what_sbomer_writes_stays() {
        for (key, written, shown) in [
            ("arch", "x86_64", "x86_64"),
            ("checksum", "sha256:ab", "sha256:ab"),
            ("repository_url", "docker.io/library/node", "docker.io/library/node"),
            ("repository_url", "https://user:key9@a.example/b?c=key9", "https://a.example/b"),
            ("download_url", "file://.", "file://."),
            ("download_url", "file:../a", "file:../a"),
            ("other", "https://user:key9@a.example", "https://a.example"),
            ("file_name", "/home/key9/a", LOCAL),
            ("vcs_url", "git+https://a.example/b@0123#c/d", "git+https://a.example/b@0123#c/d"),
            ("vcs_url", "git+https://user:key9@a.example/b?c=key9@0123#d=key9:", "git+https://a.example/b"),
            ("vcs_url", "git+https://key9@a.example", "git+https://a.example"),
            ("vcs_url", "git+git@a.example:b/c@0123", "git+git@a.example:b/c@0123"),
            ("vcs_url", "git+file://.@0123", "git+file://.@0123"),
        ] {
            assert_eq!(qualifier(key, written).as_deref(), Ok(shown));
        }
        for written in ["git+https://user:12/key9@a.example", "git+user:key9@a.example:b@0123"] {
            assert!(!qualifier("vcs_url", written).unwrap_err().contains("key9"), "{written}");
        }
    }

    #[test]
    fn a_message_says_no_address() {
        assert_eq!(key("@a/b@1.0.0"), "@a/b@1.0.0");
        assert_eq!(key("a@npm:b@1.0.0"), "a@npm:b@1.0.0");
        assert_eq!(key("@a/b@git+https://user:secret@h.example/i"), "@a/b");
        assert_eq!(key("secret@h.example:i"), "(an address)");
        let plain = "`jsr:@a/b@1` is asked for: line 3: missing field `version`";
        assert_eq!(message(plain.to_owned()), plain);
        for secret in ["bad \"https://u:key9@h\"", "bad `u:s3 key9@h`", "bad https:/key9"] {
            assert!(!message(secret.to_owned()).contains("key9"), "{secret}");
        }
    }
}
