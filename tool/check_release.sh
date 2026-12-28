#!/usr/bin/env bash
set -euo pipefail

# Validates a stable release tag before a LeptosKit Cloud production deploy.
# Reads GitHub's workflow environment rather than taking tag text as a shell
# argument. `--skip-ci` rechecks the source and configuration immediately
# before deployment without needing the actions: read permission.
#
# Usage: tool/check_release.sh [--skip-ci]

export LC_ALL=C

skip_ci=false
for arg in "$@"; do
	case "$arg" in
		--skip-ci) skip_ci=true ;;
		*)
			echo "usage: $0 [--skip-ci]" >&2
			exit 64
			;;
	esac
done

fail() {
	echo "::error::Refusing to deploy: $1" >&2
	exit 1
}

ref="${GITHUB_REF:-}"
ref_name="${GITHUB_REF_NAME:-}"
ref_type="${GITHUB_REF_TYPE:-}"
commit="${GITHUB_SHA:-}"
repository="${GITHUB_REPOSITORY:-}"
ref_protected="${REF_PROTECTED:-}"

[ "$ref_type" = "tag" ] || fail "expected a tag push, got ${ref:-<unset>} (${ref_type:-<unset>})."
[ "$ref" = "refs/tags/$ref_name" ] || fail "${ref:-<unset>} does not name the release tag ${ref_name:-<unset>} exactly."
[ -n "$ref_name" ] || fail "release tag name is empty."
[ "$ref_protected" = "true" ] || fail "tag $ref_name is not a protected ref; protect release tags with a repository ruleset."
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "workflow commit $commit is not a 40-character SHA."

stable_regex='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
if [[ ! "$ref_name" =~ $stable_regex ]]; then
	fail "tag $ref_name is not a stable vX.Y.Z release tag."
fi

tag_commit="$(git rev-parse "${ref_name}^{commit}")"
[ "$tag_commit" = "$commit" ] || fail "tag $ref_name resolves to $tag_commit, not workflow commit $commit."
[ "$(git rev-parse HEAD)" = "$commit" ] || fail "checkout $(git rev-parse HEAD) is not the exact release commit $commit."
git rev-parse --verify --quiet "origin/main^{commit}" >/dev/null || fail "origin/main was not fetched."
git merge-base --is-ancestor "$commit" origin/main || fail "commit $commit is not on origin/main."

latest="$(
	git tag --list 'v*' --merged origin/main |
		grep -E "$stable_regex" |
		sort -V |
		tail -n 1 || true
)"
[ -n "$latest" ] || fail "no stable release tag was found on origin/main."
[ "$latest" = "$ref_name" ] || fail "stale tag $ref_name: newer stable release $latest exists on origin/main."
echo "Release $ref_name at $commit is a protected stable tag on origin/main."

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
	' leptoskit.toml
}

[ -f leptoskit.toml ] || fail "leptoskit.toml is missing."
version="${ref_name#v}"
app_version="$(toml_value app version)"
[ "$app_version" = "$version" ] || fail "tag $ref_name does not match [app].version ${app_version:-<unset>} in leptoskit.toml."

cloud_project="$(toml_value cloud project)"
[ -n "$cloud_project" ] || fail "leptoskit.toml has no [cloud] project; link the LeptosKit Cloud verily project first (see docs/deploying.md)."
[ "$cloud_project" = "verily" ] || fail "[cloud].project is $cloud_project, expected verily."
cloud_url="$(toml_value cloud url)"
if [ -n "$cloud_url" ] && [ "$cloud_url" != "https://cloud.leptoskit.dev" ]; then
	fail "[cloud].url is $cloud_url; release tokens only go to hosted LeptosKit Cloud (https://cloud.leptoskit.dev)."
fi
grep -Eq '^[[:space:]]*\[cloud\.environments\.production\][[:space:]]*(#.*)?$' leptoskit.toml ||
	fail "leptoskit.toml has no [cloud.environments.production] table; production must keep the in-server job worker awake (see docs/deploying.md)."
production_min="$(toml_value cloud.environments.production min)"
if ! [[ "$production_min" =~ ^[0-9]+$ ]] || [ "$production_min" -lt 1 ]; then
	fail "[cloud.environments.production].min must be at least 1 so the in-server job worker does not sleep (see docs/deploying.md)."
fi
production_sleep="$(toml_value cloud.environments.production sleep)"
if [ -n "$production_sleep" ] && [ "$production_sleep" != "never" ]; then
	fail "[cloud.environments.production].sleep must not be when-idle (see docs/deploying.md)."
fi

[ -f .leptoskitignore ] || fail ".leptoskitignore is missing; lk cloud deploy refuses to pack .env.example and test .pem fixtures (see docs/deploying.md)."
grep -Eq '^/?\.env\.example/?$' .leptoskitignore ||
	fail ".leptoskitignore must exclude .env.example (see docs/deploying.md)."
grep -Eq '^/?verily_verification/tests/key_attestation/vectors/?$' .leptoskitignore ||
	fail ".leptoskitignore must exclude verily_verification/tests/key_attestation/vectors/ (see docs/deploying.md)."
echo "LeptosKit Cloud verily production prerequisites are present."

if [ "$skip_ci" = false ]; then
	[ -n "$repository" ] || fail "GITHUB_REPOSITORY is not set."
	command -v jq >/dev/null || fail "jq is required to read the CI result."
	runs="$(
		gh api --method GET "repos/$repository/actions/workflows/ci.yml/runs" \
			-f branch=main \
			-f event=push \
			-f head_sha="$commit" \
			-f per_page=100
	)"
	verdict="$(
		printf '%s' "$runs" | jq -r --arg commit "$commit" '
			[.workflow_runs[]
				| select(.head_sha == $commit and .head_branch == "main" and .event == "push")]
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
		passed) echo "CI passed on $commit." ;;
		missing) fail "ci.yml has no push run on main for $commit." ;;
		*) fail "the latest ci.yml run for $commit is $verdict, not a passing run." ;;
	esac
fi
