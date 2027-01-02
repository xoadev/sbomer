mod action;
mod address;
mod built_with;
mod check;
mod config;
mod cyclonedx;
mod dockerfile;
mod document;
mod graph;
mod init;
mod list;
mod lockfile;
mod missing;
mod network;
mod number;
mod package;
mod pattern;
mod problem;
mod reference;
mod registry;
mod sbom;
mod shell;
mod tool;
mod tracked;
mod upgrade;

use clap::builder::NonEmptyStringValueParser;
use clap::{Args, Parser, Subcommand};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const VERSION: &str = match option_env!("SBOMER_VERSION") {
    Some(version) => version,
    None => "dev",
};

/// Of what `--json` prints: it changes only when something is renamed or removed.
const JSON_FORMAT: u32 = 1;

const PROBLEMS_FOUND: u8 = 1;
/// Also when the command itself cannot be done.
const WRONG_USAGE: u8 = 2;

/// Reads sbomer.yaml, which names a repository's components and where each of their versions is written.
///
/// Exit codes: 0 fine, 1 problems found, 2 wrong usage, an unreadable sbomer.yaml or a command that cannot be done.
#[derive(Parser)]
#[command(name = "sbomer", version = VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Propose a sbomer.yaml, from the files git tracks, to be edited by hand
    Init {
        /// The repository to read
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Each component's versions, and the file each comes from
    List(Common),
    /// Fail when the versions do not add up: different, unpinned or undeclared
    Check(Common),
    /// Write the SBOM of a component to stdout, in CycloneDX 1.6 JSON
    Sbom {
        /// Its name in sbomer.yaml
        component: String,
        /// The repository to read
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// The version of the component itself, for the SBOM to say it
        #[arg(long, value_name = "VERSION", value_parser = NonEmptyStringValueParser::new())]
        component_version: Option<String>,
        /// One more lockfile of the component, wherever it is: what its build leaves behind. It can be repeated
        #[arg(long, value_name = "FILE")]
        add: Vec<PathBuf>,
        /// An SBOM in CycloneDX JSON of what built the component and does not ship in it. It can be repeated
        #[arg(long, value_name = "FILE")]
        built_with: Vec<PathBuf>,
    },
    /// Move the versions to newer ones, in every place at once, and the packages of the lockfiles
    Upgrade {
        /// Only these, by their name in sbomer.yaml or by their type and name in a lockfile: npm/leaflet
        #[arg(value_name = "NAME")]
        names: Vec<String>,
        #[command(flatten)]
        common: Common,
        /// Say what would be done, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Stay in the major version that there is
        #[arg(long)]
        no_major: bool,
        /// Take what is out now, without waiting for it to be a week old: for a security fix
        #[arg(long, requires = "names")]
        now: bool,
    },
}

#[derive(Args)]
struct Common {
    /// The repository to read
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Print JSON
    #[arg(long)]
    json: bool,
}

/// What a command prints, and whether it found problems.
struct Outcome {
    stdout: String,
    stderr: String,
    problems: bool,
}

fn main() -> ExitCode {
    match run(&Cli::parse().command) {
        Ok(outcome) => {
            eprint!("{}", outcome.stderr);
            if let Err(error) = print(&outcome.stdout) {
                eprintln!("sbomer: cannot write the output: {error}");
                return ExitCode::from(WRONG_USAGE);
            }
            ExitCode::from(if outcome.problems { PROBLEMS_FOUND } else { 0 })
        }
        Err(message) => {
            eprintln!("sbomer: {message}");
            ExitCode::from(WRONG_USAGE)
        }
    }
}

fn run(command: &Command) -> Result<Outcome, String> {
    match command {
        Command::Init { root } => init::run(root),
        Command::List(common) => {
            let config = read_config(&common.root)?;
            Ok(list::run(&common.root, &config, common.json))
        }
        Command::Check(common) => {
            let config = read_config(&common.root)?;
            check::run(&common.root, &config, common.json)
        }
        Command::Sbom { component, root, component_version, add, built_with } => sbom::run(
            root,
            &read_config(root)?,
            component,
            component_version.as_deref(),
            &sbom::Files { add, built_with },
        ),
        Command::Upgrade { names, common, dry_run, no_major, now } => upgrade::run(
            &common.root,
            &read_config(&common.root)?,
            names,
            &upgrade::Options { dry_run: *dry_run, no_major: *no_major, now: *now, json: common.json },
        ),
    }
}

fn read_config(root: &Path) -> Result<config::Config, String> {
    let path = root.join(config::FILE);
    let text = reference::read_file(root, config::FILE).map_err(|error| format!("{}: {error}", path.display()))?;
    config::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Prints to stdout, where a reader that leaves early (`sbomer list | head`) is not an error.
fn print(text: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}
