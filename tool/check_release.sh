#!/usr/bin/env bash
set -euo pipefail

# Validates a stable release before a LeptosKit Cloud production deploy.
# Runs from the trusted main branch, reading release files as git data rather
# than checking out or executing the released ref first. GitHub workflow values
# are read from the environment; untrusted tag text is never interpolated into
# a shell command.
#
# Usage: tool/check_release.sh [--expect-head] [--dedupe]

export LC_ALL=C

expect_head=false
dedupe=false
for arg in "$@"; do
	case "$arg" in
		--expect-head) expect_head=true ;;
		--dedupe) dedupe=true ;;
		*)
			echo "usage: $0 [--expect-head] [--dedupe]" >&2
			exit 64
			;;
	esac
done

fail() {
	echo "::error::Refusing to deploy: $1" >&2
	exit 1
}

event_name="${GITHUB_EVENT_NAME:-}"
ref="${GITHUB_REF:-}"
ref_type="${GITHUB_REF_TYPE:-}"
repository="${GITHUB_REPOSITORY:-}"
github_output="${GITHUB_OUTPUT:-}"

[ "$ref_type" = "branch" ] && [ "$ref" = "refs/heads/main" ] ||
	fail "workflow must run on refs/heads/main, got ${ref:-<unset>} (${ref_type:-<unset>})."
[ -n "$repository" ] || fail "GITHUB_REPOSITORY is not set."
command -v gh >/dev/null || fail "gh is required to validate release evidence."
command -v jq >/dev/null || fail "jq is required to validate release evidence."

commit=""
release_tag=""
case "$event_name" in
	workflow_run)
		[ "${RUN_STATUS:-}" = "completed" ] || fail "release workflow run must be completed, got ${RUN_STATUS:-<unset>}."
		[ "${RUN_CONCLUSION:-}" = "success" ] || fail "release workflow run must have succeeded, got ${RUN_CONCLUSION:-<unset>}."
		[ "${RUN_EVENT:-}" = "push" ] || fail "release workflow run must be from a push event, got ${RUN_EVENT:-<unset>}."
		[ "${RUN_PATH:-}" = ".github/workflows/release.yml" ] ||
			fail "release workflow run must come from .github/workflows/release.yml, got ${RUN_PATH:-<unset>}."
		[ "${RUN_HEAD_REPOSITORY:-}" = "$repository" ] ||
			fail "release workflow run must come from $repository, got ${RUN_HEAD_REPOSITORY:-<unset>}."
		[ "${RUN_HEAD_FORK:-}" = "false" ] || fail "release workflow run must not come from a fork."
		commit="${RUN_HEAD_SHA:-}"
		release_tag="${RUN_HEAD_BRANCH:-}"
		release_tag="${release_tag#refs/tags/}"
		;;
	workflow_dispatch)
		release_tag="${DISPATCH_TAG:-}"
		commit="${DISPATCH_SHA:-}"
		;;
	*)
		fail "expected workflow_run from release.yml or workflow_dispatch on main, got ${event_name:-<unset>}."
		;;
esac

stable_regex='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
if [[ ! "$release_tag" =~ $stable_regex ]]; then
	fail "release tag ${release_tag:-<unset>} is not a stable vX.Y.Z release tag."
fi
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "release commit ${commit:-<unset>} is not a 40-character SHA."

git show-ref --verify --quiet "refs/tags/$release_tag" ||
	fail "tag ref refs/tags/$release_tag does not exist; deleted or unfetched refs cannot deploy."
tag_commit="$(git rev-parse "refs/tags/$release_tag^{commit}")"
[ "$tag_commit" = "$commit" ] || fail "tag $release_tag resolves to $tag_commit, not release commit $commit."
git cat-file -e "$commit^{commit}" 2>/dev/null || fail "release commit $commit is not present."
if [ "$expect_head" = true ]; then
	[ "$(git rev-parse HEAD)" = "$commit" ] ||
		fail "checkout $(git rev-parse HEAD) is not the verified release commit $commit."
fi

git rev-parse --verify --quiet "refs/remotes/origin/main^{commit}" >/dev/null || fail "origin/main was not fetched."
# The commit on main whose code this release ships: the release commit itself,
# or the one a release cut froze.
source_of() { bash "$(dirname "${BASH_SOURCE[0]}")/release_source.sh" "$@"; }
source_commit="$(source_of "$commit")" || fail "release commit $commit doesn't ship the code of a commit on origin/main."

# A newer tag counts only if it is a release too, so a stray one blocks nothing.
while read -r tag; do
	[ "$tag" != "$release_tag" ] || break
	if source_of "$(git rev-parse "refs/tags/$tag^{commit}")" "$tag" >/dev/null 2>&1; then
		fail "stale tag $release_tag: newer stable release $tag exists."
	fi
done < <(git tag --list 'v*' | grep -E "$stable_regex" | sort -rV)

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
git show "$commit:leptoskit.toml" >"$tmp/leptoskit.toml" 2>/dev/null ||
	fail "leptoskit.toml is missing at $commit."
git show "$commit:.leptoskitignore" >"$tmp/.leptoskitignore" 2>/dev/null ||
	fail ".leptoskitignore is missing at $commit; lk cloud deploy refuses to pack .env.example and test .pem fixtures (see docs/deploying.md)."

toml_value() {
	local section="$1" key="$2"
	awk -v target="$section" -v wanted="$key" '
		function trim(value) {
			sub(/^[[:space:]]+/, "", value)
			sub(/[[:space:]]+$/, "", value)
			return value
		}
		/^[[:space:]]*#/ || /^[[:space:]]*$/ { next }
		/^[[:space:]]*\[/ {
			header = $0
			sub(/[[:space:]]*#.*$/, "", header)
			sub(/^[[:space:]]*\[/, "", header)
			sub(/\][[:space:]]*$/, "", header)
			inside = (header == target)
			next
		}
		inside {
			line = $0
			sub(/[[:space:]]*#.*$/, "", line)
			equals = index(line, "=")
			if (equals == 0) { next }
			if (trim(substr(line, 1, equals - 1)) != wanted) { next }
			value = trim(substr(line, equals + 1))
			if (value ~ /^".*"$/) {
				value = substr(value, 2, length(value) - 2)
			}
			print value
			exit
		}
	' "$tmp/leptoskit.toml"
}

version="${release_tag#v}"
app_version="$(toml_value app version)"
[ "$app_version" = "$version" ] || fail "tag $release_tag does not match [app].version ${app_version:-<unset>} at $commit."

cloud_project="$(toml_value cloud project)"
[ -n "$cloud_project" ] || fail "leptoskit.toml at $commit has no [cloud] project (see docs/deploying.md)."
[ "$cloud_project" = "verily" ] || fail "[cloud].project is $cloud_project, expected verily."
cloud_url="$(toml_value cloud url)"
if [ -n "$cloud_url" ] && [ "$cloud_url" != "https://cloud.leptoskit.dev" ]; then
	fail "[cloud].url is $cloud_url; release tokens only go to hosted LeptosKit Cloud (https://cloud.leptoskit.dev)."
fi
grep -Eq '^[[:space:]]*\[cloud\.environments\.production\][[:space:]]*(#.*)?$' "$tmp/leptoskit.toml" ||
	fail "leptoskit.toml at $commit has no [cloud.environments.production] table (see docs/deploying.md)."
production_min="$(toml_value cloud.environments.production min)"
if ! [[ "$production_min" =~ ^[0-9]+$ ]] || [ "$production_min" -lt 1 ]; then
	fail "[cloud.environments.production].min must be at least 1 so the in-server job worker does not sleep (see docs/deploying.md)."
fi
production_sleep="$(toml_value cloud.environments.production sleep)"
if [ -n "$production_sleep" ] && [ "$production_sleep" != "never" ]; then
	fail "[cloud.environments.production].sleep must not be when-idle (see docs/deploying.md)."
fi

grep -Eq '^/?\.env\.example/?$' "$tmp/.leptoskitignore" ||
	fail ".leptoskitignore at $commit must exclude .env.example (see docs/deploying.md)."
grep -Eq '^/?verily_verification/tests/key_attestation/vectors/?$' "$tmp/.leptoskitignore" ||
	fail ".leptoskitignore at $commit must exclude verily_verification/tests/key_attestation/vectors/ (see docs/deploying.md)."
echo "Release $release_tag at $commit ships main's $source_commit with valid pack and Cloud configuration."

release_json="$(gh api "repos/$repository/releases/tags/$release_tag")" ||
	fail "no published GitHub release exists for $release_tag."
release_ok="$(
	printf '%s' "$release_json" | jq -r --arg tag "$release_tag" '
		if .tag_name == $tag
			and .draft == false
			and .prerelease == false
			and (.published_at // "") != ""
		then "ok" else "invalid" end
	'
)"
[ "$release_ok" = "ok" ] || fail "GitHub release for $release_tag is not a published stable release matching the tag."

latest_release_json="$(gh api "repos/$repository/releases/latest")" ||
	fail "no latest published GitHub release is available."
latest_release_tag="$(printf '%s' "$latest_release_json" | jq -r '.tag_name // empty')"
[ "$latest_release_tag" = "$release_tag" ] ||
	fail "stale release $release_tag: latest published GitHub release is ${latest_release_tag:-<none>}."
echo "Release $release_tag matches the latest published stable GitHub release."

if [ "$event_name" = "workflow_dispatch" ]; then
	# A run says "v1.2.3", not whether that is a tag or a branch.
	! git show-ref --verify --quiet "refs/remotes/origin/$release_tag" ||
		fail "a branch is named $release_tag too, so its run can't be told from the tag's. Delete the branch."
	# The graduate workflow tags with the workflow token, which starts no push
	# run, so it starts the release workflow on the tag itself.
	release_runs="$(
		gh api --method GET "repos/$repository/actions/workflows/release.yml/runs" \
			-f head_sha="$commit" \
			-f per_page=100
	)"
	release_workflow_ok="$(
		printf '%s' "$release_runs" | jq -r --arg commit "$commit" --arg tag "$release_tag" '
			[
				.workflow_runs[]
				| select(
					.head_sha == $commit
					and (.event == "push" or .event == "workflow_dispatch")
					and .path == ".github/workflows/release.yml"
					and .status == "completed"
					and .conclusion == "success"
					and (.head_branch == $tag or .head_branch == ("refs/tags/" + $tag))
				)
			]
			| length > 0
		'
	)"
	[ "$release_workflow_ok" = "true" ] ||
		fail "no successful release.yml run exists for the tag $release_tag at $commit."
fi

ci_runs="$(
	gh api --method GET "repos/$repository/actions/workflows/ci.yml/runs" \
		-f branch=main \
		-f event=push \
		-f head_sha="$source_commit" \
		-f per_page=100
)"
verdict="$(
	printf '%s' "$ci_runs" | jq -r --arg commit "$source_commit" '
		[
			.workflow_runs[]
			| select(.head_sha == $commit and .head_branch == "main" and .event == "push")
		]
		| sort_by(.created_at)
		| reverse
		| .[0]
		| if . == null then "missing"
		  elif .status == "completed" and .conclusion == "success" then "passed"
		  else "\(.status // "unknown")/\(.conclusion // "unknown")"
		  end
	'
)"
case "$verdict" in
	passed) echo "CI passed on $source_commit." ;;
	missing) fail "ci.yml has no push run on main for $source_commit." ;;
	*) fail "the latest ci.yml run for $source_commit is $verdict, not a passing run." ;;
esac

# deploy-staging.yml marks each commit that staging ran.
staging="$(
	gh api --method GET "repos/$repository/commits/$source_commit/statuses" -f per_page=100 |
		jq -r '[.[] | select(.context == "staging")][0].state // "missing"'
)"
[ "$staging" = "success" ] || fail "staging never ran $source_commit, the code of $release_tag (status: $staging)."
echo "Staging ran $source_commit."

if [ "$dedupe" = true ]; then
	[ -n "$github_output" ] || fail "GITHUB_OUTPUT is required for --dedupe."
	# Only a successful deploy step shows that production received a release. A
	# run is green when that step was skipped, an off-main dispatch runs its own
	# copy of the workflow under any title, and a run reports only its latest
	# attempt. So read the steps of every attempt of every run of main's
	# workflow, this run's earlier attempts included.
	runs="$(
		gh api --paginate --method GET "repos/$repository/actions/workflows/deploy.yml/runs" \
			-f per_page=100
	)"
	candidates="$(
		printf '%s' "$runs" | jq -r --arg repository "$repository" --arg tag "$release_tag" --arg commit "$commit" '
			.workflow_runs[]
			| select(
				(.display_title == "deploy \($tag)@\($commit)"
					or .display_title == "deploy refs/tags/\($tag)@\($commit)")
				and .path == ".github/workflows/deploy.yml"
				and .head_repository.full_name == $repository
				and .head_branch == "main"
				and (.event == "workflow_run" or .event == "workflow_dispatch")
			)
			| "\(.id) \(.head_sha)"
		'
	)"
	duplicate=false
	while read -r run_id run_sha; do
		[ -n "$run_id" ] || continue
		# A tag can also be named main; its workflow is not main's.
		git merge-base --is-ancestor "$run_sha" refs/remotes/origin/main 2>/dev/null || continue
		jobs="$(
			gh api --paginate --method GET "repos/$repository/actions/runs/$run_id/jobs" \
				-f filter=all -f per_page=100
		)"
		if printf '%s' "$jobs" | jq -es '
			any(
				.[].jobs[];
				.name == "deploy"
				and any(.steps[]?; .name == "Deploy to LeptosKit Cloud" and .conclusion == "success")
			)
		' >/dev/null; then
			duplicate=true
			break
		fi
	done <<<"$candidates"
	if [ "$duplicate" = true ]; then
		echo "A deployment for $release_tag at $commit already succeeded; skipping."
		printf 'deploy=false\n' >>"$github_output"
	else
		printf 'deploy=true\n' >>"$github_output"
	fi
fi

if [ -n "$github_output" ]; then
	printf 'commit=%s\ntag=%s\n' "$commit" "$release_tag" >>"$github_output"
fi
