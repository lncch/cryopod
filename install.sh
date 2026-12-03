#!/bin/sh
# Install cryopod from GitHub Releases. Env: CRYOPOD_INSTALL_DIR, CRYOPOD_VERSION (e.g. v0.2.0), CRYOPOD_DOWNLOAD_BASE (test override).
set -eu

die() { echo "cryopod install: $*" >&2; exit 1; }
local_base=""
# Real downloads must be https, including redirects. Local test bases skip that.
fetch() {
  if [ -n "$local_base" ]; then curl -fsSL "$@"
  else curl --proto '=https' --proto-redir '=https' -fsSL "$@"; fi
}

case "$(uname -s)" in
  Darwin) os=darwin ;;
  Linux) os=linux ;;
  *) die "unsupported OS: $(uname -s) (need macOS or Linux)" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch=arm64 ;;
  x86_64 | amd64) arch=amd64 ;;
  *) die "unsupported CPU: $(uname -m) (need arm64 or amd64)" ;;
esac

repo=lncch/cryopod
tag=${CRYOPOD_VERSION:-}
if [ -n "${CRYOPOD_DOWNLOAD_BASE:-}" ]; then
  case "$CRYOPOD_DOWNLOAD_BASE" in
    https://*) ;;
    http://localhost | http://localhost[:/]* | http://127.0.0.1 | http://127.0.0.1[:/]* | file://*) local_base=1 ;;
    *) die "CRYOPOD_DOWNLOAD_BASE must be https://, http://localhost, http://127.0.0.1 or file://" ;;
  esac
  echo "WARNING: using CRYOPOD_DOWNLOAD_BASE=$CRYOPOD_DOWNLOAD_BASE (not the official release). Use only for testing." >&2
fi
if [ -z "$tag" ]; then
    tag=$(fetch -I -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") || die "cannot find the latest release"
  tag=${tag##*/}
fi
case "$tag" in [0-9]*) tag=v$tag ;; esac
case "$tag" in v[0-9]*) ;; *) die "no release found (got '$tag')" ;; esac
version=${tag#v}
base=${CRYOPOD_DOWNLOAD_BASE:-https://github.com/$repo/releases/download/$tag}

name="cryopod_${version}_${os}_${arch}.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading cryopod $version for $os/$arch"
fetch -o "$tmp/$name" "$base/$name" || die "download failed: $base/$name"
fetch -o "$tmp/checksums.txt" "$base/checksums.txt" || die "download failed: $base/checksums.txt"

want=$(awk -v f="$name" '$2 == f { print $1 }' "$tmp/checksums.txt")
[ -n "$want" ] || die "$name is not in checksums.txt"
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum "$tmp/$name" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
  got=$(shasum -a 256 "$tmp/$name" | awk '{ print $1 }')
else
  die "need sha256sum or shasum to verify the download"
fi
[ "$got" = "$want" ] || die "checksum mismatch for $name (expected $want, got $got)"

tar -xzf "$tmp/$name" -C "$tmp" cryopod
dir=${CRYOPOD_INSTALL_DIR:-$HOME/.local/bin}
mkdir -p "$dir"
mv "$tmp/cryopod" "$dir/cryopod"
chmod 755 "$dir/cryopod"
echo "Installed $dir/cryopod"

case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH, for example: export PATH=\"$dir:\$PATH\"" ;;
esac
echo "Next, run: cryopod setup"
