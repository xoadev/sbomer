//! `sdkDependencies.txt`, which the Android Gradle plugin writes when it builds an app: the libraries of its runtime
//! classpath, in the text form of a protocol buffer. It has no version of its format, so a field that is not known is an
//! error. A field whose value is 0 is not written.

use crate::address::Address;
use crate::package::{Hash, Identity, Kind, Origin, Package, Packages, Relations};
use crate::reference::line_at;
use regex::bytes::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Of Maven Central and of Google, as Gradle's `mavenCentral()` and `google()` write them and as they are known.
const PUBLIC_REPOSITORIES: [&str; 4] = [
    "https://repo.maven.apache.org/maven2",
    "https://repo1.maven.org/maven2",
    "https://dl.google.com/dl/android/maven2",
    "https://maven.google.com",
];

/// Far more than any real file has. A message inside another one is freed by recursion, which a hostile file could use up.
const MAX_DEPTH: usize = 16;

pub fn read(text: &str, packages: &mut Packages) -> Result<(), String> {
    let file = Message::parse(text)?;
    file.knows(&["library", "library_dependencies", "module_dependencies", "repositories"])?;
    let mut repositories = Vec::new();
    for repository in file.messages("repositories")? {
        repository.knows(&["maven_repo", "ivy_repo"])?;
        let kinds = [repository.message("maven_repo")?, repository.message("ivy_repo")?];
        repositories.push(kinds.into_iter().flatten().next().map(|kind| kind.text("url")).transpose()?.flatten());
    }
    let mut libraries = Vec::new();
    for (index, library) in file.messages("library")?.into_iter().enumerate() {
        libraries.push(read_library(library, &repositories).map_err(|error| format!("library {index}: {error}"))?);
    }
    let purls: Vec<_> = libraries.iter().map(|library| library.purl.clone()).collect();
    let purl = |index: usize| purls.get(index).cloned().ok_or_else(|| format!("there is no library {index}"));
    for dependencies in file.messages("library_dependencies")? {
        dependencies.knows(&["library_index", "library_dep_index"])?;
        let index = dependencies.numbers("library_index")?.first().copied().unwrap_or(0);
        let needs = dependencies.numbers("library_dep_index")?.into_iter().map(purl);
        let library = libraries.get_mut(index).ok_or_else(|| format!("there is no library {index}"))?;
        library.needs.extend(needs.collect::<Result<Vec<_>, _>>()?);
    }
    for module in file.messages("module_dependencies")? {
        module.knows(&["module_name", "dependency_index"])?;
        for index in module.numbers("dependency_index")? {
            libraries.get_mut(index).ok_or_else(|| format!("there is no library {index}"))?.direct = true;
        }
    }
    libraries.into_iter().try_for_each(|library| packages.add(library))
}

fn read_library(library: &Message, repositories: &[Option<String>]) -> Result<Package, String> {
    library.knows(&["maven_library", "digests", "repo_index"])?;
    let mut hashes = BTreeSet::new();
    if let Some(digests) = library.message("digests")? {
        digests.knows(&["sha256"])?;
        let digest = digests.bytes("sha256")?.unwrap_or_default();
        if digest.len() != 32 {
            return Err(format!("its SHA-256 has {} bytes, and not 32", digest.len()));
        }
        hashes.insert(Hash::sha256(&digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()));
    }
    let Some(maven) = library.message("maven_library")? else {
        if hashes.is_empty() {
            return Err("it has neither coordinates nor a hash".to_owned());
        }
        // Its path is not said, so its hash is all that tells it from another one.
        let origin = Origin::Download(Address::new("/")?);
        let identity = Identity::new("generic", "local-library", None, &origin, &hashes)?;
        return Ok(Package { hashes, ..Package::new(identity, Kind::Library, "local-library", None) });
    };
    maven.knows(&["groupId", "artifactId", "version"])?;
    let coordinate = |field: &str| maven.text(field)?.ok_or_else(|| format!("it has no `{field}`"));
    let (group, artifact, version) = (coordinate("groupId")?, coordinate("artifactId")?, coordinate("version")?);
    let repository = library.message("repo_index")?.map(|index| {
        index.knows(&["value"])?;
        let index = index.numbers("value")?.first().copied().unwrap_or(0);
        repositories.get(index).cloned().ok_or_else(|| format!("there is no repository {index}"))
    });
    let origin = match repository.transpose()?.flatten().map(|url| Address::new(&url)).transpose()? {
        Some(address) if !PUBLIC_REPOSITORIES.contains(&address.as_str().trim_end_matches('/')) => {
            Origin::Registry(address)
        }
        _ => Origin::Usual,
    };
    let identity = Identity::new("maven", &format!("{group}/{artifact}"), Some(&version), &origin, &hashes)?;
    let package = Package::new(identity, Kind::Library, &format!("{group}:{artifact}"), Some(&version));
    Ok(Package { hashes, relations: Relations::Complete, ..package })
}

/// A message of the text form: its fields, in order, which can be repeated.
#[derive(Default)]
struct Message(Vec<(String, Value)>);

enum Value {
    Message(Message),
    Bytes(Vec<u8>),
    Number(usize),
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:(?P<space>\s+|\#[^\n]*)|(?P<name>[A-Za-z_]\w*)|(?P<number>\d+)|(?P<text>"(?:[^"\\\n]|\\[^\n])*")|(?P<sign>[{}:]))"#)
        .expect("a fixed expression")
});

impl Message {
    fn parse(text: &str) -> Result<Self, String> {
        let mut open = vec![(String::new(), Message::default())];
        let mut field: Option<String> = None;
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            let start = text.len() - rest.len();
            // Counted only for an error: a file can have many thousand tokens.
            let unknown = || format!("sbomer does not know the format of its line {}", line_at(text, start));
            let token = TOKEN.captures(rest).ok_or_else(unknown)?;
            rest = &rest[token[0].len()..];
            let mut value = None;
            if let Some(name) = token.name("name") {
                let name = String::from_utf8_lossy(name.as_bytes()).into_owned();
                if field.replace(name).is_some() {
                    return Err(unknown());
                }
            } else if let Some(number) = token.name("number") {
                let number = String::from_utf8_lossy(number.as_bytes()).parse().map_err(|_| unknown())?;
                value = Some((field.take().ok_or_else(unknown)?, Value::Number(number)));
            } else if let Some(text) = token.name("text") {
                let bytes = unescaped(&text.as_bytes()[1..text.len() - 1]).ok_or_else(unknown)?;
                value = Some((field.take().ok_or_else(unknown)?, Value::Bytes(bytes)));
            } else if let Some(sign) = token.name("sign") {
                match sign.as_bytes() {
                    b"{" if open.len() <= MAX_DEPTH => {
                        open.push((field.take().ok_or_else(unknown)?, Message::default()))
                    }
                    b"}" if field.is_none() && open.len() > 1 => {
                        value = open.pop().map(|(name, message)| (name, Value::Message(message)));
                    }
                    b":" if field.is_some() => {}
                    _ => return Err(unknown()),
                }
            }
            if let (Some(value), Some((_, message))) = (value, open.last_mut()) {
                message.0.push(value);
            }
        }
        match (open.pop(), open.is_empty(), field) {
            (Some((_, message)), true, None) => Ok(message),
            _ => Err("it is cut short".to_owned()),
        }
    }

    fn knows(&self, fields: &[&str]) -> Result<(), String> {
        match self.0.iter().find(|(name, _)| !fields.contains(&name.as_str())) {
            Some((name, _)) => Err(format!("sbomer does not know the field `{name}`")),
            None => Ok(()),
        }
    }

    fn fields<'this, Found>(
        &'this self,
        name: &str,
        of_its_type: impl Fn(&'this Value) -> Option<Found>,
    ) -> Result<Vec<Found>, String> {
        let values = self.0.iter().filter(|(field, _)| field == name).map(|(_, value)| of_its_type(value));
        values.map(|value| value.ok_or_else(|| format!("sbomer does not know that form of `{name}`"))).collect()
    }

    fn messages(&self, name: &str) -> Result<Vec<&Message>, String> {
        self.fields(name, |value| if let Value::Message(message) = value { Some(message) } else { None })
    }

    fn message(&self, name: &str) -> Result<Option<&Message>, String> {
        Ok(self.messages(name)?.pop())
    }

    fn numbers(&self, name: &str) -> Result<Vec<usize>, String> {
        self.fields(name, |value| if let Value::Number(number) = value { Some(*number) } else { None })
    }

    fn bytes(&self, name: &str) -> Result<Option<&[u8]>, String> {
        let bytes =
            self.fields(name, |value| if let Value::Bytes(bytes) = value { Some(bytes.as_slice()) } else { None });
        Ok(bytes?.pop())
    }

    fn text(&self, name: &str) -> Result<Option<String>, String> {
        let text = self.bytes(name)?.map(|bytes| String::from_utf8(bytes.to_vec()));
        text.transpose().map_err(|_| format!("`{name}` is not text"))
    }
}

/// The bytes of a string: `\234` in octal, `\x9c`, and C's letters.
fn unescaped(written: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut rest = written;
    while let [first, after @ ..] = rest {
        rest = after;
        if *first != b'\\' {
            bytes.push(*first);
            continue;
        }
        let (escape, after) = rest.split_first()?;
        let (digits, base) = match escape {
            b'0'..=b'7' => (rest.iter().take(3).take_while(|digit| matches!(digit, b'0'..=b'7')).count(), 8),
            b'x' | b'X' => (after.iter().take(2).take_while(|digit| digit.is_ascii_hexdigit()).count(), 16),
            _ => (0, 0),
        };
        if base != 0 {
            let number = if base == 8 { rest } else { after };
            bytes.push(u8::from_str_radix(std::str::from_utf8(&number[..digits]).ok()?, base).ok()?);
            rest = &number[digits..];
            continue;
        }
        bytes.push(match escape {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'\\' | b'\'' | b'"' | b'?' => *escape,
            _ => return None,
        });
        rest = after;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the plugin writes it: the first library, repository and value of an index have no number.
    const FILE: &str = r#"# List of SDK dependencies of this app
library {
  maven_library {
    groupId: "example.first"
    artifactId: "first"
    version: "1.0.0"
  }
  digests {
    sha256: "\001\"{\\\n\xffa8ABCDEFGHIJKLMNOPQRSTUVWX"
  }
  repo_index {
  }
}
library {
  maven_library {
    groupId: "example.second"
    artifactId: "second"
    version: "2.0.0"
  }
  repo_index {
    value: 1
  }
}
library {
  maven_library {
    groupId: "example.first"
    artifactId: "third"
    version: "3.0.0"
  }
}
library {
  digests {
    sha256: "\0020123456789012345678901234567890"
  }
}
library_dependencies {
  library_dep_index: 1
  library_dep_index: 2
}
library_dependencies {
  library_index: 2
  library_dep_index: 0
}
module_dependencies {
  module_name: "base"
  dependency_index: 0
  dependency_index: 3
}
repositories {
  maven_repo {
    url: "https://repo.maven.apache.org/maven2/"
  }
}
repositories {
  maven_repo {
    url: "https://user:key9@maven.example/releases?token=key9"
  }
}
"#;

    fn read(text: &str) -> Result<Packages, String> {
        Packages::read_by(super::read, text)
    }

    #[test]
    fn every_library_is_read_with_the_first_and_the_local_ones() {
        let packages = read(FILE).unwrap();
        let read: Vec<_> = packages
            .iter()
            .map(|package| {
                let hashes: Vec<_> = package.hashes.iter().map(|hash| hash.hex.as_str()).collect();
                let needs: Vec<_> = package.needs.iter().map(String::as_str).collect();
                (package.purl.as_str(), package.direct, package.relations, hashes, needs)
            })
            .collect();
        let (first, third) = ("pkg:maven/example.first/first@1.0.0", "pkg:maven/example.first/third@3.0.0");
        let second = "pkg:maven/example.second/second@2.0.0?repository_url=https:%2F%2Fmaven.example%2Freleases";
        assert_eq!(
            read,
            [
                (
                    "pkg:generic/local-library?checksum=sha256:0230313233343536373839303132333435363738393031323334353637383930&download_url=file:%2F%2F.",
                    true,
                    Relations::Unknown,
                    vec!["0230313233343536373839303132333435363738393031323334353637383930"],
                    vec![]
                ),
                (
                    first,
                    true,
                    Relations::Complete,
                    vec!["01227b5c0aff61384142434445464748494a4b4c4d4e4f505152535455565758"],
                    vec![third, second]
                ),
                (third, false, Relations::Complete, vec![], vec![first]),
                (second, false, Relations::Complete, vec![], vec![]),
            ]
        );
    }

    #[test]
    fn what_is_not_known_is_an_error() {
        for (from, to, reason) in [
            ("module_name", "feature_name", "sbomer does not know the field `feature_name`"),
            ("version: \"3.0.0\"", "version: 3", "library 2: sbomer does not know that form of `version`"),
            ("    version: \"3.0.0\"\n", "", "library 2: it has no `version`"),
            ("dependency_index: 3", "dependency_index: 4", "there is no library 4"),
            ("value: 1", "value: 2", "library 1: there is no repository 2"),
            ("dependency_index: 3", "dependency_index: -3", "line 47"),
            ("\\0020", "\\002", "library 3: its SHA-256 has 31 bytes, and not 32"),
            ("\\002", "\\q", "line 33"),
            ("\\002", "\\777", "line 33"),
            ("  }\n}\n", "  }\n", "it is cut short"),
            ("library {", &"library {".repeat(200_000), "sbomer does not know the format of its line 2"),
        ] {
            let changed = FILE.replacen(from, to, 1);
            assert_ne!(changed, FILE);
            let error = read(&changed).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn every_escape_of_a_string_is_its_byte() {
        let written = br#"a\a\b\t\n\v\f\r\\\'\"\?\0\12\377\x9\xfF"#;
        let bytes = [b'a', 7, 8, 9, 10, 11, 12, 13, b'\\', b'\'', b'"', b'?', 0, 10, 255, 9, 255];
        assert_eq!(unescaped(written).as_deref(), Some(&bytes[..]));
        for wrong in [&br"\"[..], br"\x", br"\q", br"\400"] {
            assert_eq!(unescaped(wrong), None);
        }
    }

    #[test]
    fn a_library_of_which_nothing_is_known_is_an_error() {
        assert_eq!(read("library { }").err().as_deref(), Some("library 0: it has neither coordinates nor a hash"));
        let two_names = "library library { }";
        assert_eq!(read(two_names).err().as_deref(), Some("sbomer does not know the format of its line 1"));
    }

    #[test]
    fn a_large_file_does_not_take_long() {
        let library = "library { maven_library { groupId: \"a\" artifactId: \"b\" version: \"1.0.0\" } }\n";
        let started = std::time::Instant::now();
        assert_eq!(read(&library.repeat(20_000)).unwrap().iter().count(), 1);
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }
}
