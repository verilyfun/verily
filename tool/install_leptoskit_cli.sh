#!/usr/bin/env bash
# Install the LeptosKit CLI release the Dockerfile pins, into <directory>.
#
# The version and its SHA-256 are read from the Dockerfile, so the CLI that
# deploys and the one that builds the image are always the same.
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <directory>" >&2
  exit 64
fi

destination="$1"
dockerfile="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/Dockerfile"
pin() { sed -n "s/^ARG $1=\(..*\)\$/\1/p" "$dockerfile"; }
version="$(pin LEPTOSKIT_VERSION)"
checksum="$(pin LEPTOSKIT_SHA256)"
if [ -z "$version" ] || [ -z "$checksum" ]; then
  echo "$dockerfile must pin LEPTOSKIT_VERSION and LEPTOSKIT_SHA256" >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
  --output "$work/leptoskit.tar.gz" \
  "https://github.com/leptoskit/leptoskit/releases/download/v$version/leptoskit-x86_64-unknown-linux-musl-v$version.tar.gz"
echo "$checksum  $work/leptoskit.tar.gz" | sha256sum --check --strict
tar -xzf "$work/leptoskit.tar.gz" -C "$work" leptoskit
mkdir -p "$destination"
install -m 0755 "$work/leptoskit" "$destination/leptoskit"
"$destination/leptoskit" --version
