#!/usr/bin/env bash
# Writes one changeset for each merge since the last release, from its title,
# so a release needs no notes prepared by hand.
#
# A merge that added a changeset of its own keeps that one instead. Changesets
# of the last release go: `main` holds them until its sync is merged. Merges
# that only touch docs, tests or tooling are left out. Fails when nothing that
# reaches people changed.
#
# Usage: tool/write_release_notes.sh   (in a checkout of the commit to release,
# with `main` fetched as `origin/main`)
set -euo pipefail

export LC_ALL=C

source="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release_source.sh"
cd "$(git rev-parse --show-toplevel)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

changesets=(':(glob).changeset/*.md' ':(exclude).changeset/README.md')
changeset() {
	mkdir -p .changeset
	printf -- '---\nverily_kit: %s\n---\n\n# %s\n' "$2" "$3" >".changeset/$1.md"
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
: >"$tmp/added"
git log --first-parent --reverse --format='%h %s' "$last..HEAD" >"$tmp/merges"
while read -r sha subject; do
	git diff-tree -r -z --no-renames --name-only --diff-filter=A "$sha^1" "$sha" -- "${changesets[@]}" >"$tmp/own"
	if [ -s "$tmp/own" ]; then
		cat "$tmp/own" >>"$tmp/added"
		continue
	fi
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
git ls-files -z -- "${changesets[@]}" >"$tmp/here"
while IFS= read -r -d '' path; do
	if grep -Fxzq -- "$path" "$tmp/added"; then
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
