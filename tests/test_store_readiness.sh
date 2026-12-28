#!/usr/bin/env bash
# Offline tests for the readiness check used by protected store signing jobs.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/tool/store/check_signing_readiness.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-store-readiness.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
need() { case "$1" in *"$2"*) ;; *) fail "$3: missing [$2]" ;; esac; }

[[ -x "$CHECK" ]] || fail "tool/store/check_signing_readiness.sh must be executable"
bash -n "$CHECK" || fail "readiness helper has syntax errors"

mkdir -p "$TMP/bin" "$TMP/fixture"
cat >"$TMP/bin/gh" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FIXTURE/calls"
[[ ! -f $FIXTURE/api-error || $* != *"$(cat "$FIXTURE/api-error")"* ]] || {
	printf 'RAW_GH_READINESS_ERROR\n' >&2
	exit 1
}
repo=repos/verilyfun/verily
sha=1111111111111111111111111111111111111111
case "$*" in
"api $repo/actions/workflows/signing-readiness.yml/runs?head_sha=$sha&per_page=100")
	cat "$FIXTURE/runs" ;;
"api $repo/actions/runs/12/jobs?filter=latest&per_page=100")
	cat "$FIXTURE/jobs" ;;
*)
	echo "unexpected API call: $*" >&2
	exit 2
	;;
esac
MOCK
chmod +x "$TMP/bin/gh"

FIXTURE="$TMP/fixture"
SHA=1111111111111111111111111111111111111111
OTHER=2222222222222222222222222222222222222222
run() {
	jq -cn --arg sha "$SHA" --argjson number "$1" --arg status "$2" --arg conclusion "$3" '
		{id: 12, head_sha: $sha, head_branch: "main", event: "push",
		 path: ".github/workflows/signing-readiness.yml",
		 repository: {full_name: "verilyfun/verily"},
		 head_repository: {full_name: "verilyfun/verily"},
		 status: $status, conclusion: (if $conclusion == "null" then null else $conclusion end),
		 run_number: $number, run_attempt: 1,
		 run_started_at: "2026-01-01T00:0\($number):00Z"}' | jq -c "${4:-.}"
}
jobs_fixture() {
	printf '%s\n' \
		'Reject inherited signing token' \
		'Android Play signing token present' \
		'iOS signing token present' |
		jq -R --arg sha "$SHA" '{name: ., head_sha: $sha, status: "completed", conclusion: "success"}' |
		jq -s '{jobs: .}'
}
reset() {
	rm -rf "$FIXTURE"; mkdir -p "$FIXTURE"
	run 1 completed success | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
	jobs_fixture >"$FIXTURE/jobs"
}
invoke() {
	cd "$TMP" && env PATH="$TMP/bin:$PATH" GH_TOKEN=synthetic \
		GITHUB_REPOSITORY=verilyfun/verily FIXTURE="$FIXTURE" \
		bash "$CHECK" "${1:-$SHA}"
}
passes() {
	if ! invoke >"$TMP/out" 2>&1; then
		cat "$TMP/out" >&2; fail "$1 should pass"
	fi
	need "$(cat "$TMP/out")" "Signing readiness passed" "$1 summary"
}
rejects() {
	local label="$1" needle="$2"
	shift 2
	if invoke "$@" >"$TMP/out" 2>&1; then
		fail "$label should fail"
	fi
	need "$(cat "$TMP/out")" "$needle" "$label rejection"
}

reset
passes "ready evidence"
rejects "invalid sha" "40-character" not-a-sha
reset
echo '{"workflow_runs":[]}' >"$FIXTURE/runs"
rejects "missing run" "no signing-readiness run exists"
reset
run 1 in_progress null | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
rejects "incomplete run" "is not completed"
reset
run 1 completed failure | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
rejects "failed run" "did not succeed"
reset
run 1 completed success '.run_attempt = 2' | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
rejects "rerun" "was re-run"
reset
run 1 completed success ".head_sha = \"$OTHER\"" | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
rejects "other commit" "no signing-readiness run exists"
for change in '.head_branch = "feat/x"' '.event = "pull_request"' \
	'.path = ".github/workflows/other.yml"' \
	'.repository.full_name = "fork/verily"' \
	'.head_repository.full_name = "fork/verily"'; do
	reset
	run 1 completed success "$change" | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
	rejects "untrusted run $change" "no signing-readiness run exists"
done
reset
{
	run 1 completed success
	run 2 completed failure
} | jq -s '{workflow_runs: .}' >"$FIXTURE/runs"
rejects "newer failure" "did not succeed"
reset
for name in 'Reject inherited signing token' 'Android Play signing token present' 'iOS signing token present'; do
	jq --arg n "$name" '.jobs |= map(if .name == $n then .conclusion = "skipped" else . end)' \
		"$FIXTURE/jobs" >"$FIXTURE/jobs.new"
	mv "$FIXTURE/jobs.new" "$FIXTURE/jobs"
	rejects "job $name skipped" "job '$name' did not succeed"
	jobs_fixture >"$FIXTURE/jobs"
done
reset
jq '.jobs += [{name:"Android Play signing token present",head_sha:"'$SHA'",status:"completed",conclusion:"success"}]' \
	"$FIXTURE/jobs" >"$FIXTURE/jobs.new"
mv "$FIXTURE/jobs.new" "$FIXTURE/jobs"
rejects "duplicate required job" "job 'Android Play signing token present' did not succeed"
for endpoint in signing-readiness /jobs; do
	reset
	echo "$endpoint" >"$FIXTURE/api-error"
	rejects "API failure $endpoint" "signing readiness:"
	! grep -Fq 'RAW_GH_READINESS_ERROR' "$TMP/out" || fail "readiness leaked raw API error"
done
for file in runs jobs; do
	for body in '' '{}' 'not-json'; do
		reset
		printf '%s' "$body" >"$FIXTURE/$file"
		if invoke >"$TMP/out" 2>&1; then
			fail "accepted malformed $file '$body'"
		fi
	done
done

echo "Store readiness helper tests passed."
