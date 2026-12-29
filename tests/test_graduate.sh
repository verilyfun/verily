#!/usr/bin/env bash
# Offline tests of what may be released: tool/release_source.sh, which decides
# whether a release ships the code of a commit on main, and
# tool/write_release_notes.sh, which writes its notes.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-graduate-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
	echo "FAIL: $*" >&2
	exit 1
}

# Never read or write the surrounding repository.
while read -r name; do unset "$name"; done < <(compgen -e | grep '^GIT_' || true)
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=Fixture GIT_AUTHOR_EMAIL=fixture@example.invalid
export GIT_COMMITTER_NAME=Fixture GIT_COMMITTER_EMAIL=fixture@example.invalid

commit_all() {
	git add --all
	git commit --quiet --allow-empty -m "$1"
	git rev-parse HEAD
}

on_main() {
	commit_all "$1" >/dev/null
	git update-ref refs/remotes/origin/main HEAD
}
edit() {
	sed "$2" "$1" >"$TMP/edited"
	cat "$TMP/edited" >"$1"
}

# --- Which releases ship the code of main --------------------------------
REPO="$TMP/source"
git init --quiet --initial-branch=main "$REPO"
cd "$REPO"
mkdir -p src .changeset
printf '[package]\nname = "verily_kit"\nversion = "1.0.0"\n\n[dependencies]\nserde = "1.0.0"\n' >Cargo.toml
printf '[[package]]\nname = "leb"\nversion = "1.0.0"\n\n[[package]]\nname = "serde"\nversion = "1.0.9"\n\n[[package]]\nname = "verily_kit"\nversion = "1.0.0"\n' >Cargo.lock
printf '[app]\nversion = "1.0.0"\n\n[serve]\nport = 8184\n' >leptoskit.toml
printf '{\n  "build": 4\n}\n' >build.json
printf 'fn main() {}\n' >src/main.rs
printf -- '---\nverily_kit: patch\n---\n\n# Fix it\n' >.changeset/fix.md
BASE="$(commit_all 'feat: ready to release')"
printf 'fn main() { later() }\n' >src/main.rs
MAIN="$(commit_all 'feat: later')"
git update-ref refs/remotes/origin/main "$MAIN"

# What monochange writes for a cut of BASE.
cut() {
	git checkout --quiet --force --detach "$BASE"
	git clean --quiet -fdx
	edit Cargo.toml '3s/1\.0\.0/1.0.1/'
	edit Cargo.lock '11s/1\.0\.0/1.0.1/'
	edit leptoskit.toml '2s/1\.0\.0/1.0.1/'
	printf '{\n  "build": 5\n}\n' >build.json
	printf '# Changelog\n' >CHANGELOG.md
	rm .changeset/fix.md
	mkdir -p .monochange/releases/abc
	record "$BASE"
}
record() {
	printf '{"version":"1.0.1","cut_base_commit":"%s"}\n' "$1" >.monochange/releases/abc/release.json
}
accepts() {
	local commit="$1" source="$2" what="$3" actual
	actual="$(bash "$ROOT/tool/release_source.sh" "$commit" "${@:4}" 2>&1)" || fail "$what is refused: $actual"
	[ "$actual" = "$source" ] || fail "$what ships $actual, not $source"
}
refuses() {
	local commit="$1" reason="$2" what="$3" actual
	! actual="$(bash "$ROOT/tool/release_source.sh" "$commit" "${@:4}" 2>&1)" || fail "$what is accepted"
	grep -Fq -- "$reason" <<<"$actual" || fail "$what is refused for another reason: $actual"
}

accepts "$BASE" "$BASE" "a commit of main"
cut
CUT="$(commit_all 'chore(release): release v1.0.1')"
accepts "$CUT" "$BASE" "a cut merged as a squash"
git checkout --quiet --detach "$BASE"
git merge --quiet --no-ff -m 'Merge the release' "$CUT"
accepts "$(git rev-parse HEAD)" "$BASE" "a cut merged as a merge commit"

refuses 0000000000000000000000000000000000000000 "is not present" "a missing commit"
git checkout --quiet --orphan elsewhere
refuses "$(commit_all 'unrelated')" "shares no history" "a commit of another history"
git checkout --quiet --force --detach "$BASE"
refuses "$(commit_all 'nothing')" "has no release record" "an empty commit"

change() {
	local reason="$1" what="$2"
	shift 2
	cut
	"$@"
	refuses "$(commit_all "$what")" "$reason" "$what"
}
write() { printf '%b' "$2" >"$1"; }
append() { printf '%b' "$2" >>"$1"; }
change "it changes src/main.rs" "a cut with other code" write src/main.rs 'fn main() { evil() }\n'
change "it changes src/new.rs" "a cut with a new file" write src/new.rs 'evil\n'
change "it changes src/main.rs" "a cut without a file" rm src/main.rs
change "it changes .changeset/run.sh" "a cut with a script among the changesets" write .changeset/run.sh 'evil\n'
change "it changes .changeset/new.md" "a cut with a new changeset" write .changeset/new.md 'evil\n'
change "must be an ordinary file" "a cut with an executable" chmod +x build.json
change "must be an ordinary file" "a cut with a link" ln -sf /etc/passwd CHANGELOG.md
change "Cargo.toml may only change its version" "a cut with another dependency" edit Cargo.toml 's/serde = "1.0.0"/serde = "2.0.0"/'
change "Cargo.toml may only change its version" "a cut with a build script" append Cargo.toml '[lib]\npath = "evil.rs"\n'
change "Cargo.lock may only change its version" "a cut with another locked dependency" edit Cargo.lock 's/1\.0\.9/1.0.8/'
change "Cargo.lock may only change its version" "a cut with the new version for another package too" edit Cargo.lock '3s/1\.0\.0/1.0.1/'
change "Cargo.lock may only change its version" "a cut that leaves the lock behind" git checkout --quiet "$BASE" -- Cargo.lock
change "leptoskit.toml may only change its version" "a cut with a second version" append leptoskit.toml 'version = "1.0.1"\n'
change "leptoskit.toml may only change its version" "a cut with other settings" edit leptoskit.toml 's/8184/9999/'
change "[app].version must change" "a cut without a new version" git checkout --quiet "$BASE" -- leptoskit.toml
change "the build number must grow" "a cut with the old build number" write build.json '{"build": 4}\n'
change "build.json must contain a single positive integer build field" "a cut with a build number that isn't one" write build.json '{"build": "5"}\n'
change "build.json must contain a single positive integer build field" "a cut with more in build.json" write build.json '{"build": 5, "x": 1}\n'
change "build.json must contain a single positive integer build field" "a cut with two build numbers" write build.json '{"build": 5}\n{"build": 5, "x": 1}\n'
change "build.json must contain a single positive integer build field" "a cut with two build numbers, the good one last" write build.json '{"build": 5, "x": 1}\n{"build": 5}\n'
change "doesn't describe a cut" "a cut with two records in one file" append .monochange/releases/abc/release.json "{\"version\":\"1.0.1\",\"cut_base_commit\":\"$BASE\"}\\n"
change "doesn't describe a cut" "a cut that names another commit" record "$MAIN"
change "doesn't describe a cut" "a release that was brought back to main" \
	write .monochange/releases/abc/release.json "{\"version\":\"1.0.1\",\"cut_base_commit\":\"$BASE\",\"synced_from_commit\":\"$CUT\"}\\n"
two_records() {
	mkdir -p .monochange/releases/def
	cp .monochange/releases/abc/release.json .monochange/releases/def/
}
change "more than one release record" "a cut with two records" two_records

git tag v1.0.1 "$CUT"
accepts "$CUT" "$BASE" "a cut with its own tag"
cut
printf 'Other notes\n' >>CHANGELOG.md
refuses "$(commit_all 'again')" "v1.0.1 already has the build number 5" "a second release with the same build number"

git tag --delete v1.0.1 >/dev/null
git checkout --quiet --force --detach "$CUT"
printf 'fn main() { stray() }\n' >src/main.rs
git tag v1.0.9 "$(commit_all 'stray')"
accepts "$CUT" "$BASE" "a cut while a stray tag has its build number"
git checkout --quiet --force --detach "$MAIN"
printf '{\n  "build": 5\n}\n' >build.json
SYNCED="$(commit_all 'chore: raise the build number')"
git update-ref refs/remotes/origin/main "$SYNCED"
git tag v1.0.8 "$SYNCED"
accepts "$CUT" "$BASE" "a cut while a stray tag on main has its build number"
refuses "$CUT" "its version is 1.0.1, not that of v1.0.2" "a cut under another tag" v1.0.2
accepts "$CUT" "$BASE" "a cut under its own tag" v1.0.1
refuses "$SYNCED" "is no release: its version is 1.0.0, not that of v1.0.8" "a commit of main under a stray tag" v1.0.8
git tag --delete v1.0.8 v1.0.9 >/dev/null

# A release can also be a commit of main that somebody tagged.
git tag v1.0.1 "$CUT"
accepts "$SYNCED" "$SYNCED" "a commit of main with the build number of the last release"
edit leptoskit.toml '2s/1\.0\.0/1.1.0/'
TAGGED="$(commit_all 'chore: raise the version')"
git update-ref refs/remotes/origin/main "$TAGGED"
accepts "$TAGGED" "$TAGGED" "a commit of main before it is a release"
git tag v1.1.0 "$TAGGED"
refuses "$TAGGED" "v1.0.1 already has the build number 5" "a tagged commit of main with a used build number"
refuses "$TAGGED" "v1.0.1 already has the build number 5" "the same under its own tag" v1.1.0
accepts "$CUT" "$BASE" "a release whose build number a later one repeats" v1.0.1
git tag --delete v1.0.1 >/dev/null
accepts "$TAGGED" "$TAGGED" "a tagged commit of main with a new build number" v1.1.0
edit leptoskit.toml '2s/$/ # next/'
UNREADABLE="$(commit_all 'chore: explain the version')"
git update-ref refs/remotes/origin/main "$UNREADABLE"
git tag --force v1.1.0 "$UNREADABLE" >/dev/null
refuses "$UNREADABLE" "must hold [app].version as a stable X.Y.Z" "a tagged commit of main with a version that can't be read"
git tag --delete v1.1.0 >/dev/null
git update-ref refs/remotes/origin/main "$MAIN"

# --- Which commit is released --------------------------------------------
# Runs the workflow's own step, with a GitHub that knows only STAGED.
awk '/name: Find the commit that staging ran/ { step = 1 }
	step && /^      - name: Write the notes/ { exit }
	body { sub(/^          /, ""); print }
	step && /^        run: \|/ { body = 1 }' "$ROOT/.github/workflows/graduate.yml" >"$TMP/find.sh"
grep -Fq 'git rev-list --first-parent' "$TMP/find.sh" || fail "graduate.yml lost the step that finds the commit"
mkdir "$TMP/bin"
cat >"$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
sha="${2#repos/verilyfun/verily/commits/}"
sha="${sha%%/*}"
[ "$sha" != "${UNREACHABLE:-}" ] || { echo "gh: HTTP 502" >&2; exit 1; }
[ "$sha" != "${STAGED:-}" ] || echo success
EOF
chmod +x "$TMP/bin/gh"
find_commit() {
	git checkout --quiet --force --detach "$MAIN"
	PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=verilyfun/verily GITHUB_STEP_SUMMARY=/dev/null COMMIT="$1" \
		bash -eo pipefail "$TMP/find.sh" 2>&1
}
finds() {
	local output
	output="$(find_commit "$1")" || fail "$3 is refused: $output"
	[ "$(git rev-parse HEAD)" = "$2" ] || fail "$3 releases another commit: $output"
}
finds_none() {
	local output
	! output="$(find_commit "$1")" || fail "$3 is released"
	grep -Fq -- "$2" <<<"$output" || fail "$3 is refused for another reason: $output"
}
STAGED="$MAIN" finds "" "$MAIN" "the newest commit, which staging ran"
STAGED="$BASE" finds "" "$BASE" "the newest commit that staging ran"
STAGED="$BASE" finds "$BASE" "$BASE" "a commit asked for"
STAGED="$BASE" finds_none "$MAIN" "staging never ran" "a commit that staging didn't run"
STAGED="$CUT" finds_none "$CUT" "is not a commit of main" "a commit beside main"
finds_none "" "none of the last 50" "a commit when staging ran none"
STAGED="$BASE" UNREACHABLE="$MAIN" finds_none "" "didn't say whether staging ran $MAIN" "an older commit while GitHub fails"
STAGED="$BASE" UNREACHABLE="$BASE" finds_none "$BASE" "didn't say whether staging ran" "a commit asked for while GitHub fails"

# --- The notes of a release ----------------------------------------------
REPO="$TMP/notes"
git init --quiet --initial-branch=main "$REPO"
cd "$REPO"
! output="$(bash "$ROOT/tool/write_release_notes.sh" 2>&1)" || fail "notes are written without knowing main"
grep -Fq "origin/main was not fetched" <<<"$output" || fail "unexpected: $output"
printf '[app]\nversion = "1.0.0"\n' >leptoskit.toml
printf '{\n  "build": 1\n}\n' >build.json
on_main 'feat: start'
bash "$ROOT/tool/write_release_notes.sh" >/dev/null
[ "$(cat .changeset/*.md)" = "$(printf -- '---\nverily_kit: minor\n---\n\n# The first release')" ] ||
	fail "the first release has other notes: $(cat .changeset/*.md)"
git clean --quiet -fdx
git tag v1.0.0

on_main 'docs: explain it (#1)'
on_main 'Merge something'
! output="$(bash "$ROOT/tool/write_release_notes.sh" 2>&1)" || fail "a release without changes is accepted"
grep -Fq "nothing that reaches people changed since v1.0.0" <<<"$output" || fail "unexpected: $output"

on_main 'feat(create): say what is next (#2)'
on_main 'fix: keep the name (#3)'
on_main 'refactor(api)!: drop the old address (#4)'
git tag v9.9.9 "$(git commit-tree -p HEAD -m 'stray' 'HEAD^{tree}')"
git tag v9.9.8 HEAD
grep -Fq "since v1.0.0 have 3 changesets: 3 written from titles, 0 from" <<<"$(bash "$ROOT/tool/write_release_notes.sh")" ||
	fail "every change needs a changeset"
written="$(cat .changeset/*.md)"
for expected in '# Say what is next (#2)' '# Keep the name (#3)' '# Drop the old address (#4)'; do
	grep -Fxq -- "$expected" <<<"$written" || fail "the notes lack [$expected]"
done
[ "$(grep -Fxc 'verily_kit: minor' <<<"$written")" = 2 ] || fail "a feature and a breaking change are minor releases"
[ "$(grep -Fxc 'verily_kit: patch' <<<"$written")" = 1 ] || fail "a fix is a patch release"
git clean --quiet -fdx

# A merge that brings a changeset keeps it, and the others get theirs.
note() {
	mkdir -p .changeset
	printf -- '---\nverily_kit: %s\n---\n\n# %s\n' "$2" "$3" >".changeset/$1.md"
}
notes() { grep -h '^# ' .changeset/*.md | sort | paste -sd'|' -; }
note camera major 'Scan codes with a new camera'
on_main 'feat(android): a new camera (#5)'
note store patch 'List the app in another store'
on_main 'ci: another store (#6)'
output="$(bash "$ROOT/tool/write_release_notes.sh")"
grep -Fq "since v1.0.0 have 5 changesets: 3 written from titles, 2 from the merges themselves" <<<"$output" ||
	fail "unexpected: $output"
[ "$(notes)" = "# Drop the old address (#4)|# Keep the name (#3)|# List the app in another store|# Say what is next (#2)|# Scan codes with a new camera" ] ||
	fail "the notes are: $(notes)"
[ "$(git status --porcelain | grep -vc '^??')" = 0 ] || fail "the changesets of the merges must stay as they are"
git clean --quiet -fdx

# The next release leaves out what this one said, though main still holds it.
edit leptoskit.toml '2s/1\.0\.0/1.1.0/'
printf '{\n  "build": 2\n}\n' >build.json
on_main 'chore(release): a release tagged on main'
git tag v1.1.0
! output="$(bash "$ROOT/tool/write_release_notes.sh" 2>&1)" || fail "changesets of the last release make another one"
grep -Fq "nothing that reaches people changed since v1.1.0" <<<"$output" || fail "unexpected: $output"
git reset --quiet --hard
sed 's/new camera/better camera/' .changeset/camera.md >"$TMP/edited"
cat "$TMP/edited" >.changeset/camera.md
on_main 'docs: reword a released note (#7)'
on_main 'fix: keep the light on (#8)'
output="$(bash "$ROOT/tool/write_release_notes.sh")"
grep -Fq "Leaving out .changeset/store.md, which v1.1.0 already released." <<<"$output" || fail "unexpected: $output"
[ "$(notes)" = "# Keep the light on (#8)" ] || fail "the notes are: $(notes)"
git reset --quiet --hard
git clean --quiet -fdx

# A new name makes no new note, neither for one of the last release nor for one
# that waits for this one, and the merge that renames it keeps its title.
git mv .changeset/store.md .changeset/shop.md
on_main 'fix: a name for the shop (#81)'
note sound patch 'Hear the shutter'
on_main 'fix(android): hear the shutter (#82)'
git mv .changeset/sound.md .changeset/shutter.md
on_main 'fix: a name for the sound (#83)'
output="$(bash "$ROOT/tool/write_release_notes.sh")"
grep -Fq "Leaving out .changeset/shop.md, which v1.1.0 already released." <<<"$output" || fail "unexpected: $output"
[ "$(notes)" = "# A name for the shop (#81)|# A name for the sound (#83)|# Hear the shutter|# Keep the light on (#8)" ] || fail "the notes are: $(notes)"
git reset --quiet --hard "HEAD~3"
git clean --quiet -fdx

# A note that was taken back leaves its name to anyone, also to a released one.
# A file that is no changeset makes none old.
note light patch 'Hold the light still'
cp .changeset/light.md .changeset/draft.txt
on_main 'fix: hold the light still (#84)'
git rm --quiet .changeset/light.md
on_main 'revert: hold the light still (#85)'
git mv .changeset/store.md .changeset/light.md
on_main 'docs: a name for the store (#86)'
note steady patch 'Hold the light still'
on_main 'fix: hold the light still again (#87)'
output="$(bash "$ROOT/tool/write_release_notes.sh")"
grep -Fq "Leaving out .changeset/light.md, which v1.1.0 already released." <<<"$output" || fail "unexpected: $output"
[ "$(notes)" = "# Hold the light still|# Hold the light still (#85)|# Keep the light on (#8)" ] || fail "the notes are: $(notes)"
git reset --quiet --hard "HEAD~4"
git update-ref refs/remotes/origin/main HEAD
git clean --quiet -fdx

# Once the sync took them away, the same name may come back with a new note, and
# the same words too.
git rm --quiet .changeset/camera.md .changeset/store.md
on_main 'chore(release): bring the release back to main (#9)'
note again patch 'List the app in another store'
on_main 'fix: another store again (#91)'
note camera patch 'Focus faster'
on_main 'fix(android): focus faster (#10)'
bash "$ROOT/tool/write_release_notes.sh" >/dev/null
[ "$(notes)" = "# Focus faster|# Keep the light on (#8)|# List the app in another store" ] || fail "the notes are: $(notes)"
git clean --quiet -fdx

# The first release says so, beside what the merges said, whatever they called it.
git tag --list | xargs git tag -d >/dev/null
note first-release major 'Everything is new'
on_main 'docs: write the first notes (#11)'
bash "$ROOT/tool/write_release_notes.sh" >/dev/null
[ "$(notes)" = "# Everything is new|# Focus faster|# List the app in another store|# The first release" ] || fail "the notes are: $(notes)"
[ -z "$(git status --porcelain --untracked-files=no)" ] || fail "a note was written over a changeset"

echo "graduate tests passed"
