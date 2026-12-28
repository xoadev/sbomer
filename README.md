# sbomer

A command-line tool that keeps the versions of a repository honest. One file, `sbomer.yaml`, names
its components and points at where each version is written, without repeating it; sbomer reads that
file and the ones it points at. It is one static binary, with no service, no token and no network.

**In testing**: until 1.0, a release may change `sbomer.yaml` or the output.

## `sbomer.yaml`

At the root of the repository. A component is something that ships, or an environment: a list of
references.

```yaml
components:
  server:
    - server/pnpm-lock.yaml
    - node: server/Dockerfile#node
    - pnpm: server/Dockerfile#/pnpm@(\S+)/
  app:
    - app/pubspec.lock
    - flutter: app/pubspec.yaml#environment.flutter
```

A reference without `#` is a lockfile, taken whole. `name: file#field` is one version, and the field
depends on the file:

| File               | Field                                             | Example                                |
| ------------------ | ------------------------------------------------- | -------------------------------------- |
| YAML, JSON or TOML | The path to the value; a number picks from a list | `app/pubspec.yaml#environment.flutter` |
| Dockerfile         | An image, short or full                           | `Dockerfile#denoland/deno`             |
| Script, Makefile   | A variable                                        | `tools/setup.sh#PNPM_VERSION`          |
| Any                | `/expression/`, whose first group is the version  | `Dockerfile#/pnpm@(\S+)/`              |

A field may match several times while every match gives the same version. An image's variant does
not count: `1.2.3-slim` is `1.2.3`, and so is `1.2.3-dev`. Only `alpha`, `beta`, `canary`, `ea`,
`next`, `nightly`, `pre`, `preview`, `rc` and `snapshot` make a pre-release, which is another
version. The same tag with two digests is two versions. No match, several versions, or a file that
does not exist is a broken reference. So is a short image name that fits two images of the file, and
a file that is a link out of the repository.

A path is split at its dots, so a key with a dot in it needs an expression. An expression follows
the syntax of Rust's [`regex`](https://docs.rs/regex/latest/regex/#syntax). In YAML, quote a
reference that has a `:` or a `#` beside a space.

### Exceptions

A name whose versions differ on purpose, until a day that is still included, in UTC:

```yaml
exceptions:
  - name: node
    until: YYYY-MM-DD
    reason: The server waits for the platform's next runtime.
```

## Commands

- `sbomer list`: each component's versions, and the file and line each comes from.
- `sbomer check`: fails when the versions do not add up, to stop a pull request.

What `check` reports, always with its file:

- **Different**: a name has different versions in two references.
- **Unpinned**: a version that moves: empty, a name with no number (`latest`, `stable`, `lts`), a
  range, or only the major. An image with a digest is pinned.
- **Undeclared**: a file git tracks that carries versions and that no component names: a lockfile, a
  Dockerfile, an image inside a declared one, or a file that pins a tool (`.nvmrc`,
  `rust-toolchain.toml`, a compose file…). `src/check.rs` has them all. Workflows and manifests with
  a lockfile are not looked at, nor is the `# syntax=` line of a Dockerfile, and a version in a
  script or a Makefile counts only when declared.
- **Broken reference**, as in `list`.
- **An exception** that has expired, or whose versions no longer differ.

`--root <dir>` reads another repository than the current directory, and `--json` prints JSON, whose
`format` changes when something in it is renamed or removed.

| Exit code | Means                                       |
| --------- | ------------------------------------------- |
| 0         | Fine                                        |
| 1         | Problems found                              |
| 2         | Wrong usage, an unreadable `sbomer.yaml`, or a command that cannot be done |

## Development

[`AGENTS.md`](AGENTS.md) says how to change it, and `make help` lists the targets.

## License

[Apache-2.0](LICENSE)
