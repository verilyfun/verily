#!/usr/bin/env bash
# Installs taplo 0.10.0, which tool/store/solana/route.sh uses to read TOML,
# from its GitHub release after checking the archive's SHA-256. Puts it on
# GITHUB_PATH when run in GitHub Actions.
#
# usage: install-taplo.sh [<directory>]
set -euo pipefail

version=0.10.0
dest="${1:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/taplo-$version}"

die() {
	printf '::error::install-taplo: %s\n' "$*" >&2
	exit 1
}

case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
	asset=taplo-linux-x86_64.gz
	sha256=8fe196b894ccf9072f98d4e1013a180306e17d244830b03986ee5e8eabeb6156
	;;
Darwin-arm64)
	asset=taplo-darwin-aarch64.gz
	sha256=713734314c3e71894b9e77513c5349835eefbd52908445a0d73b0c7dc469347d
	;;
*) die "no pinned taplo $version for $(uname -s) $(uname -m)" ;;
esac

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 --retry-all-errors \
	-o "$tmp/$asset" "https://github.com/tamasfe/taplo/releases/download/$version/$asset" ||
	die "could not download taplo $version"
if command -v sha256sum >/dev/null 2>&1; then
	got="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
else
	got="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
fi
[ "$got" = "$sha256" ] || die "taplo $version archive has SHA-256 $got, not the pinned $sha256"
mkdir -p "$dest"
gzip -dc "$tmp/$asset" >"$tmp/taplo"
chmod 0755 "$tmp/taplo"
mv "$tmp/taplo" "$dest/taplo"
[ "$("$dest/taplo" --version)" = "taplo $version" ] || die "the installed taplo is not $version"
if [ -n "${GITHUB_PATH:-}" ]; then printf '%s\n' "$dest" >>"$GITHUB_PATH"; fi
printf 'Installed taplo %s in %s\n' "$version" "$dest"
