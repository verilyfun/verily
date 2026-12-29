#!/usr/bin/env bash
# Validate that the main-only signing readiness workflow succeeded for one
# exact main commit before a protected signing job may use its environment.
set -euo pipefail

die() {
	printf 'signing readiness: %s\n' "$*" >&2
	exit 1
}

repo="${GITHUB_REPOSITORY:-}"
sha="${1:-}"
[[ -n $repo ]] || die "GITHUB_REPOSITORY is required"
[[ $sha =~ ^[0-9a-f]{40}$ ]] || die "expected a lowercase 40-character commit SHA"
# A run by hand checks the tip of main, which a graduated commit rarely is.
retry="dispatch signing-readiness on main, then retry; if $sha is no longer its newest commit, graduate a newer one"

command -v gh >/dev/null 2>&1 || die "gh is required"
command -v jq >/dev/null 2>&1 || die "jq is required"

runs="$(gh api "repos/$repo/actions/workflows/signing-readiness.yml/runs?head_sha=$sha&per_page=100" 2>/dev/null)" ||
	die "could not list signing-readiness runs for $sha"
run="$(printf '%s' "$runs" | jq -c --arg repo "$repo" --arg sha "$sha" '
	[.workflow_runs[] | select(
		.head_sha == $sha and .head_branch == "main"
		and (.event == "push" or .event == "workflow_dispatch")
		and .path == ".github/workflows/signing-readiness.yml"
		and .repository.full_name == $repo and .head_repository.full_name == $repo
	)] | max_by([.run_started_at, .run_number]) // empty
')" || die "invalid signing-readiness run list for $sha"
[[ -n $run ]] || die "no signing-readiness run exists for $sha; $retry"

id="$(jq -er '.id' <<<"$run")" || die "invalid signing-readiness run for $sha"
jq -e '.status == "completed"' <<<"$run" >/dev/null ||
	die "signing-readiness run $id for $sha is not completed"
jq -e '.conclusion == "success"' <<<"$run" >/dev/null ||
	die "signing-readiness run $id for $sha did not succeed; $retry"
jq -e '.run_attempt == 1' <<<"$run" >/dev/null ||
	die "signing-readiness run $id for $sha was re-run; $retry"

jobs="$(gh api "repos/$repo/actions/runs/$id/jobs?filter=latest&per_page=100" 2>/dev/null)" ||
	die "could not list jobs of signing-readiness run $id"
required=(
	'Reject inherited signing token'
	'Android Play signing token present'
	'iOS signing token present'
)
for name in "${required[@]}"; do
	jq -e --arg name "$name" --arg sha "$sha" '
		[.jobs[] | select(.name == $name)]
		| length == 1 and .[0].head_sha == $sha
			and .[0].status == "completed" and .[0].conclusion == "success"
	' <<<"$jobs" >/dev/null ||
		die "signing-readiness job '$name' did not succeed in run $id"
done
printf 'Signing readiness passed for %s.\n' "$sha"
