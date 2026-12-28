#!/usr/bin/env bash
# Offline regression tests for Verily release version and build-counter sync.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK="$ROOT/tool/store/check_release_version.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-release-version-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
	echo "FAIL: $*" >&2
	exit 1
}
file_has() {
	grep -Fq -- "$2" "$1" || fail "$3: missing [$2] in $1"
}
file_lacks() {
	! grep -Fq -- "$2" "$1" || fail "$3: unexpected [$2] in $1"
}
replace_in_file() {
	local expression="$1" path="$2" tmp
	tmp="$path.tmp.$$"
	sed "$expression" "$path" >"$tmp"
	mv "$tmp" "$path"
}
replace_lock_root_version() {
	local path="$1" version="$2" tmp
	tmp="$path.tmp.$$"
	awk -v version="$version" '
		/^\[\[package\]\]$/ { in_pkg = 1; is_root = 0; print; next }
		in_pkg && /^name = "verily_kit"$/ { is_root = 1; print; next }
		in_pkg && is_root && /^version = "/ {
			print "version = \"" version "\""
			is_root = 0
			next
		}
		{ print }
	' "$path" >"$tmp"
	mv "$tmp" "$path"
}

[ -x "$CHECK" ] || fail "tool/store/check_release_version.sh must be executable"
bash -n "$CHECK" || fail "tool/store/check_release_version.sh has syntax errors"
file_has "$CHECK" "jq -es" "checker must use jq -es for strict build.json validation"
file_has "$CHECK" "2100000000" "checker build maximum"
file_has "$CHECK" "build.json must contain a single positive integer build field" "checker build guard"
file_lacks "$CHECK" "monochange.toml" "checker must not normalize monochange config"
file_lacks "$CHECK" "gsub(/[[:space:]]+" "checker must not collapse JSON whitespace"
for file in \
	"$CHECK" \
	"$ROOT/tool/store/check_signing_readiness.sh" \
	"$ROOT/tests/test_release_versioning.sh" \
	"$ROOT/tests/test_signing_readiness.sh" \
	"$ROOT/tests/test_store_readiness.sh" \
	"$ROOT/tests/test_ios_store.sh" \
	"$ROOT/tests/test_android_store.sh" \
	"$ROOT/tool/store/ios/release.sh" \
	"$ROOT/tool/store/android/release.sh" \
	"$ROOT/.github/workflows/ci.yml" \
	"$ROOT/.github/workflows/ios-store.yml" \
	"$ROOT/.github/workflows/android-store.yml"; do
	file_lacks "$file" "py""thon" "no new Python in release checks: $file"
done

bash "$CHECK" >"$TMP/current.out" ||
	{
		cat "$TMP/current.out" >&2
		fail "checked-in release metadata failed the drift check"
	}
file_has "$TMP/current.out" "Release metadata aligned" "drift check success message"

version="$(awk '
	/^\[package\]$/ { f = 1; next }
	/^\[/ { f = 0 }
	f && /^version = "/ { sub(/^[^"]*"/, ""); sub(/".*/, ""); print; exit }
' "$ROOT/Cargo.toml")"
build_number="$(jq -er '.build' "$ROOT/build.json")"
[ -n "$version" ] || fail "could not read root Cargo.toml version"
[ "$(bash "$CHECK" --root "$ROOT" --format values)" = "$version $build_number" ] ||
	fail "checker --format values did not report the checked-in version and build"
bash "$CHECK" --root "$ROOT" --expect-version "$version" --expect-build "$build_number" \
	>/dev/null || fail "checker rejected matching expected version and build"

expect_check_fail() {
	local label="$1" needle="$2"
	shift 2
	if bash "$CHECK" "$@" >"$TMP/check-fail.out" 2>&1; then
		fail "drift check accepted $label"
	fi
	file_has "$TMP/check-fail.out" "$needle" "drift rejection: $label"
}
next_build=$((build_number + 1))
expect_check_fail "expected version mismatch" \
	"expected version 9.9.9 does not match leptoskit.toml app.version $version" \
	--root "$ROOT" --expect-version 9.9.9
expect_check_fail "expected build mismatch" \
	"expected build number $next_build does not match build.json build $build_number" \
	--root "$ROOT" --expect-build "$next_build"

# Workflow guards: signing follows the guarded release workflow_run or a later
# published stable release, deduplicates both, validates readiness, and never
# exposes secrets to pull requests.
for workflow in ios-store android-store; do
	path="$ROOT/.github/workflows/$workflow.yml"
	file_has "$path" "  workflow_run:" "$workflow workflow_run trigger"
	file_has "$path" "    workflows: [release]" "$workflow release workflow source"
	file_has "$path" "    types: [completed]" "$workflow completion trigger"
	file_has "$path" "  release:" "$workflow published release trigger"
	file_has "$path" "    types: [published]" "$workflow published release trigger type"
	file_has "$path" "github.event_name == 'release'" "$workflow published release event guard"
	file_has "$path" "github.event.release.prerelease == false" "$workflow stable release guard"
	file_has "$path" "github.event.workflow_run.head_sha" "$workflow exact head_sha checkout"
	file_has "$path" "github.event.workflow_run.path == '.github/workflows/release.yml'" "$workflow release file guard"
	file_has "$path" "tool/store/check_release_version.sh" "$workflow centralized metadata checker"
	file_has "$path" "tool/store/check_signing_readiness.sh" "$workflow protected readiness check"
	file_has "$path" "display_title == \$title" "$workflow deduplicates automatic signing runs"
	file_has "$path" "skipping duplicate signing" "$workflow duplicate skip path"
	file_lacks "$path" "github.run_number" "$workflow checked-in counter instead of run number"
	file_lacks "$path" "read_build_number" "$workflow must reuse checked-in build parser"
	file_lacks "$path" "read_lock_version" "$workflow must reuse checked-in lock parser"
	file_lacks "$path" "  push:" "$workflow no duplicate push signing trigger"
	file_lacks "$path" "  pull_request" "$workflow no secret exposure to pull requests"
	file_lacks "$path" "lk publish" "$workflow must not publish"
done
for workflow in ios-store android-store; do
	path="$ROOT/.github/workflows/$workflow.yml"
	file_has "$path" "ref: \${{ github.event_name == 'workflow_run' && github.event.workflow_run.head_sha || github.sha }}" "$workflow immutable checkout ref"
	file_has "$path" "github.event.workflow_run.head_repository.full_name == 'verilyfun/verily'" "$workflow repository origin guard"
done
file_has "$ROOT/.github/workflows/ios-store.yml" "github.event.workflow_run.event == 'push'" "ios release push guard"
file_has "$ROOT/.github/workflows/android-store.yml" "github.event.workflow_run.event == 'push'" "android release push guard"
for script in tool/store/ios/release.sh tool/store/android/release.sh; do
	file_has "$ROOT/$script" "tool/store/check_release_version.sh" "$script reuses checked-in metadata checker"
	file_lacks "$ROOT/$script" "read_build_number" "$script must reuse checked-in build parser"
	file_lacks "$ROOT/$script" "read_lock_version" "$script must reuse checked-in lock parser"
	file_has "$ROOT/$script" "fun.verily.app" "$script uses fun.verily.app"
done

# Every OpenBudget field contract name is present in the matching profile and
# protected signing invocation.
for field in IOS_TEAM_ID IOS_DISTRIBUTION_CERTIFICATE_P12 \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD IOS_PROVISIONING_PROFILE; do
	file_has "$ROOT/tool/store/ios/monosecret.toml" "field = \"$field\"" "iOS field $field"
	file_has "$ROOT/.github/workflows/ios-store.yml" "--include $field" "iOS workflow include $field"
done
for field in PLAY_KEYSTORE_BASE64 PLAY_KEYSTORE_PASSWORD PLAY_KEY_ALIAS PLAY_KEY_PASSWORD; do
	file_has "$ROOT/tool/store/android/monosecret.toml" "[profiles.play_aab.$field]" "Android field $field"
	file_has "$ROOT/.github/workflows/android-store.yml" "--include $field" "Android workflow include $field"
done
for field in KEYSTORE_BASE64 KEYSTORE_PASSWORD KEY_ALIAS KEY_PASSWORD; do
	file_has "$ROOT/tool/store/android/monosecret.toml" "field = \"$field\"" "Android 1Password field $field"
done
file_has "$ROOT/tool/store/ios/monosecret.toml" 'uri = "onepassword+token://verily"' "iOS vault provider"
file_has "$ROOT/tool/store/android/monosecret.toml" 'uri = "onepassword+token://verily"' "Android vault provider"
file_has "$ROOT/ios/Info.plist" "<string>fun.verily.app</string>" "iOS bundle id"
file_has "$ROOT/android/app/build.gradle.kts" 'fun.verily.app' "Android application id"
file_has "$ROOT/.github/workflows/ios-store.yml" 'fun.verily.app' "iOS workflow bundle guard"
file_has "$ROOT/.github/workflows/android-store.yml" 'fun.verily.app' "Android workflow package guard"

make_fixture() {
	local dir="$1"
	rm -rf "$dir"
	mkdir -p "$dir"
	cp "$ROOT/Cargo.toml" "$ROOT/Cargo.lock" "$ROOT/leptoskit.toml" \
		"$ROOT/build.json" "$dir/"
}

drift="$TMP/drift"
make_fixture "$drift"
replace_in_file 's/^version = "[^"]*"/version = "9.9.9"/' "$drift/Cargo.toml"
expect_check_fail "mismatched Cargo.toml version" "does not match root Cargo.toml" --root "$drift"

make_fixture "$drift"
replace_in_file 's/^version = "[^"]*"/version = "9.9.9"/' "$drift/leptoskit.toml"
expect_check_fail "mismatched leptoskit.toml version" "does not match root Cargo.toml" --root "$drift"

make_fixture "$drift"
replace_lock_root_version "$drift/Cargo.lock" 9.9.9
expect_check_fail "mismatched Cargo.lock root version" "Cargo.lock verily_kit version 9.9.9" --root "$drift"

make_fixture "$drift"
printf '{\n  "build": %s\n}\n' "$build_number" >"$drift/build.json"
bash "$CHECK" --root "$drift" >/dev/null || fail "checker rejected a valid multiline build.json"

for bad in '{"build":0}' '{"build":-1}' '{"build":"1"}' '{"build":1.5}' \
	'{"build":1,"other":2}' '{}' '[]' '{"build":1 2}' '{"build":01}' \
	'{"build":1.0}' '{"build":2100000001}' '{"build":1}{"build":1}'; do
	make_fixture "$drift"
	printf '%s\n' "$bad" >"$drift/build.json"
	expect_check_fail "invalid build.json $bad" \
		"build.json must contain a single positive integer build field" --root "$drift"
done
make_fixture "$drift"
rm "$drift/build.json"
expect_check_fail "missing build.json" "build.json is missing" --root "$drift"

echo "Release version synchronization tests passed."
