#!/usr/bin/env bash
set -euo pipefail

# Runs the backend and rewards tests that `cargo test` skips because they need
# PostgreSQL, most of them with PostGIS. `devenv shell test:postgres` and the
# `postgres` job in .github/workflows/ci.yml both run this.
#
# Usage:
#   VERILY_TEST_POSTGRES_SERVER=postgres://postgres@127.0.0.1:8191 tool/test_postgres.sh
#
# Each test fills an empty database of its own, named in its `#[ignore]`
# reason, and runs against that database only. This drops and recreates those
# databases (`verily_*_test`) and touches no other database on the server.

server="${VERILY_TEST_POSTGRES_SERVER:?set it to a superuser URL without a database, such as postgres://postgres@127.0.0.1:8191}"
server="${server%/}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Found from the source, so a new or renamed test cannot stay skipped.
ignored="$(grep -rn --include='*.rs' '#\[ignore' verily_{backend,rewards}/{src,tests} | sort)"
reason='VERILY_TEST_POSTGRES_URL pointing to an empty (verily_[a-z_]+_test) '
declaration='^[[:space:]]*(async )?fn ([A-Za-z0-9_]+)\('

while IFS= read -r line; do
	file="${line%%:*}"
	line="${line#*:}"
	number="${line%%:*}"
	if [[ ! "$line" =~ $reason ]]; then
		echo "$file:$number: this ignored test does not name its database: ${line#*:}" >&2
		exit 1
	fi
	database="${BASH_REMATCH[1]}"

	# Only other attributes may stand between `#[ignore]` and its function.
	follows="$(awk -v ignore="$number" 'NR > ignore && !/^[[:space:]]*#\[/ { print; exit }' "$file")"
	if [[ ! "$follows" =~ $declaration ]]; then
		echo "$file:$number: no test function follows this #[ignore]: $follows" >&2
		exit 1
	fi
	name="${BASH_REMATCH[2]}"

	case "$file" in
		*/src/*) target=(--lib) ;;
		*) target=(--test "$(basename "$file" .rs)") ;;
	esac

	psql "$server/postgres" --quiet --no-psqlrc --set=ON_ERROR_STOP=1 \
		--command="DROP DATABASE IF EXISTS $database" \
		--command="CREATE DATABASE $database"
	status=0
	output="$(VERILY_TEST_POSTGRES_URL="$server/$database" \
		cargo test -p "${file%%/*}" "${target[@]}" --locked -- --ignored "$name" </dev/null)" || status=$?
	printf '%s\n' "$output"
	if ((status != 0)); then
		exit "$status"
	fi

	# The name is a filter: it passes with no match, and can match two tests.
	if ! grep -q '^test result: ok\. 1 passed; 0 failed; 0 ignored;' <<<"$output"; then
		echo "$file:$number: expected $name to run, and nothing else" >&2
		exit 1
	fi
done <<<"$ignored"
