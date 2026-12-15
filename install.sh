#!/bin/sh
# Installs the `thrust` binary from a GitHub release, after checking its SHA-256 against the
# release's SHA256SUMS. Fails closed: a mismatch or a missing entry installs nothing.
# Release assets carry a copy of this file with TAG set to the release tag.
# Override for testing: THRUST_TAG, THRUST_INSTALL_DIR.
set -eu

TAG="v0.0.1"
REPO="JuanCavallin/thrust"

TAG="${THRUST_TAG:-$TAG}"
DEST="${THRUST_INSTALL_DIR:-$HOME/.local/bin}"

fail() { echo "install.sh: $*" >&2; exit 1; }

printf '%s' "$TAG" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$' || fail "invalid release tag: $TAG"
BASE="https://github.com/$REPO/releases/download/$TAG"

case "$(uname -s)" in
  Linux) os="unknown-linux-musl" ;;
  Darwin) os="apple-darwin" ;;
  *) fail "unsupported OS $(uname -s); on Windows use install.ps1" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch="x86_64" ;;
  aarch64 | arm64) arch="aarch64" ;;
  *) fail "unsupported CPU $(uname -m)" ;;
esac
target="$arch-$os"
asset="thrust-board-$target.tar.gz"

if command -v curl >/dev/null 2>&1; then
  fetch() { curl --proto '=https' --tlsv1.2 -fsSL -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q --https-only -O "$2" "$1"; }
else
  fail "need curl or wget"
fi

if command -v sha256sum >/dev/null 2>&1; then
  hash_of() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  hash_of() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "need sha256sum or shasum to verify the download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading $asset ($TAG)"
fetch "$BASE/SHA256SUMS" "$tmp/SHA256SUMS" || fail "could not download SHA256SUMS"
fetch "$BASE/$asset" "$tmp/$asset" || fail "could not download $asset"

# SHA256SUMS lines are "<hash>  <name>" (a leading * marks binary mode).
expected="$(awk -v n="$asset" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$tmp/SHA256SUMS")"
[ -n "$expected" ] || fail "$asset is not listed in SHA256SUMS; refusing to install"
actual="$(hash_of "$tmp/$asset")"
[ "$expected" = "$actual" ] || fail "SHA-256 mismatch for $asset (expected $expected, got $actual); refusing to install"
echo "SHA-256 verified"

tar -xzf "$tmp/$asset" -C "$tmp"
bin="$tmp/thrust-board-$target/thrust"
[ -f "$bin" ] || fail "archive did not contain thrust"

mkdir -p "$DEST"
cp "$bin" "$DEST/thrust.new"
chmod 755 "$DEST/thrust.new"
mv -f "$DEST/thrust.new" "$DEST/thrust"
echo "Installed $DEST/thrust"

case ":$PATH:" in
  *":$DEST:"*) ;;
  *) echo "Add it to your PATH:"; echo "  export PATH=\"$DEST:\$PATH\"" ;;
esac
