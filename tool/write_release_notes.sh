#!/usr/bin/env bash
# Writes one changeset for each merge since the last release, from its title,
# so a release needs no notes prepared by hand.
#
# Titles of another kind than `feat`, `fix`, `perf` or `revert` are left out,
# unless they have the `!` of a breaking change. A merge that added a changeset
# of its own keeps that one instead of its title. Changesets of the last release
# go: `main` holds them until its sync is merged. Fails when nothing is left.
#
# The first release has no titles to go by. It says "The first release", beside
# the changesets that are there.
#
# Usage: tool/write_release_notes.sh   (in a checkout of the commit to release,
# with `main` fetched as `origin/main`)
set -euo pipefail

export LC_ALL=C

source="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release_source.sh"
cd "$(git rev-parse --show-toplevel)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

changesets=':(glob).changeset/*.md'
changeset() {
	local name="$1"
	mkdir -p .changeset
	# Never over a changeset that somebody wrote.
	while [ -e ".changeset/$name.md" ]; do name="$name-title"; done
	printf -- '---\nverily_kit: %s\n---\n\n# %s\n' "$2" "$3" >".changeset/$name.md"
}

# The newest release. A stray tag is none, and would hide what changed.
git rev-parse --verify --quiet "refs/remotes/origin/main^{commit}" >/dev/null || {
	echo "::error::origin/main was not fetched, so the last release can't be told." >&2
	exit 1
}
last=""
while read -r tag; do
	if bash "$source" "$tag" "$tag" >/dev/null 2>&1; then
		last="$tag"
		break
	fi
	echo "Passing over $tag, which is no release." >&2
done < <(git tag --list 'v*' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -rV)
if [ -z "$last" ]; then
	changeset first-release minor "The first release"
	echo "Wrote the notes of the first release."
	exit 0
fi

# `feat(create)!: say what is next (#361)` is a kind, an optional area, an
# optional mark for a breaking change, and what changed.
title='^([a-z]+)(\([^)]*\))?(!)?: (.+)$'
wrote=0
# The changesets on `main` that no release has used.
declare -A waiting=()
git log --first-parent --reverse --format='%h %s' "$last..HEAD" >"$tmp/merges"
while read -r sha subject; do
	own=""
	brought=()
	git ls-tree -z "$sha^1" -- .changeset/ >"$tmp/before"
	git diff-tree -r -z --no-renames --name-only --diff-filter=A "$sha^1" "$sha" -- "$changesets" >"$tmp/added"
	git diff-tree -r -z --no-renames --name-only --diff-filter=D "$sha^1" "$sha" -- "$changesets" >"$tmp/deleted"
	while IFS= read -r -d '' path; do
		# A renamed or copied changeset is as old as the one it repeats.
		blob="$(git rev-parse --verify "$sha:$path")"
		repeats="" new=""
		while IFS= read -r -d '' entry; do
			[[ "$entry" == *" $blob"$'\t'*.md ]] || continue
			repeats=true
			new="$new${waiting["${entry#*$'\t'}"]:-}"
		done <"$tmp/before"
		[ -n "$repeats" ] || own=true new=true
		[ -z "$new" ] || brought+=("$path")
	done <"$tmp/added"
	while IFS= read -r -d '' path; do waiting["$path"]=""; done <"$tmp/deleted"
	for path in "${brought[@]}"; do waiting["$path"]=true; done
	[ -z "$own" ] || continue
	[[ "$subject" =~ $title ]] || continue
	kind="${BASH_REMATCH[1]}" what="${BASH_REMATCH[4]}"
	case "$kind${BASH_REMATCH[3]}" in
		feat | *!) bump="minor" ;;
		fix | perf | revert) bump="patch" ;;
		*) continue ;;
	esac
	changeset "$sha" "$bump" "${what^}"
	wrote=$((wrote + 1))
done <"$tmp/merges"

kept=0
git ls-files -z -- "$changesets" >"$tmp/here"
while IFS= read -r -d '' path; do
	if [ -n "${waiting["$path"]:-}" ]; then
		kept=$((kept + 1))
	else
		echo "Leaving out $path, which $last already released."
		rm -- "$path"
	fi
done <"$tmp/here"

if [ $((wrote + kept)) -eq 0 ]; then
	echo "::error::nothing that reaches people changed since $last." >&2
	exit 1
fi
echo "The changes since $last have $((wrote + kept)) changesets: $wrote written from titles, $kept from the merges themselves."
