#!/usr/bin/env bash
# Installs the pinned linters of this repository into a bin directory (default ~/.local/bin), without sudo:
# golangci-lint, staticcheck and shellcheck, as release binaries from GitHub, verified with SHA-256 checksums, and
# cargo-nextest (the test runner of the gate, see `make rust`), which goes into ~/.cargo/bin beside cargo.
#
#   tools/install-linters.sh [bin-dir]        (also: make tools)
#
# To upgrade a linter, change its version and both checksums below (golangci-lint and staticcheck publish
# checksum files with every release; for shellcheck, which does not, record the checksum of the downloaded
# archive) and fix whatever the new version reports.
set -euo pipefail

GOLANGCI_LINT_VERSION=2.14.0   # released 2026-09-24 (2.13.2 cannot read the export data of Go 1.27.2 and later)
STATICCHECK_VERSION=2026.2.2   # module v0.8.2, released 2026-10-12 (reads the export data of Go 1.27.2 and later)
SHELLCHECK_VERSION=0.11.0      # released 2025-08-03
NEXTEST_VERSION=0.9.152        # released 2026-11-13 (the gate runs the workspace tests with it)

# Checksums of the release archives, per architecture (amd64 = x86_64, arm64 = aarch64).
declare -A SUM=(
  [golangci-lint/amd64]=ab90aeb7b066f92a33415b638a50fe5344bbb75a0d32ad30cc248d88f81032ab
  [golangci-lint/arm64]=ee7ec5f3453d15ddf106fae5a4d6c71737712348a979d1fe9cd52ec7ea299bae
  [staticcheck/amd64]=14c081e0f0d05b5a4d4c53fd3d357d4a5af9d20501465fefc9024ee828d3aa5c
  [staticcheck/arm64]=ccbdaaf81c37eb246a6063f811ee3b89e02ff042cb068cd1ca73a7377e2f7045
  [shellcheck/amd64]=8c3be12b05d5c177a04c29e3c78ce89ac86f1595681cab149b65b97c4e227198
  [shellcheck/arm64]=12b331c1d2db6b9eb13cfca64306b1b157a86eb69db83023e261eaa7e7c14588
  [cargo-nextest/amd64]=d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a
  [cargo-nextest/arm64]=ca1f81a5b86533eb45ab97e0064aa88e925e53aab9a698ca6331a7cad1f85f07
)

BIN=${1:-$HOME/.local/bin}
# cargo-nextest is a cargo subcommand: it lives where cargo finds it, in the cargo bin directory.
CARGO_BIN=${CARGO_HOME:-$HOME/.cargo}/bin

case $(uname -m) in
  x86_64 | amd64) ARCH=amd64 SC_ARCH=x86_64 NX_ARCH=x86_64 ;;
  aarch64 | arm64) ARCH=arm64 SC_ARCH=aarch64 NX_ARCH=aarch64 ;;
  *) echo "install-linters: unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
[[ $(uname -s) == Linux ]] || { echo "install-linters: only Linux is supported" >&2; exit 1; }

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$BIN" "$CARGO_BIN"

# fetch name url — downloads an archive and verifies its checksum (exit on mismatch)
fetch() {
  local name=$1 url=$2 file="$TMP/${2##*/}"
  curl -fsSL --retry 3 -o "$file" "$url"
  if ! echo "${SUM[$name/$ARCH]}  $file" | sha256sum -c --quiet -; then
    echo "install-linters: checksum mismatch for $url — not installing it" >&2
    exit 1
  fi
  printf '%s' "$file"
}

# installed name version — whether the pinned version is already in BIN
installed() {
  installed_in "$BIN" "$1" "$2"
}

# installed_in dir name version — whether the pinned version is already in dir
installed_in() {
  [[ -x $1/$2 ]] && "$1/$2" --version 2>/dev/null | grep -qF -- "$3"
}

if installed golangci-lint "$GOLANGCI_LINT_VERSION"; then
  echo "golangci-lint $GOLANGCI_LINT_VERSION already installed"
else
  f=$(fetch golangci-lint "https://github.com/golangci/golangci-lint/releases/download/v$GOLANGCI_LINT_VERSION/golangci-lint-$GOLANGCI_LINT_VERSION-linux-$ARCH.tar.gz")
  tar -xzf "$f" -C "$TMP"
  install -m 755 "$TMP/golangci-lint-$GOLANGCI_LINT_VERSION-linux-$ARCH/golangci-lint" "$BIN/golangci-lint"
  echo "installed golangci-lint $GOLANGCI_LINT_VERSION"
fi

if installed staticcheck "$STATICCHECK_VERSION"; then
  echo "staticcheck $STATICCHECK_VERSION already installed"
else
  f=$(fetch staticcheck "https://github.com/dominikh/go-tools/releases/download/$STATICCHECK_VERSION/staticcheck_linux_$ARCH.tar.gz")
  tar -xzf "$f" -C "$TMP"
  install -m 755 "$TMP/staticcheck/staticcheck" "$BIN/staticcheck"
  echo "installed staticcheck $STATICCHECK_VERSION"
fi

if installed shellcheck "$SHELLCHECK_VERSION"; then
  echo "shellcheck $SHELLCHECK_VERSION already installed"
else
  f=$(fetch shellcheck "https://github.com/koalaman/shellcheck/releases/download/v$SHELLCHECK_VERSION/shellcheck-v$SHELLCHECK_VERSION.linux.$SC_ARCH.tar.xz")
  tar -xJf "$f" -C "$TMP"
  install -m 755 "$TMP/shellcheck-v$SHELLCHECK_VERSION/shellcheck" "$BIN/shellcheck"
  echo "installed shellcheck $SHELLCHECK_VERSION"
fi

if installed_in "$CARGO_BIN" cargo-nextest "$NEXTEST_VERSION"; then
  echo "cargo-nextest $NEXTEST_VERSION already installed"
else
  f=$(fetch cargo-nextest "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$NEXTEST_VERSION/cargo-nextest-$NEXTEST_VERSION-$NX_ARCH-unknown-linux-gnu.tar.gz")
  tar -xzf "$f" -C "$TMP"
  install -m 755 "$TMP/cargo-nextest" "$CARGO_BIN/cargo-nextest"
  echo "installed cargo-nextest $NEXTEST_VERSION"
fi

case ":$PATH:" in *":$BIN:"*) ;; *) echo "note: add $BIN to PATH" ;; esac
