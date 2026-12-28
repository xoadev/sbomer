#!/usr/bin/env bash
# Fails unless every binary given is statically linked, saying what `file` says of each.
set -euo pipefail
command -v file >/dev/null || {
  echo "static: needs \`file\` to look at the binaries" >&2
  exit 1
}
for binary in "$@"; do
  file "$binary" | tee /dev/stderr | grep -Eq 'static(-pie)?(ally)? linked' || {
    echo "static: $binary is not statically linked" >&2
    exit 1
  }
done
