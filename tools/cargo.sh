#!/usr/bin/env bash
# The Rust build, for the Makefile: the toolchain rust-toolchain.toml pins, and static musl binaries.
#
#   tools/cargo.sh build | test [cargo's options] | cli | artifact [arch] | clean
#
#   VARIANT=debug|release   what `cli` and `artifact` mean
#   ARCH="x86_64 aarch64"   what `cli` builds (default: this machine's)
#   SBOMER_VERSION=X.Y.Z    what `sbomer --version` says (default: dev)
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || {
  echo "cargo: install Rust with rustup (https://rustup.rs); rust-toolchain.toml pins the version" >&2
  exit 1
}

version=${SBOMER_VERSION:-dev}
[[ "$version" == dev || "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || {
  echo "cargo: SBOMER_VERSION '$version' is not X.Y.Z" >&2
  exit 64
}

VARIANT=${VARIANT:-debug}
[[ "$VARIANT" == debug || "$VARIANT" == release ]] || {
  echo "cargo: VARIANT is debug or release" >&2
  exit 64
}

host_arch() {
  case "$(uname -m)" in
    x86_64 | amd64) echo x86_64 ;;
    aarch64 | arm64) echo aarch64 ;;
    *)
      echo "cargo: no binary for a $(uname -m) machine" >&2
      exit 1
      ;;
  esac
}

case "${1:-}" in
  build) cargo build --all-targets --locked ;;
  test) cargo test --locked "${@:2}" ;;
  cli)
    for arch in ${ARCH:-$(host_arch)}; do
      flags=(--locked --target "$arch-unknown-linux-musl")
      [[ "$VARIANT" == release ]] && flags+=(--release)
      cargo build "${flags[@]}"
      echo "cli: $(tools/cargo.sh artifact "$arch")"
    done
    ;;
  artifact) echo "$ROOT/target/${2:-$(host_arch)}-unknown-linux-musl/$VARIANT/sbomer" ;;
  clean) cargo clean ;;
  *)
    echo "usage: tools/cargo.sh build|test|cli|artifact [arch]|clean" >&2
    exit 64
    ;;
esac
