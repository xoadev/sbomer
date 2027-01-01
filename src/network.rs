//! The only way out to the network: `curl`, which only `upgrade` runs.

use crate::address;
use std::collections::HashMap;
use std::io::{ErrorKind, Read};
use std::process::{Command, Stdio};

const MOST_REDIRECTS: usize = 3;
/// Once decompressed: `curl` has a limit of its own, of what it downloads.
const LONGEST_ANSWER: u64 = 64 << 20;
/// Between the body and what `curl` says of the answer, which has no line break.
const AFTER_BODY: &str = "\n%{http_code} %{redirect_url} %header{link}";

/// With `-q` first, which leaves out the configuration of whoever runs it, and with no redirect followed.
const OPTIONS: [&str; 11] = [
    "-q",
    "--silent",
    "--show-error",
    "--globoff",
    "--proto",
    "=https",
    "--connect-timeout",
    "10",
    "--max-time",
    "60",
    "--compressed",
];

/// What is asked for twice is only fetched once.
#[derive(Default)]
pub struct Network {
    answers: HashMap<String, Result<Answer, String>>,
}

#[derive(Clone)]
pub struct Answer {
    pub body: String,
    /// What says that there are more pages, as the registry writes it.
    link: String,
}

impl Network {
    /// An error when there is no `curl`, before anything is asked for.
    pub fn new() -> Result<Self, String> {
        match Command::new("curl").args(["-q", "--version"]).output() {
            Ok(_) => Ok(Network::default()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Err("`upgrade` asks the registries with curl, which is not in the PATH: install it".to_owned())
            }
            Err(error) => Err(format!("cannot run curl: {error}")),
        }
    }

    /// The body of `ask`.
    pub fn get(&mut self, host: &'static str, path: &str, headers: &[&str]) -> Result<String, String> {
        self.ask(host, path, headers).map(|answer| answer.body)
    }

    /// What a host of sbomer's own answers. What is in `path` from outside has been checked before.
    pub fn ask(&mut self, host: &'static str, path: &str, headers: &[&str]) -> Result<Answer, String> {
        let address = format!("https://{host}/{path}");
        if let Some(answer) = self.answers.get(&address) {
            return answer.clone();
        }
        let answer = follow(host, &address, headers).map_err(|reason| format!("{host} {reason}"));
        self.answers.insert(address, answer.clone());
        answer
    }
}

impl Answer {
    /// Whether it is all there is. A `curl` older than 7.84 cannot tell, and writes what it was asked for.
    pub fn is_whole(&self) -> Result<bool, String> {
        if self.link.starts_with("%header") {
            return Err("needs curl 7.84 or later, which says whether its answer is whole".to_owned());
        }
        Ok(!self.link.contains("next"))
    }
}

fn follow(host: &str, address: &str, headers: &[&str]) -> Result<Answer, String> {
    let mut address = address.to_owned();
    for _ in 0..=MOST_REDIRECTS {
        let answer = run(&address, headers)?;
        let (body, status) = answer.rsplit_once('\n').ok_or("gave no answer")?;
        let mut status = status.splitn(3, ' ');
        let mut next = || status.next().unwrap_or_default();
        let (code, redirect, link) = (next(), next(), next());
        match code {
            "200" => return Ok(Answer { body: body.to_owned(), link: link.to_owned() }),
            "301" | "302" | "307" | "308" => address = redirected(host, redirect)?,
            "404" => return Err("does not have it".to_owned()),
            "403" | "429" => {
                return Err(format!("refuses to answer ({code}): this address may have asked too much, try later"));
            }
            _ => return Err(format!("answered {code}")),
        }
    }
    Err("redirects too many times".to_owned())
}

/// No registry needs another host for what sbomer asks.
fn redirected(host: &str, redirect: &str) -> Result<String, String> {
    if redirect.starts_with(&format!("https://{host}/")) {
        Ok(redirect.to_owned())
    } else {
        Err("redirects to another host, which is not followed".to_owned())
    }
}

fn run(address: &str, headers: &[&str]) -> Result<String, String> {
    let mut curl = Command::new("curl");
    curl.args(OPTIONS).args(["--user-agent", "sbomer (https://github.com/xoadev/sbomer)", "--write-out", AFTER_BODY]);
    for header in headers {
        curl.args(["--header", header]);
    }
    curl.args(["--url", address]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let cannot = |error| format!("cannot be asked: {error}");
    let mut curl = curl.spawn().map_err(cannot)?;
    let mut answer = Vec::new();
    let stdout = curl.stdout.take().expect("its output is piped");
    // What is left unread ends with the pipe, which closes here.
    let read = stdout.take(LONGEST_ANSWER + 1).read_to_end(&mut answer);
    let output = curl.wait_with_output().map_err(cannot)?;
    read.map_err(cannot)?;
    if answer.len() as u64 > LONGEST_ANSWER {
        return Err("answers too much".to_owned());
    }
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let reason = said.lines().next().unwrap_or("curl failed").to_owned();
        return Err(format!("does not answer: {}", address::message(reason)));
    }
    String::from_utf8(answer).map_err(|_| "answered something that is not text".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_redirect_stays_in_the_host_and_in_https() {
        let host = "a.example";
        assert!(redirected(host, "https://a.example/b").is_ok());
        for other in [
            "",
            "http://a.example/b",
            "https://b.example/",
            "https://a.example.b.example/",
            "https://a.example@b.example/",
            "https://a.example:8443/b",
            "file:///a.example/b",
        ] {
            assert!(redirected(host, other).is_err(), "{other}");
        }
    }
}
