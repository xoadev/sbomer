//! The registries that `upgrade` asks, in this machine: a `curl` that takes every address to a server of the test, with
//! the options it is given.

use super::text;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// A version, and how many days ago it was published, if its registry says it.
pub type Release<'text> = (&'text str, Option<i64>);

/// By address, each with the line of its status, and its headers, and its body.
type Answers = HashMap<String, (String, Vec<u8>)>;

pub struct Registries {
    answers: Arc<Mutex<Answers>>,
    asked: Arc<Mutex<Vec<String>>>,
    bin: TempDir,
}

impl Registries {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answers = Arc::default();
        let asked = Arc::default();
        let registries = Registries { answers, asked, bin: tempfile::tempdir().unwrap() };
        let (answers, asked) = (Arc::clone(&registries.answers), Arc::clone(&registries.asked));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                answer(stream.unwrap(), &answers, &asked);
            }
        });
        let found = Command::new("sh").args(["-c", "command -v curl"]).output().unwrap();
        let curl = registries.bin.path().join("curl");
        let script = format!(
            "#!/bin/sh\nfor argument; do\n  shift\n  case $argument in\n    https://*) \
             argument=http://127.0.0.1:{port}/${{argument#https://}} ;;\n    =https) argument==http ;;\n  esac\n  \
             set -- \"$@\" \"$argument\"\ndone\nexec {} \"$@\"\n",
            text(&found.stdout).trim()
        );
        std::fs::write(&curl, script).unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        registries
    }

    pub fn answers(&self, address: &str, status: &str, body: impl Into<Vec<u8>>) {
        self.answers.lock().unwrap().insert(address.to_owned(), (status.to_owned(), body.into()));
    }

    /// Runs a command of the shell each time that a registry is asked.
    pub fn when_asked(&self, command: &str) {
        let curl = self.bin.path().join("curl");
        let script = std::fs::read_to_string(&curl).unwrap();
        std::fs::write(&curl, script.replacen('\n', &format!("\n{command}\n"), 1)).unwrap();
    }

    fn has(&self, address: &str, body: &Value) {
        self.answers(address, "200 OK", body.to_string());
    }

    pub fn npm(&self, package: &str, latest: &str, releases: &[Release]) {
        let versions: HashMap<_, _> = releases.iter().map(|(version, _)| (*version, json!({}))).collect();
        let times: HashMap<_, _> =
            releases.iter().filter_map(|(version, days)| Some((*version, date(*days)?))).collect();
        let document = json!({ "dist-tags": { "latest": latest }, "versions": versions, "time": times });
        self.has(&format!("registry.npmjs.org/{package}"), &document);
    }

    pub fn cargo(&self, place: &str, releases: &[Release]) {
        let line = |(version, days): &Release| {
            format!("{}\n", json!({ "vers": version, "yanked": false, "pubtime": date(*days) }))
        };
        self.answers(&format!("index.crates.io/{place}"), "200 OK", releases.iter().map(line).collect::<String>());
    }

    pub fn pypi(&self, package: &str, releases: &[Release]) {
        let files = |days: &Option<i64>| {
            let file = |date| json!({ "upload_time_iso_8601": date, "yanked": false });
            Vec::from_iter(date(*days).map(file))
        };
        let releases: HashMap<_, _> = releases.iter().map(|(version, days)| (*version, files(days))).collect();
        self.has(&format!("pypi.org/pypi/{package}/json"), &json!({ "releases": releases }));
    }

    pub fn github(&self, repository: &str, releases: &[Release]) {
        let release = |(tag, days): &Release| json!({ "tag_name": tag, "draft": false, "prerelease": false, "published_at": date(*days) });
        let releases: Vec<_> = releases.iter().map(release).collect();
        self.has(&format!("api.github.com/repos/{repository}/releases?per_page=100"), &json!(releases));
    }

    /// Each release with its channel.
    pub fn flutter(&self, releases: &[(&str, Release)]) {
        let release = |(channel, (version, days)): &(&str, Release)| json!({ "channel": channel, "version": version, "release_date": date(*days).unwrap_or_default() });
        let releases: Vec<_> = releases.iter().map(release).collect();
        let address = "storage.googleapis.com/flutter_infra_release/releases/releases_linux.json";
        self.has(address, &json!({ "releases": releases }));
    }

    /// Each tag has the digest that `digest` gives.
    pub fn docker(&self, repository: &str, tags: &[Release]) {
        let access = format!("auth.docker.io/token?service=registry.docker.io&scope=repository:{repository}:pull");
        self.has(&access, &json!({ "token": "anybody.s-token" }));
        let names: Vec<_> = tags.iter().map(|(tag, _)| tag).collect();
        self.has(&format!("registry-1.docker.io/v2/{repository}/tags/list"), &json!({ "tags": names }));
        for (tag, days) in tags {
            let pushed = json!({ "digest": digest(tag), "tag_last_pushed": date(*days) });
            self.has(&format!("hub.docker.com/v2/repositories/{repository}/tags/{tag}"), &pushed);
        }
    }

    /// The addresses that it has been asked for, without their scheme.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// Runs sbomer with these registries and no others.
    pub fn sbomer(&self, command: &str, root: &Path, arguments: &[&str]) -> Output {
        let path = format!("{}:{}", self.bin.path().display(), std::env::var("PATH").unwrap());
        let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
        sbomer.env("PATH", path).env("NO_PROXY", "*");
        sbomer.arg(command).args(arguments).arg("--root").arg(root).output().unwrap()
    }
}

fn answer(mut stream: TcpStream, answers: &Mutex<Answers>, asked: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();
    let mut header = String::new();
    while reader.read_line(&mut header).unwrap() > 2 {
        header.clear();
    }
    let address = request.split(' ').nth(1).unwrap().trim_start_matches('/').to_owned();
    let answer = answers.lock().unwrap().get(&address).cloned();
    asked.lock().unwrap().push(address);
    let (status, body) = answer.unwrap_or_else(|| ("404 Not Found".to_owned(), Vec::new()));
    let length = body.len();
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").unwrap();
    // Nobody listens any more when it is too long.
    let _ = stream.write_all(&body);
}

fn date(days: Option<i64>) -> Option<String> {
    Some((OffsetDateTime::now_utc() - Duration::days(days?)).format(&Rfc3339).unwrap())
}

pub fn digest(tag: &str) -> String {
    let hex: String = tag.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex:0<64}")
}
