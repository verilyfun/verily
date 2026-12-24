#!/usr/bin/env bash
set -euo pipefail

# Runs the backend tests that `cargo test` skips because they need PostgreSQL
# with PostGIS. `devenv shell test:postgres` and the `postgres` job in
# .github/workflows/ci.yml both run this.
#
# Usage:
#   VERILY_TEST_POSTGRES_SERVER=postgres://postgres@127.0.0.1:8191 tool/test_postgres.sh
#
# Each test migrates an empty database of its own, named in its `#[ignore]`
# reason. This drops and recreates those databases (`verily_*_test`) and
# touches no other database on the server.

server="${VERILY_TEST_POSTGRES_SERVER:?set it to a superuser URL without a database, such as postgres://postgres@127.0.0.1:8191}"
server="${server%/}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Found from the source, so a new or renamed test cannot stay skipped.
ignored="$(grep -r --include='*.rs' '#\[ignore' verily_backend/src verily_backend/tests | sort)"
reason='VERILY_TEST_POSTGRES_URL pointing to an empty (verily_[a-z_]+_test) '

while IFS= read -r line; do
	file="${line%%:*}"
	if [[ ! "$line" =~ $reason ]]; then
		echo "$file: this ignored test does not name its database: ${line#*:}" >&2
		exit 1
	fi
	database="${BASH_REMATCH[1]}"
	case "$file" in
		verily_backend/src/*) target=(--lib) ;;
		*) target=(--test "$(basename "$file" .rs)") ;;
	esac

	psql "$server/postgres" --quiet --no-psqlrc --set=ON_ERROR_STOP=1 \
		--command="DROP DATABASE IF EXISTS $database" \
		--command="CREATE DATABASE $database"
	VERILY_TEST_POSTGRES_URL="$server/$database" \
		cargo test -p verily_backend "${target[@]}" --locked -- --ignored </dev/null
done <<<"$ignored"
