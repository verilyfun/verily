#!/usr/bin/env bash
# Run the real signing readiness workflow and CI check against offline fixtures.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
READINESS="$ROOT/.github/workflows/signing-readiness.yml"
CI="$ROOT/.github/workflows/ci.yml"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-signing-readiness.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
	echo "FAIL: $*" >&2
	exit 1
}
need() {
	case "$1" in
	*"$2"*) ;;
	*) fail "$3: missing [$2]" ;;
	esac
}
forbid() {
	case "$1" in
	*"$2"*) fail "$3: unexpected [$2]" ;;
	esac
}
job_block() {
	awk -v job="$2" '
		$0 == "  " job ":" { on = 1; print; next }
		on && /^  [A-Za-z0-9_-]+:/ { exit }
		on && /^  #/ { exit }
		on { print }
	' "$1"
}
run_block() {
	awk -v marker="- name: $2" '
		!found && index($0, marker) { found = 1; next }
		found && !in_run && /^ *run: \|/ { in_run = 1; next }
		in_run {
			if ($0 ~ /^ *$/) { print ""; next }
			match($0, /^ */)
			if (!indent) indent = RLENGTH
			if (RLENGTH < indent) exit
			print substr($0, indent + 1)
		}
	' "$1"
}

for path in "$READINESS" "$CI"; do
	[[ -f $path ]] || fail "missing $path"
done

# ---------------------------------------------------------------------------
# Readiness workflow: main only, no permissions, booleans only.
# ---------------------------------------------------------------------------
workflow="$(grep -v '^ *#' "$READINESS")"
triggers="$(awk '/^on:/ { on = 1; next } on && /^[a-z]/ { exit } on && NF' <<<"$workflow")"
[[ $triggers == $'  push:\n    branches: [main]\n  workflow_dispatch:' ]] ||
	fail "readiness must run only on main pushes and manual dispatch"
need "$workflow" $'\npermissions: {}\n' "no token permissions"
[[ $(grep -c 'permissions:' <<<"$workflow") == 1 ]] || fail "jobs must not add permissions"
for bad in "uses:" "outputs:" "GITHUB_OUTPUT" "GITHUB_ENV" "github.token" "continue-on-error" \
	"set -x" "toJSON" "secrets: inherit" "monosecret"; do
	forbid "$workflow" "$bad" "readiness workflow"
done

boolean="\${{ secrets.OP_SERVICE_ACCOUNT_TOKEN != '' }}"
[[ $(grep -c 'secrets\.' <<<"$workflow") == 3 ]] || fail "one presence check per job"
while IFS= read -r line; do
	[[ $line =~ ^\ +(TOKEN|FALLBACK)_PRESENT:\ (.*)$ && ${BASH_REMATCH[2]} == "$boolean" ]] ||
		fail "secrets may only be read as a presence boolean: $line"
done < <(grep 'secrets\.' <<<"$workflow")

jobs="$(awk '/^jobs:/ { on = 1; next } on && /^  [a-z-]+:$/ { sub(/:$/, ""); print $1 }' <<<"$workflow" | paste -sd, -)"
[[ $jobs == no-fallback,android-play,ios ]] || fail "unexpected jobs: $jobs"
for job in ${jobs//,/ }; do
	block="$(job_block "$READINESS" "$job")"
	need "$block" "github.repository == 'verilyfun/verily' && github.ref == 'refs/heads/main'" "$job main guard"
	need "$block" "(github.event_name == 'push' || github.event_name == 'workflow_dispatch')" "$job event guard"
	forbid "$block" "always()" "$job"
	forbid "$block" "cancelled()" "$job"
	forbid "$block" "failure()" "$job"
done

fallback="$(job_block "$READINESS" no-fallback)"
forbid "$fallback" "environment:" "fallback check must be environment-free"
for spec in android-play:android-play-aab:android-store ios:ios-store:ios-store; do
	IFS=: read -r job environment signer <<<"$spec"
	block="$(job_block "$READINESS" "$job")"
	need "$block" $'\n    needs: no-fallback\n' "$job fallback dependency"
	need "$block" $'\n    environment: '"$environment"$'\n' "$job environment"
	grep -Fq "name: $environment" "$ROOT/.github/workflows/$signer.yml" ||
		fail "$environment is not a signing environment in $signer.yml"
done

check_presence() {
	local name="$1" variable="$2" value="$3" expected="$4" script status=0
	script="$(run_block "$READINESS" "$name")"
	[[ -n $script ]] || fail "could not extract step $name"
	env "$variable=$value" bash -c "$script" >"$TMP/log" 2>&1 || status=$?
	if [[ $expected == pass ]]; then
		[[ $status == 0 ]] || fail "$name with '$value' should pass"
	else
		[[ $status != 0 ]] || fail "$name with '$value' should fail"
		grep -q '^::error::' "$TMP/log" || fail "$name needs a clear error"
	fi
}
check_presence "Require no repository or organization fallback" FALLBACK_PRESENT false pass
check_presence "Require no repository or organization fallback" FALLBACK_PRESENT true fail
check_presence "Require no repository or organization fallback" FALLBACK_PRESENT '' fail
for environment in android-play-aab ios-store; do
	check_presence "Require the $environment token" TOKEN_PRESENT true pass
	check_presence "Require the $environment token" TOKEN_PRESENT false fail
	check_presence "Require the $environment token" TOKEN_PRESENT '' fail
done

# ---------------------------------------------------------------------------
# CI static contract.
# ---------------------------------------------------------------------------
check="$(job_block "$CI" signing-readiness)"
need "$check" $'\n    name: Store signing readiness\n' "stable check name"
need "$check" $'\n    permissions:\n      actions: read\n      contents: read\n    steps:\n' "minimal permissions"
for bad in "uses:" "secrets." "environment:" "continue-on-error" "write" $'\n    if:' $'\n    needs:' $'\n        if:'; do
	forbid "$check" "$bad" "CI check"
done
need "$check" "PR_BASE_REF: \${{ github.event.pull_request.base.ref }}" "PR base branch"
need "$check" "PR_BASE_SHA: \${{ github.event.pull_request.base.sha }}" "PR base commit"
need "$check" "PR_HEAD_SHA: \${{ github.event.pull_request.head.sha }}" "PR head commit"
need "$check" "PR_HEAD_REPO: \${{ github.event.pull_request.head.repo.full_name }}" "PR head repo"
need "$(cat "$CI")" $'\n  pull_request:\n  workflow_dispatch:\n' "both PR event paths"

run_block "$CI" "require signing readiness for the release base commit" >"$TMP/check.sh"
[[ -s $TMP/check.sh ]] || fail "could not extract the CI check"
forbid "$(cat "$TMP/check.sh")" "\${{" "no expression interpolation in the script"
sed -e 's/{1\.\.61}/{1..3}/' -e 's/attempt <= 60/attempt <= 2/' "$TMP/check.sh" >"$TMP/short.sh"
[[ $(diff "$TMP/check.sh" "$TMP/short.sh" | grep -c '^>') == 2 ]] || fail "could not shorten the wait bound"
for job in ${jobs//,/ }; do
	name="$(job_block "$READINESS" "$job" | sed -n 's/^    name: //p')"
	grep -Fq "'$name'" "$TMP/check.sh" || fail "CI does not require job '$name'"
done

# ---------------------------------------------------------------------------
# CI readiness check fixtures.
# ---------------------------------------------------------------------------
export FIXTURE="$TMP/fixture"
mkdir -p "$TMP/bin" "$FIXTURE"
cat >"$TMP/bin/gh" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FIXTURE/calls"
[[ ! -f $FIXTURE/api-error || $* != *"$(cat "$FIXTURE/api-error")"* ]] || {
	printf 'RAW_GH_ERROR\n' >&2
	exit 1
}
for arg in "$@"; do
	case "$arg" in
	repos/*/contents/*\?ref=*)
		repo="${arg#repos/}"
		repo="${repo%%/contents/*}"
		rest="${arg#*/contents/}"
		path="${rest%%\?ref=*}"
		ref="${rest#*\?ref=}"
		file="$FIXTURE/contents/$repo/$ref/$path"
		if [ ! -f "$file" ]; then
			printf 'not found\n' >&2
			exit 1
		fi
		jq -n --rawfile c "$file" '{type:"file", encoding:"base64", content:($c|@base64)}'
		exit 0
		;;
	repos/*/pulls/*/files*)
		cat "$FIXTURE/pr-files"
		exit 0
		;;
	repos/*/compare/main...*)
		cat "$FIXTURE/compare"
		exit 0
		;;
	repos/verilyfun/verily/git/commits/*)
		cat "$FIXTURE/base-commit"
		exit 0
		;;
	repos/verilyfun/verily/git/trees/*)
		cat "$FIXTURE/tree"
		exit 0
		;;
	repos/verilyfun/verily/git/ref/heads/main)
		cat "$FIXTURE/main"
		exit 0
		;;
	repos/verilyfun/verily/actions/workflows/signing-readiness.yml/runs*)
		cat "$FIXTURE/runs"
		exit 0
		;;
	repos/verilyfun/verily/actions/runs/*/jobs*)
		cat "$FIXTURE/jobs"
		exit 0
		;;
	esac
done
echo "unexpected API call: $*" >&2
exit 2
MOCK
cat >"$TMP/bin/sleep" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
echo "$1" >>"$FIXTURE/sleeps"
for file in runs main; do
	[[ ! -f $FIXTURE/later-$file ]] || mv "$FIXTURE/later-$file" "$FIXTURE/$file"
done
MOCK
chmod +x "$TMP/bin/gh" "$TMP/bin/sleep"

HEAD_COMMIT=1111111111111111111111111111111111111111
BASE_COMMIT=2222222222222222222222222222222222222222
OTHER_COMMIT=3333333333333333333333333333333333333333

make_snapshot() {
	local repo="$1" sha="$2" version="$3" build="$4"
	local dir="$FIXTURE/contents/$repo/$sha"
	mkdir -p "$dir"
	cat >"$dir/Cargo.toml" <<EOF
[package]
name = "verily_kit"
version = "$version"
edition = "2024"
EOF
	cat >"$dir/leptoskit.toml" <<EOF
[app]
name = "verily_kit"
version = "$version"
platforms = ["web", "ios", "android"]

[native]
package_id = "fun.verily.app"
EOF
	cat >"$dir/Cargo.lock" <<EOF
# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "verily_kit"
version = "$version"

[[package]]
name = "verily_kit_app"
version = "0.1.0"
EOF
	printf '{\n  "build": %s\n}\n' "$build" >"$dir/build.json"
	mkdir -p "$dir/.github/workflows"
	printf 'name: signing-readiness\n' >"$dir/.github/workflows/signing-readiness.yml"
}
base_tree_fixture() {
	local has_build="$1" has_readiness="$2"
	jq -n --argjson build "$has_build" --argjson readiness "$has_readiness" '
		{sha: "4444444444444444444444444444444444444444", truncated: false, tree:
			([{path: "Cargo.toml", type: "blob"},
			  {path: "Cargo.lock", type: "blob"},
			  {path: "leptoskit.toml", type: "blob"}]
			 + (if $build then [{path: "build.json", type: "blob"}] else [] end)
			 + (if $readiness then [{path: ".github/workflows/signing-readiness.yml", type: "blob"}] else [] end))
		}' >"$FIXTURE/tree"
}
run() {
	jq -cn --arg sha "$BASE_COMMIT" --argjson number "$1" --arg status "$2" --arg conclusion "$3" '
		{id: 12, head_sha: $sha, head_branch: "main", event: "push",
		 path: ".github/workflows/signing-readiness.yml",
		 repository: {full_name: "verilyfun/verily"},
		 head_repository: {full_name: "verilyfun/verily"},
		 status: $status, conclusion: (if $conclusion == "null" then null else $conclusion end),
		 run_number: $number, run_attempt: 1,
		 run_started_at: "2026-01-01T00:0\($number):00Z"}' | jq -c "${4:-.}"
}
runs() {
	jq -s '{workflow_runs: .}' >"$FIXTURE/${1:-runs}"
}
job_names=(
	'Reject inherited signing token'
	'Android Play signing token present'
	'iOS signing token present'
)
jobs_fixture() {
	printf '%s\n' "${job_names[@]}" | jq -R --arg sha "$BASE_COMMIT" \
		'{name: ., head_sha: $sha, status: "completed", conclusion: "success"}' |
		jq -s '{jobs: .}' >"$FIXTURE/jobs"
}
reset() {
	rm -rf "$FIXTURE"; mkdir -p "$FIXTURE"
	touch "$FIXTURE/calls" "$FIXTURE/sleeps"
	jq -n --arg base "$BASE_COMMIT" '{object: {sha: $base}}' >"$FIXTURE/main"
	jq -n --arg base "$BASE_COMMIT" '{merge_base_commit: {sha: $base}}' >"$FIXTURE/compare"
	jq -n '{tree: {sha: "4444444444444444444444444444444444444444"}}' >"$FIXTURE/base-commit"
	base_tree_fixture true true
	printf 'Cargo.toml\n' >"$FIXTURE/pr-files"
	make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 1
	make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.1.0 1
	run 1 completed success | runs
	jobs_fixture
}
event_pr() {
	export GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/9/merge GITHUB_SHA="$HEAD_COMMIT"
	export PR_NUMBER=9 PR_BASE_REF=main PR_BASE_SHA="$BASE_COMMIT"
	export PR_HEAD_SHA="$HEAD_COMMIT" PR_HEAD_REPO=verilyfun/verily
}
event_dispatch() {
	export GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF="$1" GITHUB_SHA="$HEAD_COMMIT"
	export PR_NUMBER='' PR_BASE_REF='' PR_BASE_SHA='' PR_HEAD_SHA='' PR_HEAD_REPO=''
}
check_run() {
	env PATH="$TMP/bin:$PATH" GH_TOKEN=synthetic FIXTURE="$FIXTURE" \
		bash "$TMP/short.sh" >"$TMP/log" 2>&1
}
passes() {
	check_run || {
		cat "$TMP/log" >&2
		fail "$1 should pass"
	}
}
rejects() {
	if check_run; then
		cat "$TMP/log" >&2
		fail "$1 should fail"
	fi
	grep -Fq -- "$2" "$TMP/log" || {
		cat "$TMP/log" >&2
		fail "$1: expected [$2]"
	}
}
set_ready_release_change() {
	make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 9
	make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 10
	printf 'Cargo.toml\nCargo.lock\nleptoskit.toml\nbuild.json\n' >"$FIXTURE/pr-files"
}

# Skip paths that never inspect release versions.
reset
event_push() { export GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main GITHUB_SHA="$HEAD_COMMIT"; }
event_push
passes "push to main"
[[ ! -s $FIXTURE/calls ]] || fail "push to main must not call the API"

reset
event_dispatch refs/heads/main
passes "dispatch on main"
[[ ! -s $FIXTURE/calls ]] || fail "dispatch on main must not call the API"

reset
event_dispatch refs/heads/feature
printf 'README.md\n' >"$FIXTURE/pr-files"
passes "dispatch on feature branch with unchanged release metadata"
grep -Fq 'No app version or build counter change' "$TMP/log" ||
	fail "unchanged dispatch must explain no release metadata change"

# Ordinary PRs pass; formatting-only release file changes do not require readiness.
reset
event_pr
printf 'README.md\n' >"$FIXTURE/pr-files"
passes "ordinary PR"
grep -Fq 'No release version, build or readiness files changed' "$TMP/log" ||
	fail "ordinary PR must skip release file inspection"
! grep -Fq 'signing-readiness.yml/runs' "$FIXTURE/calls" ||
	fail "ordinary PR must not query readiness runs"
grep -Fq -- '--paginate --jq .[].filename' "$FIXTURE/calls" ||
	fail "PR check must list changed files safely"

reset
event_pr
passes "release file touched but version/build unchanged"
grep -Fq 'No app version or build counter change' "$TMP/log" ||
	fail "unchanged metadata must skip readiness"
! grep -Fq 'signing-readiness.yml/runs' "$FIXTURE/calls" ||
	fail "unchanged metadata must not query readiness runs"

# Multi-commit PR version bump with timestamp comments, monotonic build, readiness.
reset
event_pr
set_ready_release_change
printf '# formatting comment\n' >>"$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/Cargo.toml"
passes "multi-commit release PR with ready evidence"
grep -Fq 'Validity is not checked' "$TMP/log" || fail "success must not claim validity"
grep -Fq "signing-readiness.yml/runs?head_sha=$BASE_COMMIT" "$FIXTURE/calls" ||
	fail "readiness must be checked for current main"
! grep -Fq "/git/commits/$HEAD_COMMIT" "$FIXTURE/calls" ||
	fail "must not infer the release base from head parents"

# Numeric comparison: 9 -> 10 must pass, 10 -> 9 must fail.
reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 10
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.1.0 9
rejects "build-only decrease" "must increase monotonically"
reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 10
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 9
rejects "version bump with decreased build" "must increase build.json"
reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 9
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 10
passes "version bump build 9 to 10"

reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 10
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 11
passes "version bump build 10 to 11"

reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 10
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 10
rejects "version bump with same build" "must increase build.json"

reset
event_pr
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 10
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.1.0 11
passes "manual build-only increase with readiness"

# Base safety and metadata validation.
reset
event_pr
set_ready_release_change
jq -n --arg sha "$OTHER_COMMIT" '{object: {sha: $sha}}' >"$FIXTURE/main"
rejects "stale release base" "is not current main"
! grep -Fq 'signing-readiness.yml/runs' "$FIXTURE/calls" ||
	fail "stale base must fail before querying readiness"

reset
event_pr
set_ready_release_change
PR_BASE_REF=release
rejects "release PR against another base" "must target main"

# A pull request stacked on another one may touch the files without releasing.
reset
event_pr
PR_BASE_REF=feat/below
passes "stacked PR without a version change"

# A release cut stays at the main commit it froze while main moves on.
set_frozen_cut() {
	reset
	event_pr
	set_ready_release_change
	PR_BASE_REF=release/v0.2.0
	jq -n --arg sha "$OTHER_COMMIT" '{object: {sha: $sha}}' >"$FIXTURE/main"
}
set_frozen_cut
passes "release cut behind main"
grep -Fq "compare/main...$BASE_COMMIT" "$FIXTURE/calls" ||
	fail "a cut's base must be looked up on main"
grep -Fq "signing-readiness.yml/runs?head_sha=$BASE_COMMIT" "$FIXTURE/calls" ||
	fail "a cut needs the readiness of the commit it froze"

set_frozen_cut
jq -n --arg sha "$OTHER_COMMIT" '{merge_base_commit: {sha: $sha}}' >"$FIXTURE/compare"
rejects "release cut from a commit off main" "is not a commit of main"

set_frozen_cut
printf '{}' >"$FIXTURE/compare"
rejects "malformed comparison of a cut" "could not compare the release base with main"

set_frozen_cut
PR_BASE_REF=release/v0.3.0
rejects "release cut on another version's branch" "must target main, or release/v0.2.0"

set_frozen_cut
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 9
rejects "release cut that repeats a build number" "must increase build.json"

set_frozen_cut
run 1 completed failure | runs
rejects "release cut from a commit that wasn't ready" "did not succeed"

reset
event_pr
set_ready_release_change
rm "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/build.json"
rejects "missing head metadata" "could not fetch pull request release metadata"

reset
event_pr
set_ready_release_change
printf '{"build":0}\n' >"$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/build.json"
rejects "invalid head metadata" "pull request release metadata is invalid"

reset
event_pr
set_ready_release_change
printf 'not-json' >"$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/build.json"
rejects "malformed head build" "pull request release metadata is invalid"

reset
event_pr
set_ready_release_change
rm "$FIXTURE/contents/verilyfun/verily/$BASE_COMMIT/leptoskit.toml"
rejects "missing base metadata" "could not fetch trusted base release metadata"

reset
event_pr
set_ready_release_change
echo 'pull' >"$FIXTURE/api-error"
rejects "PR files API failure" "could not list pull request files"
! grep -Fq 'RAW_GH_ERROR' "$TMP/log" || fail "raw API failure leaked"

reset
event_pr
make_snapshot other/fork "$HEAD_COMMIT" 0.2.0 10
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 9
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.1.0 9
PR_HEAD_REPO=other/fork
passes "fork release PR with safe head repo fetch"

# Actual origin/main base fixture: b14070c has no build.json and no
# signing-readiness workflow yet. Bootstrap is allowed only for the first
# build 1 with unchanged synchronized manifests.
ACTUAL_BASE=b14070c6042bc8bb7655d8c541efa35b63615288
setup_actual_base_bootstrap() {
	local head_version="${1:-0.1.0}" head_build="${2:-1}"
	reset
	event_pr
	PR_BASE_SHA="$ACTUAL_BASE"
	export PR_BASE_SHA
	jq -n --arg sha "$ACTUAL_BASE" '{object: {sha: $sha}}' >"$FIXTURE/main"
	jq -n --arg sha "$ACTUAL_BASE" '{merge_base_commit: {sha: $sha}}' >"$FIXTURE/compare"
	make_snapshot verilyfun/verily "$ACTUAL_BASE" 0.1.0 1
	rm -f "$FIXTURE/contents/verilyfun/verily/$ACTUAL_BASE/build.json" \
		"$FIXTURE/contents/verilyfun/verily/$ACTUAL_BASE/.github/workflows/signing-readiness.yml"
	base_tree_fixture false false
	make_snapshot verilyfun/verily "$HEAD_COMMIT" "$head_version" "$head_build"
	printf 'build.json\n.github/workflows/signing-readiness.yml\n' >"$FIXTURE/pr-files"
}

setup_actual_base_bootstrap
passes "actual origin/main bootstrap fixture"
grep -Fq 'Bootstrap release metadata accepted' "$TMP/log" ||
	fail "bootstrap pass must explain the one-time bootstrap"
! grep -Fq 'signing-readiness.yml/runs' "$FIXTURE/calls" ||
	fail "bootstrap must not require a readiness run that cannot exist yet"

setup_actual_base_bootstrap 0.1.0 2
rejects "bootstrap with build 2" "bootstrap requires build.json build 1"

setup_actual_base_bootstrap 0.2.0 1
rejects "bootstrap with version change" "bootstrap requires unchanged app version"

setup_actual_base_bootstrap
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/build.json"
rejects "bootstrap missing head build.json" "could not fetch pull request release metadata"

setup_actual_base_bootstrap
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/.github/workflows/signing-readiness.yml"
rejects "bootstrap missing head readiness workflow" "could not fetch pull request signing-readiness workflow"

setup_actual_base_bootstrap
rm -f "$FIXTURE/contents/verilyfun/verily/$ACTUAL_BASE/leptoskit.toml"
rejects "bootstrap base metadata missing" "could not fetch trusted base release metadata"

setup_actual_base_bootstrap
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/Cargo.lock"
rejects "bootstrap head manifest missing" "could not fetch pull request release metadata"

setup_actual_base_bootstrap
manifest="$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/leptoskit.toml"
sed 's/^version = "0.1.0"$/version = "0.2.0"/' "$manifest" >"$manifest.tmp"
mv "$manifest.tmp" "$manifest"
rejects "bootstrap unsynchronized manifests" "pull request release metadata is invalid"

setup_actual_base_bootstrap
echo 'git/commits/' >"$FIXTURE/api-error"
rejects "bootstrap base commit API failure" "could not read trusted base commit tree"

setup_actual_base_bootstrap
echo 'git/trees/' >"$FIXTURE/api-error"
rejects "bootstrap base tree API failure" "could not read trusted base tree"

setup_actual_base_bootstrap
jq -n --arg sha "$OTHER_COMMIT" '{object: {sha: $sha}}' >"$FIXTURE/main"
rejects "stale bootstrap base" "is not current main"

reset
event_pr
rm -f "$FIXTURE/contents/verilyfun/verily/$BASE_COMMIT/build.json"
base_tree_fixture false true
rejects "base lacks build but has readiness workflow" "must contain both build.json"

reset
event_pr
rm -f "$FIXTURE/contents/verilyfun/verily/$BASE_COMMIT/.github/workflows/signing-readiness.yml"
base_tree_fixture true false
rejects "base has build but lacks readiness workflow" "must contain both build.json"

reset
event_pr
set_ready_release_change
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/.github/workflows/signing-readiness.yml"
rejects "HEAD removes readiness workflow" "could not fetch pull request signing-readiness workflow"

reset
event_pr
set_ready_release_change
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/build.json"
rejects "HEAD removes build counter" "could not fetch pull request release metadata"

reset
event_pr
printf '.github/workflows/signing-readiness.yml\n' >"$FIXTURE/pr-files"
rm -f "$FIXTURE/contents/verilyfun/verily/$HEAD_COMMIT/.github/workflows/signing-readiness.yml"
rejects "readiness-only PR removes readiness workflow" "could not fetch pull request signing-readiness workflow"

reset
event_pr
printf '.github/workflows/signing-readiness.yml\n' >"$FIXTURE/pr-files"
passes "readiness-only PR keeps release metadata unchanged"
grep -Fq 'No app version or build counter change' "$TMP/log" ||
	fail "readiness workflow edit without metadata change must skip readiness"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
echo 'git/commits/' >"$FIXTURE/api-error"
rejects "base commit API failure" "could not read trusted base commit tree"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
echo 'contents/Cargo.toml' >"$FIXTURE/api-error"
rejects "base content API failure" "could not fetch trusted base release metadata"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
echo 'git/trees/' >"$FIXTURE/api-error"
rejects "base tree API failure" "could not read trusted base tree"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
jq '.truncated = true' "$FIXTURE/tree" >"$FIXTURE/tree.new"
mv "$FIXTURE/tree.new" "$FIXTURE/tree"
rejects "truncated base tree" "invalid or truncated trusted base tree"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
jq '.tree = [1]' "$FIXTURE/tree" >"$FIXTURE/tree.new"
mv "$FIXTURE/tree.new" "$FIXTURE/tree"
rejects "malformed base tree entries" "invalid or truncated trusted base tree"

reset
event_pr
set_ready_release_change
base_tree_fixture true true
jq '.sha = "5555555555555555555555555555555555555555"' "$FIXTURE/tree" >"$FIXTURE/tree.new"
mv "$FIXTURE/tree.new" "$FIXTURE/tree"
rejects "mismatched base tree SHA" "invalid or truncated trusted base tree"

# Readiness failures and waits.
reset
event_pr
set_ready_release_change
echo '{"workflow_runs":[]}' >"$FIXTURE/runs"
rejects "wait exhaustion" "no completed signing-readiness run" check
[[ $(wc -l <"$FIXTURE/sleeps") == 2 && $(sort -u "$FIXTURE/sleeps") == 10 ]] ||
	fail "short wait bound changed"

reset
event_pr
set_ready_release_change
run 1 in_progress null | runs
run 1 completed success | runs later-runs
passes "readiness appears during wait"
[[ $(wc -l <"$FIXTURE/sleeps") == 1 ]] || fail "should wait once"

reset
event_pr
set_ready_release_change
run 1 completed success '.run_attempt = 2' | runs
rejects "partial re-run" "was re-run"

reset
event_pr
set_ready_release_change
run 1 completed failure | runs
rejects "failed readiness" "did not succeed"

reset
event_pr
set_ready_release_change
run 1 in_progress null | runs
jq -n --arg sha "$OTHER_COMMIT" '{object: {sha: $sha}}' >"$FIXTURE/later-main"
rejects "main moves during wait" "is not current main"

for change in '.head_branch = "feat/x"' '.event = "release"' \
	'.path = ".github/workflows/other.yml"' \
	'.repository.full_name = "fork/verily"' \
	'.head_repository.full_name = "fork/verily"'; do
	reset
	event_pr
	set_ready_release_change
	run 1 completed success "$change" | runs
	rejects "untrusted readiness $change" "no completed signing-readiness run"
done

for name in "${job_names[@]}"; do
	reset
	event_pr
	set_ready_release_change
	jq --arg n "$name" '.jobs |= map(if .name == $n then .conclusion = "skipped" else . end)' \
		"$FIXTURE/jobs" >"$FIXTURE/jobs.new"
	mv "$FIXTURE/jobs.new" "$FIXTURE/jobs"
	rejects "skipped job $name" "job '$name' did not succeed"
done

reset
event_pr
set_ready_release_change
jq '.jobs += [{name:"Android Play signing token present",head_sha:"'$BASE_COMMIT'",status:"completed",conclusion:"success"}]' \
	"$FIXTURE/jobs" >"$FIXTURE/jobs.new"
mv "$FIXTURE/jobs.new" "$FIXTURE/jobs"
rejects "duplicate readiness job" "job 'Android Play signing token present' did not succeed"

for endpoint in git/ref/heads/main signing-readiness.yml/runs /actions/runs/; do
	reset
	event_pr
	set_ready_release_change
	echo "$endpoint" >"$FIXTURE/api-error"
	rejects "API failure $endpoint" "Store signing readiness"
	! grep -Fq 'RAW_GH_ERROR' "$TMP/log" || fail "raw readiness API error leaked"
done

for body in '' '{}' 'not json'; do
	reset
	event_pr
	set_ready_release_change
	printf '%s' "$body" >"$FIXTURE/runs"
	if check_run; then
		fail "accepted malformed runs response '$body'"
	fi
	reset
	event_pr
	set_ready_release_change
	printf '%s' "$body" >"$FIXTURE/jobs"
	if check_run; then
		fail "accepted malformed jobs response '$body'"
	fi
done

# Dispatch branch detection and base safety.
reset
event_dispatch refs/heads/feature
make_snapshot verilyfun/verily "$BASE_COMMIT" 0.1.0 9
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 10
passes "dispatch branch with release change and readiness"
grep -Fq "compare/main...$HEAD_COMMIT" "$FIXTURE/calls" ||
	fail "dispatch must compare against main"

reset
event_dispatch refs/heads/feature
make_snapshot verilyfun/verily "$OTHER_COMMIT" 0.1.0 9
make_snapshot verilyfun/verily "$HEAD_COMMIT" 0.2.0 10
jq -n --arg sha "$OTHER_COMMIT" '{merge_base_commit: {sha: $sha}}' >"$FIXTURE/compare"
rejects "dispatch stale base" "is not current main"

# Untrusted events and malformed request fields.
reset
event_pr
PR_HEAD_SHA=not-a-sha
rejects "invalid PR head sha" "invalid pull request commit"
reset
event_pr
GITHUB_EVENT_NAME=pull_request_target
rejects "unsupported event" "unsupported event"
reset
event_push
GITHUB_REF=refs/heads/other
rejects "push elsewhere" "unexpected push"

if command -v actionlint >/dev/null 2>&1; then
	actionlint -no-color "$READINESS" "$CI" || fail "actionlint rejected a signing readiness workflow"
fi

echo "Signing readiness offline tests passed."
