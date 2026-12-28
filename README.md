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
not count: `1.2.3-slim` is `1.2.3`. No match, several versions, or a file that does not exist is a
broken reference. So is a short image name that fits two images of the file, and a file that is a
link out of the repository.

A path is split at its dots, so a key with a dot in it needs an expression. An expression follows
the syntax of Rust's [`regex`](https://docs.rs/regex/latest/regex/#syntax). In YAML, quote a
reference that has a `:` or a `#` beside a space.

## Commands

- `sbomer list`: each component's versions, and the file and line each comes from.

`--root <dir>` reads another repository than the current directory, and `--json` prints JSON, whose
`format` changes when something in it is renamed or removed.

| Exit code | Means                                       |
| --------- | ------------------------------------------- |
| 0         | Fine                                        |
| 1         | Problems found                              |
| 2         | Wrong usage, or an unreadable `sbomer.yaml` |

## Development

[`AGENTS.md`](AGENTS.md) says how to change it, and `make help` lists the targets.

## License

[Apache-2.0](LICENSE)
