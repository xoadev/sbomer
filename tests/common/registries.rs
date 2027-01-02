//! The registries that `upgrade` asks, in this machine: a `curl` that takes every address to a server of the test, with
//! the options it is given.

use super::text;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// A version, and how many days ago it was published, if its registry says it.
pub type Release<'text> = (&'text str, Option<i64>);

/// With what it needs, each with its range.
pub type Package<'text> = (Release<'text>, &'text [(&'text str, &'text str)]);

/// By address, each with the line of its status, and its headers, and its body.
type Answers = HashMap<String, (String, Vec<u8>)>;

pub struct Registries {
    answers: Arc<Mutex<Answers>>,
    asked: Arc<Mutex<Vec<String>>>,
    bin: TempDir,
    /// The address of the server, which has each registry in a folder.
    here: String,
}

impl Registries {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let here = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let answers = Arc::default();
        let asked = Arc::default();
        let registries = Registries { answers, asked, bin: tempfile::tempdir().unwrap(), here: here.clone() };
        let (answers, asked) = (Arc::clone(&registries.answers), Arc::clone(&registries.asked));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                answer(stream.unwrap(), &answers, &asked);
            }
        });
        let rewritten = format!(
            "for argument; do\n  shift\n  case $argument in\n    https://*) argument={here}/${{argument#https://}} ;;\n    \
             =https) argument==http ;;\n  esac\n  set -- \"$@\" \"$argument\"\ndone\n"
        );
        registries.tool("curl", &format!("{rewritten}exec {} \"$@\"\n", real("curl")));
        let pnpm = real("pnpm");
        registries.tool("pnpm", &format!("exec {pnpm} \"$@\" --registry={here}/registry.npmjs.org/\n"));
        let index = format!("source.test.registry=\"sparse+{here}/index.crates.io/\"");
        let source = format!("--config 'source.crates-io.replace-with=\"test\"' --config '{index}'");
        registries.tool("cargo", &format!("exec {} {source} \"$@\"\n", real("cargo")));
        registries.has("index.crates.io/config.json", &json!({ "dl": "http://127.0.0.1:1/" }));
        registries
    }

    /// Puts a tool before the one of the machine, as a script of the shell.
    pub fn tool(&self, name: &str, script: &str) {
        let tool = self.bin.path().join(name);
        std::fs::write(&tool, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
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

    /// A package of npm that pnpm can read too: each version with what it needs. What starts with `peer:` is asked of who
    /// uses it.
    pub fn npm_package(&self, name: &str, releases: &[Package]) {
        let version = |((version, _), needs): &Package| {
            let peers = needs.iter().filter_map(|(name, range)| Some((name.strip_prefix("peer:")?, *range)));
            let peers: HashMap<_, _> = peers.collect();
            let needs = needs.iter().filter(|(name, _)| !name.starts_with("peer:"));
            let needs: HashMap<_, _> = needs.copied().collect();
            let tarball = format!("{}/registry.npmjs.org/{name}/-/{name}-{version}.tgz", self.here);
            let dist = json!({ "tarball": tarball, "integrity": "sha512-AQI=" });
            let document = json!({ "name": name, "version": version, "dependencies": needs, "peerDependencies": peers, "dist": dist });
            ((*version).to_owned(), document)
        };
        let versions: HashMap<_, _> = releases.iter().map(version).collect();
        let times = releases.iter().filter_map(|((version, days), _)| Some((*version, date(*days)?)));
        let times: HashMap<_, _> = times.collect();
        let latest = releases.last().unwrap().0.0;
        let document = json!({ "name": name, "dist-tags": { "latest": latest }, "versions": versions, "time": times });
        self.has(&format!("registry.npmjs.org/{name}"), &document);
    }

    /// A package of crates.io that Cargo can read too.
    pub fn crates_io(&self, name: &str, releases: &[Package]) {
        let line = |((version, days), needs): &Package| {
            let need = |(name, range): &(&str, &str)| {
                json!({ "name": name, "req": range, "features": [], "optional": false, "default_features": true,
                        "target": null, "kind": "normal" })
            };
            let needs: Vec<_> = needs.iter().map(need).collect();
            let line = json!({ "name": name, "vers": version, "deps": needs, "cksum": "0".repeat(64), "features": {},
                               "yanked": false, "pubtime": date(*days) });
            format!("{line}\n")
        };
        let folder =
            if name.len() == 3 { format!("3/{}", &name[..1]) } else { format!("{}/{}", &name[..2], &name[2..4]) };
        let lines: String = releases.iter().map(line).collect();
        self.answers(&format!("index.crates.io/{folder}/{name}"), "200 OK", lines);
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

    /// Where it has a tool of its own.
    pub fn path(&self, tool: &str) -> Option<PathBuf> {
        Some(self.bin.path().join(tool)).filter(|path| path.exists())
    }

    pub fn search_path(&self) -> String {
        format!("{}:{}", self.bin.path().display(), std::env::var("PATH").unwrap())
    }

    /// Runs a tool in a folder, as somebody would after sbomer.
    pub fn run(&self, folder: &Path, tool: &str, arguments: &[&str]) -> Output {
        let mut tool = Command::new(self.bin.path().join(tool));
        tool.env("PATH", self.search_path()).env("CI", "1").env("NO_PROXY", "*");
        // pnpm does not tell two ports of a registry apart in its cache, and corepack keeps its versions in the same place.
        let corepack = || PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/node/corepack").into();
        tool.env("COREPACK_HOME", std::env::var_os("COREPACK_HOME").unwrap_or_else(corepack));
        tool.env("XDG_CACHE_HOME", self.bin.path().join("cache"));
        tool.env("CARGO_HOME", self.bin.path().join("home")).current_dir(folder).args(arguments).output().unwrap()
    }

    /// Runs sbomer with these registries and no others.
    pub fn sbomer(&self, command: &str, root: &Path, arguments: &[&str]) -> Output {
        let mut sbomer = Command::new(env!("CARGO_BIN_EXE_sbomer"));
        sbomer.env("PATH", self.search_path()).env("NO_PROXY", "*");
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
    let now = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    Some((now - Duration::days(days?)).format(&Rfc3339).unwrap())
}

pub fn digest(tag: &str) -> String {
    let hex: String = tag.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex:0<64}")
}

/// Where the machine has a tool.
pub fn real(tool: &str) -> String {
    let found = Command::new("sh").args(["-c", &format!("command -v {tool}")]).output().unwrap();
    assert!(found.status.success(), "these tests need {tool}");
    text(&found.stdout).trim().to_owned()
}
