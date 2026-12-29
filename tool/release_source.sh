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
# Usage: release_source.sh <commit>
#
# Needs the full history, with `main` fetched as `origin/main`.
set -euo pipefail

export LC_ALL=C

fail() {
	echo "::error::$1" >&2
	exit 1
}

if [ "$#" -ne 1 ]; then
	echo "usage: $0 <commit>" >&2
	exit 64
fi

commit="$(git rev-parse --verify --quiet "$1^{commit}")" || fail "commit $1 is not present."
main="$(git rev-parse --verify --quiet "refs/remotes/origin/main^{commit}")" || fail "origin/main was not fetched."

if git merge-base --is-ancestor "$commit" "$main"; then
	echo "$commit"
	exit 0
fi

base="$(git merge-base "$commit" "$main")" || fail "commit $commit is not on origin/main and shares no history with it."
refuse() {
	fail "commit $commit is not on origin/main and is not a release cut of $base: $1"
}

show() { git show "$1:$2" 2>/dev/null || refuse "$2 can't be read."; }
app_version() {
	show "$1" leptoskit.toml | sed -n '/^\[app\]/,/^\[/s/^version = "\([0-9][0-9.]*\)"$/\1/p'
}
build_number() {
	show "$1" build.json | jq -er '
		if keys == ["build"] and (.build | type == "number" and . > 0 and floor == .)
		then .build else error("not a build number") end
	' 2>/dev/null || refuse "build.json must hold one build number."
}

record=""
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
done < <(git diff-tree -r -z --no-renames "$base" "$commit")
[ -n "$record" ] || refuse "it has no release record."

from="$(app_version "$base")"
to="$(app_version "$commit")"
[ -n "$from" ] && [ -n "$to" ] && [ "$from" != "$to" ] ||
	refuse "[app].version must change (it goes from ${from:-<unset>} to ${to:-<unset>})."
for path in Cargo.toml Cargo.lock leptoskit.toml; do
	lines="$(git diff-tree -p -U0 --no-color "$base" "$commit" -- "$path" | sed -n '/^@@/,$p' | grep '^[-+]' || true)"
	others="$(grep -vxF -e "-version = \"$from\"" -e "+version = \"$to\"" <<<"$lines" || true)"
	[ -n "$lines" ] && [ -z "$others" ] || refuse "$path may only change its version from $from to $to."
done

from_build="$(build_number "$base")"
to_build="$(build_number "$commit")"
[ "$to_build" -gt "$from_build" ] || refuse "the build number must grow (it goes from $from_build to $to_build)."
# The app stores refuse a build number they already have, and `main` can be one
# release behind when a cut starts.
while read -r tag; do
	[ "$(git rev-parse "refs/tags/$tag^{commit}")" != "$commit" ] || continue
	[ "$(git show "refs/tags/$tag:build.json" 2>/dev/null | jq -r .build 2>/dev/null || true)" != "$to_build" ] ||
		refuse "$tag already has the build number $to_build."
done < <(git tag --list 'v[0-9]*')

show "$commit" "$record" | jq -e --arg base "$base" --arg version "$to" '
	.cut_base_commit == $base
	and .version == $version
	and (has("synced_from_commit") | not)
' >/dev/null 2>&1 || refuse "$record doesn't describe a cut of $to from that commit."

echo "$base"
