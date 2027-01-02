# sbomer

A command-line tool that reads the versions a repository declares, through its `sbomer.yaml`. The
[README](README.md) is the source of truth for the file, the commands and the exit codes.

**In testing**: until 1.0, a breaking change is a `!` commit and its notes say what to do.

`make check` is what CI runs, and `make help` lists the rest.

## Rules

- **Only `upgrade` opens the network**, by running `curl` from `src/network.rs` and the tool of a
  lockfile from `src/tool.rs`. No other command runs another tool, but git, which says the files it
  tracks.
- **No code of the repository runs**, nor of a package: a pull request can write any of its files. A
  tool only sees the copy that `src/tool.rs` makes, and what goes there is a list of what is known
  to be harmless. What is not in it leaves the lockfile, with a test in `tests/lockfiles.rs`.
- **What a registry answers is text from outside**, and so is a name that goes in an address:
  `src/registry.rs` checks both, and the host is always one of its own.
- **Every version read keeps its file and its position** (`src/reference.rs`), so that it can be
  changed without reformatting the file. Tests check that the position holds exactly the version.
- **A lockfile's packages go through `src/package.rs`**, which knows nothing of the file they come
  from (`src/lockfile/`) nor of the format they are written in (`src/cyclonedx.rs`).
- **An address goes through `src/address.rs`** before it is written anywhere, a message included: an
  SBOM is handed over, and lockfiles have tokens in them. One of an unknown form is an error.
- **A new dependency builds for both musl targets without a C compiler**:
  `make cli ARCH="x86_64 aarch64"`.
- **This repository is public**: test cases are invented, never taken from a private repository.
- **The version is never written in the code**: the commits decide it, and the build takes it from
  `SBOMER_VERSION`.
