# sbomer

A command-line tool that keeps the versions of a repository honest. One file, `sbomer.yaml`, names
its components and points at where each version is written, without repeating it. sbomer reads that
file and the ones it points at, says what does not add up, writes the SBOM of each component and
moves the versions to newer ones. It is one static binary, with no service and no token, and only
`sbomer upgrade` opens the network.

**In testing**: until 1.0, a release may change `sbomer.yaml` or the output.

## Install

Each [release](https://github.com/xoadev/sbomer/releases) has a binary for Linux on `x86_64` and on
`aarch64`, as `uname -m` names them. With [`gh`](https://cli.github.com) 2.51 or later, the first
that can say which workflow signs:

```sh
gh release download --repo xoadev/sbomer --pattern "sbomer-*-linux-$(uname -m)" --output sbomer
gh attestation verify sbomer --repo xoadev/sbomer \
  --signer-workflow xoadev/xoa-base/.github/workflows/release.yml
install -D -m 0755 sbomer ~/.local/bin/sbomer
```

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

A name can start with the type of its package, so that a scanner of vulnerabilities knows it in the
SBOM. Without a type, the package is `generic`:

```yaml
- npm/leaflet: assets/leaflet.js#/Leaflet ([\d.]+)/
- npm/@scope/name: tools/setup.sh#NAME_VERSION
- maven/com.example/library: app/versions.toml#library
```

The types are those of the [package URL](https://github.com/package-url/purl-spec/tree/main/types),
in lower case, and one with a part missing or left over is an error. A name whose first part is no
type is a plain one, and a reference to an image is always the image. `check` and the exceptions
compare whole names: `leaflet` and `npm/leaflet` are two.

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

### Sources

Where `upgrade` finds the versions of a name without a type, when it does not know it by itself:

```yaml
sources:
  shfmt: github/mvdan/sh
```

A source is `npm/name`, `cargo/name`, `pypi/name`, `github/owner/name`, for its releases, or
`docker/name`, for the tags of an image of Docker Hub. It is not the name's package in the SBOM.

## Commands

- `sbomer init`: proposes a `sbomer.yaml`, to be edited by hand.
- `sbomer list`: each component's versions, and the file and line each comes from.
- `sbomer check`: fails when the versions do not add up, to stop a pull request.
- `sbomer sbom <component>`: writes the component's SBOM to stdout, in CycloneDX 1.6 JSON.
- `sbomer upgrade [name…]`: moves the versions to newer ones, in every place that has them at once.

```sh
sbomer init
sbomer list
sbomer check
sbomer sbom server --component-version X.Y.Z > server.cdx.json
```

`init` looks at the files git tracks and writes one component per directory with something to
declare, named after it, and the root's after the repository. It never writes over a file that
exists, and it says what somebody has to look at. A version written in a script or a Makefile is not
found: declare it by hand, and group the components by what ships.

What `check` reports, always with its file:

- **Different**: a name has different versions in two references.
- **Unpinned**: a version that moves: empty, a name with no number (`latest`, `stable`, `lts`), a
  range, or only the major. An image with a digest is pinned.
- **Undeclared**: a file git tracks that carries versions and that no component names: a lockfile, a
  Dockerfile, an image inside a declared one, the `action.yml` of a published action, something that
  a declared one uses, or a file that pins a tool (`.nvmrc`, `rust-toolchain.toml`, a compose
  file…). `src/tracked.rs` has them all. The workflows and the actions inside `.github/` and the
  manifests with a lockfile are not looked at, nor is the `# syntax=` line of a Dockerfile, and a
  version in a script or a Makefile counts only when declared.
- **Broken reference**, as in `list`.
- **An exception** that has expired, or whose versions no longer differ.

### What goes in an SBOM

- **Every package of the lockfiles**, with what each lockfile says of it. Any other lockfile makes
  the command fail: nothing is left out in silence.

  | Lockfile                            | Hashes         | Relations      | Tells development apart         |
  | ----------------------------------- | -------------- | -------------- | ------------------------------- |
  | `pnpm-lock.yaml`, version 9         | Yes            | Yes            | Yes                             |
  | `Cargo.lock`                        | Yes            | Yes            | No                              |
  | `deno.lock`, versions 4 and 5       | Not of modules | Not of modules | No                              |
  | `pubspec.lock`                      | Yes            | No             | Only what is asked for directly |
  | `.terraform.lock.hcl`               | No             | No             | No                              |
  | `Package.resolved`, versions 1 to 3 | No             | No             | No                              |
  | `sdkDependencies.txt`               | Yes            | Yes            | It has none                     |
  | `uv.lock`, version 1                | No             | Yes            | Yes                             |
  | `lib/apk/db/installed`, of Alpine   | No             | Yes            | No                              |

  A module that Deno imports by its URL is one package per version, not one per file. The hashes of
  a Terraform or OpenTofu provider are of the archives of every platform, and are not in the SBOM.
  Dart's, OpenTofu's and Android's formats have no version, so what sbomer does not know in them is
  an error.

  The hashes of `uv.lock` are of files, the source and a wheel per platform: none is the package's,
  and they are not in the SBOM. Its `dev-dependencies` are what is only for development.

  The hash of a JSR package is that of its version's manifest, which has the ones of its files.

- **Gradle's `verification-metadata.xml`** can be declared, but it lists what a build downloads and
  not what ships, so the SBOM takes nothing from it.

- **The versions with a name.** What is known to only build or test (`pnpm`, `gradle`, `rust`… the
  list is in `src/sbom.rs`) has the scope `excluded`, and any other name is `required`.

- **The images of every Dockerfile the component names**: `required` those that can end in the last
  stage, because it starts from them or copies from them, directly or through another stage, and
  `excluded` the others. What `apk add`, `apt-get install`, `dnf`, `microdnf` or `yum install` puts
  in such a stage is only known when it is built: the SBOM says that it is incomplete, with a
  warning.

What is only for development is `excluded` where the lockfile tells it apart. Every importer of a
pnpm workspace counts as shipped, and only its `devDependencies` are `excluded`. A pnpm package with
a patch says so in its `pedigree`. `compositions` lists what has relations that no file says. The
SBOM is checked against CycloneDX's schema before it is written, and only has the licenses of
Alpine's packages, since no other lockfile says them. An image or a version that depends on a
variable with no value makes the command fail.

The credentials, the query and the fragment of an address in a lockfile are not written, nor are the
absolute paths of a machine. An address of an unknown form makes the command fail. A token that is
part of an address's path is not told apart from the rest of it.

`--component-version` says the version of the component itself. The SBOM has the time it was made,
or the one in [`SOURCE_DATE_EPOCH`](https://reproducible-builds.org/specs/source-date-epoch/), with
which the same files give the same SBOM.

### The native libraries of an app

No file of a repository lists them until the app is built. `--add <file>` reads what the build
leaves behind as one more lockfile of the component, and can be repeated. The file can be anywhere,
and a relative path is from the current directory, not from `--root`:

```sh
sbomer sbom app --add app/build/outputs/sdk-dependencies/release/sdkDependencies.txt
```

- **Android**: `sdkDependencies.txt`, with every library of the app, its hash and its relations. The
  Android Gradle plugin writes it in `build/outputs/sdk-dependencies/<variant>/` of the app's module
  when it assembles the APK of a release variant. Building the bundle (`bundleRelease`) does not
  write it, nor does a debug variant: there, `./gradlew :app:sdkReleaseDependencyData` does. An app
  with `dependenciesInfo { includeInApk = false }` has neither the file nor the task.
- **iOS**: `Package.resolved`, of Swift Package Manager, versions 1 to 3, with neither hashes nor
  relations. Xcode writes it in `project.xcworkspace/xcshareddata/swiftpm/`, inside the
  `.xcodeproj`, when it resolves the packages, and it may be in the repository already: then it is
  declared as any other lockfile. CocoaPods is not read.

A component with a `verification-metadata.xml` or a version named `gradle` and no
`sdkDependencies.txt`, or with a version named `xcode` and no `Package.resolved`, gives a warning,
and its SBOM says that it is incomplete.

### The packages that Alpine installs

What `apk add` installs in an image is in the list that Alpine keeps in it. `--add` reads it from a
path that ends like the one it has there, `lib/apk/db/installed`:

```sh
docker build --target ssh --tag ssh-stage .
container=$(docker create ssh-stage)
mkdir -p build/ssh/lib/apk/db
docker cp "$container:/lib/apk/db/installed" build/ssh/lib/apk/db/installed
docker rm "$container"
docker rmi ssh-stage
sbomer sbom server --add build/ssh/lib/apk/db/installed
```

Take it out of the stage that runs `apk add`, not of the last one when that only copies some files
from it. The warning of an `apk add` goes away with a list that has every package it names; one that
the same `RUN` deletes afterwards gives none. All the packages of a list are `required`, those of
the base image included, since it does not say which files end in the last stage.

The component still says that it is incomplete: the list does not say which packages were asked for,
nor does anything say what else is in the base image.

### What built the component

The compiler, the linters or the signing tool of the machine that builds are in no file of the
repository. `--built-with <file>` takes an SBOM of them, in [CycloneDX](https://cyclonedx.org) JSON
from 1.2 to 1.7 and from whoever writes it, one of sbomer's included, and can be repeated:

```sh
sbomer sbom server --built-with runner.cdx.json
```

Every component of the file is `excluded`, since it is not in what it built, those inside another
one too. It has its type, its name, with its group before it, its version, its `purl`, or a
`generic` one when it has none, and its `distribution` references with their hashes. One that the
component also has, at the same version, is there once, as the component has it and with those
references.

A name that is an absolute path of the machine is written as its last part, `jq` for `/usr/bin/jq`.
A path like that in the group, the version or the `purl` is an error, as an address of an unknown
form is.

Nothing else of the file is taken: what it is an SBOM of, the hashes, licenses, scopes and relations
of its components, its services and its vulnerabilities. A file that is not CycloneDX, or a
component with no name, is an error. `list`, `check` and `init` do not look at it.

### Newer versions

```sh
sbomer upgrade --dry-run
sbomer upgrade --no-major
sbomer upgrade node
```

`upgrade` moves the versions that have a name and the packages of the lockfiles. It asks the
registries with [`curl`](https://curl.se), which has to be in the `PATH`, without its configuration
nor any credential. Each name ends in one line: upgraded, up to date, left or failed, with the
reason. `--dry-run` says the same and writes nothing.

The versions of a name come from the first of these that there is, and a name with none is left:

1. Its images of Docker Hub, if a Dockerfile is one of its places. The version has to be there with
   the variant of each one, and a script with the same name follows them. What `sources` says of the
   name has to have it too.
2. What `sources` says.
3. Its type: `npm`, `cargo`, `pypi` or `github`.
4. What sbomer knows: the list is in `src/registry.rs`.

It takes the newest version that:

- **Is at least a week old**, by the date of its registry. A tag's is the one of its last push, so
  one rebuilt yesterday waits. A version without a date is not taken.
- **Is written as the one there is**: only numbers, as many as before. A pre-release is not taken,
  nor is what its authors took back, nor what is above npm's `latest`.
- **Is not older** than any of the name's places, which end all with the same one.

A major, which is another first number that is not zero, is marked as such, and `--no-major` stays
in the current one. An image with a digest gets the one of its new tag, and a tag that does not move
keeps its own.

What is left as it is:

- A name with an exception, even an expired one, and a range, `latest` or a commit.
- A package that a declared lockfile has too, or may have when sbomer cannot read it.
- A package of npm whose `latest` is not a plain number.
- An image of another registry, since they do not date their tags.
- The image `ubuntu`: Docker Hub has its versions before they are out and does not mark them, and
  leaving an LTS is for whoever uses it to decide.
- A number that is a part of something longer (`X.Y.Z-slim` in a compose file), or with a digest, a
  hash or a commit in its line, which would no longer be true. The lines that a `\` joins are one,
  and a hash in another line is not seen. A Dockerfile's images are read whole, with their variant
  and their digest.
- A version written in two ways, `X.04` and `X.4`, in the files or in its registry.
- Two names, or two references of one, that read the same bytes.

Flutter and Dart decide the version of some packages, so after moving one of them its `pubspec.lock`
has to be written again, with `flutter pub get` or `dart pub get`.

Only the bytes of each version change, and a file that cannot be written leaves all as they were, as
does one that changes while the registries are asked. GitHub answers a limited number of questions
an hour to each address, one per name: when it refuses, the name fails and can be tried later.

### The packages of a lockfile

`upgrade` also moves what `pnpm-lock.yaml` and `Cargo.lock` have, with their own tool, which has to
be in the `PATH`: pnpm 10.19 or later, or Cargo 1.100 or later, the first ones that can wait for a
version to be a week old without losing what is there. Any other lockfile is left.

- **Indirect packages, and those asked for with a range**, go to the newest version that what asks
  for them allows.
- **Direct packages with an exact version** (`1.2.3` in a `package.json` or in a catalog, `=1.2.3`
  in a `Cargo.toml`) go to the newest one by the rules of any other name, in every manifest at once.
  First those that are not a major, all together, and then each major on its own; one that does not
  fit is tried with those that its peers name and those whose name starts the same, and stays if it
  still does not. In pnpm, a version whose peers do not fit stays too, and every major does with a
  pnpm before 11, which cannot say it.
- **What is there and is not a week old yet stays**, and does not stop the others.
- **Nothing goes back**: the lockfile is left if somebody that is still there gets an older version
  than before. Two cases are only said, in a line that starts with `goes back`, with who gets it:
  when the lockfile already had that version and the newer one, or a later one of its line, stays
  for others; and when who asks moves to a newer version of itself that the lockfile already had,
  which asks for the older one. Both stop it if the repository gets it itself, or if the newer one
  is less than a week old or has no date. So a fix that is older can be lost by an indirect package,
  and that line is what says it. And whoever got it, one less than a week old, or with no date, is
  never lost for an older one of its line: the lockfile is left. One that is older and is lost
  because who asked for it changed too is not seen.
- **A package that `sbomer.yaml` names too** does not move, neither in one place nor in the other.

Each package that moves has its line, as one with an exact version that stays and is not the newest,
and the others are counted. One that goes to a major that the lockfile did not have is marked.
`--no-major` keeps those with an exact version in theirs, and does not stop the others: who asks for
them decides. With `--json`, they are in `lockfiles`: a major with `places` is one of a manifest,
and `together` has those that it needs beside it. A package is named by its type and its name, and
then it says why it does not move:

```sh
sbomer upgrade npm/leaflet
sbomer upgrade --now cargo/time
```

`--now` takes what is out without waiting a week, for a security fix, and only with names, which can
also be those of `sbomer.yaml`. It says how old each version is. What a package needs and the
lockfile did not have can be as new, in Cargo. pnpm can refuse to install something so young until
it is in its `minimumReleaseAgeExclude`.

The tool works in a temporary copy, and its result is only taken if the tool itself accepts it
afterwards: when it fails or is not installed, the lockfile stays as it was and the exit code is 1.
Nothing is installed, and no code of a package nor of the repository is run. So the copy only has
the manifests, without their scripts, and the settings that are known to be harmless, and the tool
gets no credentials. A lockfile is left when that is not enough:

- pnpm's settings have one that sbomer does not know, a registry, a patch or a `configDependencies`,
  or the lockfile was made with a `.pnpmfile.cjs`.
- `packageManager` is not an exact version of pnpm, or the toolchain of Rust is not a version or a
  channel.
- Cargo's configuration has something that changes where packages come from.
- A package comes from git, from an address or from another registry.

### Options

`--root <dir>` reads another repository than the current directory. In `list`, `check` and
`upgrade`, `--json` prints JSON, whose `format` changes when something in it is renamed or removed.

| Exit code | Means                                       |
| --------- | ------------------------------------------- |
| 0         | Fine                                        |
| 1         | Problems found, or a name that `upgrade` failed to look at |
| 2         | Wrong usage, an unreadable `sbomer.yaml`, or a command that cannot be done |

## Development

[`AGENTS.md`](AGENTS.md) says how to change it, and `make help` lists the targets.

## License

[Apache-2.0](LICENSE)
