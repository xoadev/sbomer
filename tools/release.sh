#!/usr/bin/env bash
# make release-files: what a release publishes, into release/, for xoa-base's release.yml, which runs it at the draft's
# commit and publishes what it leaves there.
#
#   VERSION=X.Y.Z (or dev)   what `sbomer --version` says, and the files' names
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=${VERSION:-dev}
export SBOMER_VERSION=$VERSION ARCH="x86_64 aarch64" VARIANT=release
make --no-print-directory cli

rm -rf release
mkdir release
# Named after what `uname -m` says, so `sbomer-<version>-linux-$(uname -m)` is the one to download.
for arch in $ARCH; do
  cp "$(tools/cargo.sh artifact "$arch")" "release/sbomer-$VERSION-linux-$arch"
done
tools/static.sh release/sbomer-*
# `./*` and not `*`: a name starting with a dash would slip into sha256sum as an option.
(cd release && sha256sum ./* >SHA256SUMS)

cat >release/notes.md <<NOTES
- \`sbomer-$VERSION-linux-x86_64\` and \`sbomer-$VERSION-linux-aarch64\`: one static binary per architecture, for any
  Linux.
- \`SHA256SUMS\`: to check what you downloaded.

\`gh attestation verify sbomer-$VERSION-linux-x86_64 --repo xoadev/sbomer --signer-workflow xoadev/xoa-base/.github/workflows/release.yml\`
says that it was built from this repository, by the release workflow of xoa-base that it calls.
NOTES
ls -l release
