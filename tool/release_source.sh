#!/usr/bin/env bash
# Prints the commit on `main` whose code a release ships, and fails when there
# is none.
#
# A release is either a commit on `main` itself, or a frozen cut of one: the
# commit monochange writes on a `release/` branch, which only sets the version,
# the build number and the notes. A cut never lands on `main`, so nothing about
# its history shows that its code was reviewed. This compares the two trees
# instead, and refuses a cut that changes anything else.
#
# Run the copy from `main`, never the one in the release being checked.
#
# Usage: release_source.sh <commit> [<tag>]
#
# With a tag, the commit must also have the version that the tag names. Without
# that, any `v9.0.0` on a commit of `main` would pass for a release.
#
# Needs the full history, with `main` fetched as `origin/main`.
set -euo pipefail

export LC_ALL=C

fail() {
	echo "::error::$1" >&2
	exit 1
}

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
	echo "usage: $0 <commit> [<tag>]" >&2
	exit 64
fi

main="$(git rev-parse --verify --quiet "refs/remotes/origin/main^{commit}")" || fail "origin/main was not fetched."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

base=""
refuse() {
	[ -n "$base" ] || fail "commit $commit is no release: $1"
	fail "commit $commit is not on origin/main and is not a release cut of $base: $1"
}
show() { git show "$1:$2" 2>/dev/null || refuse "$2 can't be read."; }
app_version() {
	show "$1" leptoskit.toml | sed -n '/^\[app\]/,/^\[/s/^version = "\([0-9][0-9.]*\)"$/\1/p'
}
build_number() {
	show "$1" build.json | jq -ser '
		if length == 1 and (.[0] | keys == ["build"] and (.build | type == "number" and . > 0 and floor == .))
		then .[0].build else error("not a build number") end
	' 2>/dev/null || refuse "build.json must contain a single positive integer build field."
}
# Prints a file of the base with the release's version in the one place that
# holds it: the first version below the line $2.
with_new_version() {
	show "$base" "$1" | awk -v from="version = \"$from\"" -v to="version = \"$to\"" -v below="$2" '
		/^\[/ { here = 0 }
		$0 == below { here = 1 }
		here && $0 == from { $0 = to; here = 0 }
		{ print }
	'
}

# Call it as `$(set -e; source_of …)`: a subshell of its own, which stops at the
# first failure. Bash switches that off inside `$(…)`, and inside an `if`.
source_of() {
	commit="$(git rev-parse --verify --quiet "$1^{commit}")" || fail "commit $1 is not present."
	if [ -n "${2:-}" ]; then
		to="$(app_version "$commit")"
		[ "v$to" = "$2" ] || refuse "its version is ${to:-<unset>}, not that of $2."
	fi
	if git merge-base --is-ancestor "$commit" "$main"; then
		echo "$commit"
		return
	fi

	base="$(git merge-base "$commit" "$main")" ||
		fail "commit $commit is not on origin/main and shares no history with it."

	record=""
	git diff-tree -r -z --no-renames "$base" "$commit" >"$tmp/changes" || refuse "its changes can't be read."
	while IFS= read -r -d '' change && IFS= read -r -d '' path; do
		read -r _ mode _ _ status <<<"$change"
		[ "$status" = D ] || [ "$mode" = 100644 ] || refuse "$path must be an ordinary file."
		case "$status $path" in
			"D .changeset/"*.md | [AM]" CHANGELOG.md") ;;
			"M Cargo.lock" | "M Cargo.toml" | "M leptoskit.toml" | "M build.json") ;;
			"A .monochange/releases/"*"/release.json")
				[ -z "$record" ] || refuse "it holds more than one release record."
				record="$path"
				;;
			*) refuse "it changes $path." ;;
		esac
	done <"$tmp/changes"
	[ -n "$record" ] || refuse "it has no release record."

	from="$(app_version "$base")"
	to="$(app_version "$commit")"
	[ -n "$from" ] && [ -n "$to" ] && [ "$from" != "$to" ] ||
		refuse "[app].version must change (it goes from ${from:-<unset>} to ${to:-<unset>})."
	while read -r path below; do
		with_new_version "$path" "$below" >"$tmp/expected"
		show "$commit" "$path" >"$tmp/actual"
		cmp -s "$tmp/expected" "$tmp/actual" || refuse "$path may only change its version from $from to $to."
	done <<-'FILES'
		Cargo.toml [package]
		Cargo.lock name = "verily_kit"
		leptoskit.toml [app]
	FILES

	from_build="$(build_number "$base")"
	to_build="$(build_number "$commit")"
	[ "$to_build" -gt "$from_build" ] || refuse "the build number must grow (it goes from $from_build to $to_build)."

	show "$commit" "$record" | jq -se --arg base "$base" --arg version "$to" '
		length == 1 and (.[0]
			| .cut_base_commit == $base
			and .version == $version
			and (has("synced_from_commit") | not))
	' >/dev/null 2>&1 || refuse "$record doesn't describe a cut of $to from that commit."

	echo "$base"
}

source_commit="$(set -e; source_of "$@")"
commit="$(git rev-parse --verify "$1^{commit}")"
own_tag="v$(app_version "$commit")"
[ "$own_tag" != v ] ||
	fail "commit $commit: leptoskit.toml must hold [app].version as a stable X.Y.Z, alone on its line."
# A commit of `main` is a release once it has the tag of its own version. Before
# that it may have the build number of the last release, which the sync brings.
if [ "$source_commit" != "$commit" ] ||
	[ "$(git rev-parse --verify --quiet "refs/tags/$own_tag^{commit}")" = "$commit" ]; then
	# The app stores refuse a build number they already have, and `main` can be
	# one release behind when a cut starts. A stray tag is no release, so it
	# blocks nothing. Nor does a later version: that one is refused instead.
	build="$(build_number "$commit")"
	git tag --list 'v*' >"$tmp/tags"
	while read -r tag; do
		[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || continue
		tagged="$(git rev-parse "refs/tags/$tag^{commit}" 2>/dev/null)" || continue
		[ "$tagged" != "$commit" ] || continue
		[ "$(printf '%s\n' "$tag" "$own_tag" | sort -V | tail -n 1)" = "$own_tag" ] || continue
		[ "$(git show "$tagged:build.json" 2>/dev/null | jq -r .build 2>/dev/null || true)" = "$build" ] || continue
		set +e
		(set -e; source_of "$tagged" "$tag") >/dev/null 2>&1
		released=$?
		set -e
		[ "$released" -ne 0 ] ||
			fail "commit $commit is not a new release: $tag already has the build number $build."
	done <"$tmp/tags"
fi

echo "$source_commit"
