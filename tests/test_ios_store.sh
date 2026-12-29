#!/usr/bin/env bash
# Offline signing contract tests for Verily iOS App Store automation.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKFLOW="$ROOT/.github/workflows/ios-store.yml"
TOOLS="$ROOT/tool/store/ios"
MONOSECRET="$TOOLS/monosecret.toml"
RELEASE="$TOOLS/release.sh"
INSTALLER="$TOOLS/install-tools.sh"
XCODE_SCRIPT="$TOOLS/validate-xcode.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-ios-store-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT
REAL_BASE64="$(command -v base64)"
REAL_SHA256SUM="$(command -v sha256sum || true)"
REAL_SHASUM="$(command -v shasum || true)"
export REAL_BASE64 REAL_SHA256SUM REAL_SHASUM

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
file_has() {
	grep -Fq -- "$2" "$1" || fail "$3: missing [$2] in $1"
}
file_lacks() {
	! grep -Fq -- "$2" "$1" || fail "$3: unexpected [$2] in $1"
}
job_block() {
	awk -v job="$1" '
		$0 == "  " job ":" { on = 1 }
		on && /^  [A-Za-z0-9_-]+:/ && $0 != "  " job ":" { exit }
		on { print }
	' "$WORKFLOW"
}
step_run() {
	awk -v name="$1" '
		$0 == "      - name: " name { s = 1; next }
		s && /^      - / { exit }
		s && $0 == "        run: |" { r = 1; next }
		r {
			if ($0 == "") { print ""; next }
			if (substr($0, 1, 10) == "          ") { print substr($0, 11); next }
			exit
		}
		END { if (!s) exit 2 }
	' "$WORKFLOW"
}
flag_value() {
	awk -v flag="ARG $2" '$0 == flag { getline; print; exit }' "$1"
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

# ---------------------------------------------------------------------------
# Static workflow, MonoSecret, installer and release boundaries.
# ---------------------------------------------------------------------------
for required in \
	"  workflow_run:" "    workflows: [release, store-release-published]" "    types: [completed]" \
	"  workflow_dispatch:" "      dry_run:" "        default: true" "permissions: {}" \
	"  group: ios-store-release-\${{ github.event.workflow_run.head_sha || github.sha }}" \
	"  cancel-in-progress: false"; do
	file_has "$WORKFLOW" "$required" "workflow trigger/concurrency"
done
for bad in "  push:" "  release:" "  pull_request:" "  schedule:" \
	"contents: write" "id-token" "upload-artifact" "set -x" "altool" \
	"--upload-app" "--submit" "APP_STORE_CONNECT" "releaseType"; do
	file_lacks "$WORKFLOW" "$bad" "workflow scope guard"
done
[[ $(grep -Fc "permissions:" "$WORKFLOW") -eq 4 ]] || fail "expected top-level plus three job permission blocks"
[[ $(grep -Fc "      contents: read" "$WORKFLOW") -eq 3 ]] || fail "each job must request read-only contents"
[[ $(grep -Fc "persist-credentials: false" "$WORKFLOW") -eq 3 ]] || fail "all checkouts must disable credential persistence"
[[ $(grep -Fc "fetch-depth: 0" "$WORKFLOW") -eq 3 ]] || fail "all checkouts must fetch full history and tags"
[[ $(grep -Fc "secrets." "$WORKFLOW") -eq 1 ]] || fail "only the protected signing token may be referenced"
while IFS= read -r line; do
	case "$line" in
	*": \${{ secrets."*) ;;
	*) fail "secret interpolation outside a step env mapping: $line" ;;
	esac
done < <(grep -E "\$\{\{[[:space:]]*secrets\." "$WORKFLOW")
while IFS= read -r line; do
	case "$line" in
	*"@ "[0-9a-f]*) fail "unpinned action: $line" ;;
	esac
done < <(grep -E '^[[:space:]]+- uses:' "$WORKFLOW" || true)
file_has "$WORKFLOW" "actions/checkout@11d5960a326750d5838078e36cf38b85af677262" "pinned checkout action"
file_has "$WORKFLOW" "dtolnay/rust-toolchain@6bed0761d98439e5a578e2877258200ad565ba87" "pinned rust action"
file_has "$WORKFLOW" "toolchain: nightly-2026-10-21" "pinned Rust toolchain"
file_has "$WORKFLOW" "targets: wasm32-unknown-unknown,aarch64-apple-ios" "iOS and Wasm targets"
file_has "$WORKFLOW" "runs-on: macos-15" "macOS runner"
file_has "$WORKFLOW" "tool/store/ios/validate-xcode.sh" "shared Xcode validation"
file_has "$WORKFLOW" "tool/store/ios/install-tools.sh --with-monosecret" "signed tool installer"
file_has "$WORKFLOW" "--file tool/store/ios/monosecret.toml" "isolated MonoSecret file"
file_has "$WORKFLOW" "run --profile ios_store" "isolated MonoSecret profile"
file_has "$WORKFLOW" "name: ios-store" "protected environment"
for field in IOS_TEAM_ID IOS_DISTRIBUTION_CERTIFICATE_P12 \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD IOS_PROVISIONING_PROFILE; do
	file_has "$WORKFLOW" "--include $field" "isolated include $field"
done
preflight_job="$(job_block preflight)"
dry_run_job="$(job_block dry-run)"
signed_job="$(job_block signed-build)"
for needle in "github.repository == 'verilyfun/verily'" "github.ref == 'refs/heads/main'" \
	"github.event.workflow_run.conclusion == 'success'" \
	"github.event.workflow_run.event == 'push'" \
	"github.event.workflow_run.path == '.github/workflows/release.yml'" \
	"github.event.workflow_run.event == 'release'" \
	"github.event.workflow_run.path == '.github/workflows/store-release-published.yml'" \
	"github.event.workflow_run.head_repository.full_name == 'verilyfun/verily'" \
	"github.event.workflow_run.head_sha"; do
	need "$preflight_job" "$needle" "preflight source guard"
done
for needle in "refs/remotes/origin/main:tool/release_source.sh" "refs/tags/" \
	"gh api" "tool/store/check_release_version.sh" "fun.verily.app" \
	".draft == false" ".prerelease == false" ".published_at | type) == \"string\"" \
	"tool/store/check_signing_readiness.sh" \
	"ios-store.yml/runs?per_page=100" "display_title == \$title" \
	"skipping duplicate signing" "route=release-signal" "route=tag" \
	"unsupported release workflow_run path" \
	"published release signal tag" "refs/heads/main" \
	"is_release=false" "skipping automatic iOS build" "GITHUB_OUTPUT"; do
	need "$preflight_job" "$needle" "inline source gate"
done
for bad in "secrets." "OP_SERVICE_ACCOUNT_TOKEN" "environment:" "monosecret --file" \
	"security" "codesign" "IOS_TEAM_ID" "IOS_DISTRIBUTION_CERTIFICATE_P12"; do
	forbid "$preflight_job" "$bad" "preflight credential boundary"
done
for bad in "secrets." "OP_SERVICE_ACCOUNT_TOKEN" "environment:" "monosecret --file" \
	"security" "codesign" "IOS_TEAM_ID" "IOS_DISTRIBUTION_CERTIFICATE_P12" \
	"--with-monosecret" "cache.agilebits.com"; do
	forbid "$dry_run_job" "$bad" "dry run credential boundary"
done
need "$dry_run_job" "bash tool/store/ios/release.sh dry-run" "dry run script"
need "$dry_run_job" "--build-number \"\$BUILD_NUMBER\"" "dry run build number"
forbid "$WORKFLOW" "github.run_number" "must not use run number"
forbid "$WORKFLOW" "RUN_NUMBER" "must not use run number"
need "$signed_job" "name: ios-store" "protected signing environment"
need "$signed_job" "secrets.OP_SERVICE_ACCOUNT_TOKEN" "protected environment token"
need "$signed_job" "github.ref == 'refs/heads/main'" "signed main branch restriction"
need "$signed_job" "Re-verify immutable origin commit, tag and checked-in versions" "signed source recheck"
need "$signed_job" "bash tool/store/check_release_version.sh --root \"\$PWD\"" "signed metadata recheck"
need "$signed_job" "route=release-signal" "signed published signal reverify"
need "$signed_job" "WORKFLOW_PATH == .github/workflows/store-release-published.yml" "signed signal path reverify"
need "$signed_job" "bash tool/store/check_signing_readiness.sh \"\$source_sha\"" "signed protected readiness recheck"
need "$signed_job" 'git show "$origin_main:tool/release_source.sh"' "signed job asks the copy of the check on main"
need "$signed_job" "GH_TOKEN: \${{ github.token }}" "signed readiness read token"
need "$signed_job" "bash tool/store/ios/release.sh signed-build" "signed build script"
need "$signed_job" "bash tool/store/ios/install-tools.sh --with-monosecret" "signed tool install"
for bad in "APP_STORE_CONNECT" "altool" "--upload-app" "--submit" "IOS_PUBLISH" "lk publish"; do
	forbid "$WORKFLOW" "$bad" "store upload scope"
done

tool_files="$(cd "$TOOLS" && find . -maxdepth 1 -type f -print | LC_ALL=C sort)"
expected_tool_files="$(printf './install-tools.sh\n./monosecret.toml\n./release.sh\n./validate-xcode.sh')"
[[ $tool_files == "$expected_tool_files" ]] ||
	fail "tool/store/ios must contain only install-tools.sh, monosecret.toml, release.sh and validate-xcode.sh"

profile_section="$(awk '/^\[profiles\.ios_store\.defaults\]$/ { f = 1 } f { print }' "$MONOSECRET")"
need "$profile_section" "inherit = false" "ios_store isolation"
need "$profile_section" "providers = [\"verily_1password\"]" "1Password provider"
need "$profile_section" "op://verily/ios-store/" "vault item refs"
need "$(cat "$MONOSECRET")" "uri = \"onepassword+token://verily\"" "verily vault provider"
need "$profile_section" 'ref = { item = "ios-store", field = "IOS_TEAM_ID" }' "team field ref"
need "$profile_section" 'ref = { item = "ios-store", field = "IOS_DISTRIBUTION_CERTIFICATE_P12" }' "p12 field ref"
need "$profile_section" 'ref = { item = "ios-store", field = "IOS_DISTRIBUTION_CERTIFICATE_PASSWORD" }' "p12 password field ref"
need "$profile_section" 'ref = { item = "ios-store", field = "IOS_PROVISIONING_PROFILE" }' "profile field ref"
need "$profile_section" "ephemeral = true" "ephemeral service account token"
need "$profile_section" "providers = [\"env\"]" "env-only service account token"
[[ $(grep -Fc 'ref = {' <<<"$profile_section") -eq 4 ]] || fail "ios_store profile must resolve exactly four fields"
for bad in "ios-review" "APP_STORE_CONNECT" "DATABASE_URL" "VERILY_RESEND_API_KEY"; do
	forbid "$profile_section" "$bad" "ios_store profile isolation"
done

for needle in "LEPTOSKIT_VERSION=0.5.2" "MONOSECRET_VERSION=0.5.5" \
	"ONEPASSWORD_VERSION=2.43.0" "BINARYEN_MIN_VERSION=110" \
	"leptoskit-\${target}-v\${LEPTOSKIT_VERSION}" \
	"monosecret-\${target}-v\${MONOSECRET_VERSION}" ".sha256" \
	"SHA-256 verification failed" "leptoskit \$LEPTOSKIT_VERSION" \
	"monosecret \$MONOSECRET_VERSION" "wasm-opt version" "cache.agilebits.com/dist/1P/op2/pkg/v\${ONEPASSWORD_VERSION}" \
	"op.sig" "unexpected 1Password CLI version"; do
	file_has "$INSTALLER" "$needle" "pinned tool installer"
done
file_lacks "$INSTALLER" "cargo install" "installer must use pinned binaries"

for needle in "set -euo pipefail" "xcode-select -p" "xcodebuild -version" \
	"xcrun --sdk iphoneos --show-sdk-version" "beta Xcode is not allowed" "DEVELOPER_DIR=" \
	"refusing unavailable or beta Xcode"; do
	file_has "$XCODE_SCRIPT" "$needle" "shared Xcode validation guard"
done
file_lacks "$XCODE_SCRIPT" "OP_SERVICE_ACCOUNT_TOKEN" "Xcode script credential boundary"
file_lacks "$XCODE_SCRIPT" "IOS_TEAM_ID" "Xcode script credential boundary"
file_lacks "$RELEASE" "set -x" "release script must not trace secrets"
for needle in "trap 'cleanup_all' EXIT" "trap 'exit 130' INT" "trap 'exit 143' TERM" \
	"security create-keychain" "security import" "security set-key-partition-list" \
	"security delete-keychain" "security list-keychains -d user -s" \
	"security default-keychain -d user -s" "security cms -D -i" \
	"LEPTOSKIT_IOS_SIGNING_STYLE=manual" "LEPTOSKIT_IOS_CODE_SIGN_IDENTITY" \
	"LEPTOSKIT_IOS_PROVISIONING_PROFILE" \
	"lk build --release --platform ios --unsigned --build-number" \
	"lk build --release --platform ios --export-method app-store-connect" \
	"codesign --verify --deep --strict" "embedded.mobileprovision" \
	"readonly SYSTEM_PLUTIL=/usr/bin/plutil" \
	"-extract TeamIdentifier raw -expect array" \
	"-extract TeamIdentifier.0 raw -expect string" \
	"-extract Entitlements.get-task-allow raw -expect bool" \
	"-extract ExpirationDate raw -expect date" \
	"ProvisionsAllDevices" "must not be an enterprise profile" \
	"unset IOS_TEAM_ID" "unset p12_b64" "unset profile_b64" \
	"raw build output suppressed" "raw security output suppressed" \
	"build.json" "tool/store/check_release_version.sh" "does not match expected"; do
	file_has "$RELEASE" "$needle" "release script safety"
done
if grep -nE '(^|[^[:alnum:]_/])plutil([^[:alnum:]_]|$)' "$RELEASE"; then
	fail "release script must call the absolute macOS system plutil path"
fi
for bad in "TeamIdentifier json" "ExpirationDate xml1" "ProvisionedDevices json"; do
	file_lacks "$RELEASE" "$bad" "release script typed profile reads"
done
for bad in "altool" "xcrun" "--upload-app" "APP_STORE_CONNECT" "releaseType" "--submit" "lk publish" "review-submit" "custody"; do
	file_lacks "$RELEASE" "$bad" "release script scope guard"
done
file_lacks "$WORKFLOW" "--app-target" "workflow uses the named app platform, not an absent target"

# ---------------------------------------------------------------------------
# Shared Xcode validation tests with mocked tools.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/xcode-bin" "$TMP/xcode-apps"
cat >"$TMP/xcode-bin/xcode-select" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ${1:-} == -p ]]
printf '%s\n' "${MOCK_DEFAULT_DEVELOPER_DIR:?}"
EOF
cat >"$TMP/xcode-bin/xcodebuild" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
dir="${DEVELOPER_DIR:-${MOCK_DEFAULT_DEVELOPER_DIR:-}}"
printf 'xcodebuild %s DEVELOPER_DIR=%s\n' "$*" "$dir" >>"${MOCK_XCODE_LOG:?}"
[[ ${1:-} == -version ]] || exit 2
[[ -n $dir && -f $dir/.mock-xcode-version ]] || { printf 'xcodebuild: error: unavailable\n' >&2; exit 1; }
cat "$dir/.mock-xcode-version"
EOF
cat >"$TMP/xcode-bin/xcrun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
dir="${DEVELOPER_DIR:-${MOCK_DEFAULT_DEVELOPER_DIR:-}}"
printf 'xcrun %s DEVELOPER_DIR=%s\n' "$*" "$dir" >>"${MOCK_XCODE_LOG:?}"
[[ ${1:-} == --sdk && ${2:-} == iphoneos && ${3:-} == --show-sdk-version ]] || exit 2
[[ -n $dir && -f $dir/.mock-sdk-version ]] || { printf 'xcrun: error: unavailable\n' >&2; exit 1; }
cat "$dir/.mock-sdk-version"
EOF
chmod +x "$TMP/xcode-bin/"{xcode-select,xcodebuild,xcrun}
make_mock_xcode() {
	local apps="$1" name="$2" version="$3" sdk="$4"
	local dev="$apps/$name.app/Contents/Developer"
	mkdir -p "$dev"
	printf 'Xcode %s\nBuild version 17A000\n' "$version" >"$dev/.mock-xcode-version"
	printf '%s\n' "$sdk" >"$dev/.mock-sdk-version"
}
run_xcode_gate() {
	local apps="$1" default_dir="$2" output="$3"
	: >"$TMP/xcode.log"
	: >"$TMP/xcode-github-env"
	(
		cd "$TMP" && env -u OP_SERVICE_ACCOUNT_TOKEN -u IOS_TEAM_ID \
			-u IOS_DISTRIBUTION_CERTIFICATE_P12 \
			-u IOS_DISTRIBUTION_CERTIFICATE_PASSWORD \
			-u IOS_PROVISIONING_PROFILE \
			PATH="$TMP/xcode-bin:$PATH" XCODE_APPLICATIONS_DIR="$apps" \
			DEVELOPER_DIR= MOCK_DEFAULT_DEVELOPER_DIR="$default_dir" \
			MOCK_XCODE_LOG="$TMP/xcode.log" GITHUB_ENV="$TMP/xcode-github-env" \
			bash "$XCODE_SCRIPT"
	) >"$output" 2>&1
}
rm -rf "$TMP/xcode-apps"; mkdir -p "$TMP/xcode-apps"
make_mock_xcode "$TMP/xcode-apps" "Xcode_16.4" "16.4" "18.4"
make_mock_xcode "$TMP/xcode-apps" "Xcode_26.0" "26.0" "26.0"
make_mock_xcode "$TMP/xcode-apps" "Xcode_26.1_beta" "26.1 beta 2" "26.1"
if ! run_xcode_gate "$TMP/xcode-apps" "$TMP/xcode-apps/Xcode_16.4.app/Contents/Developer" "$TMP/xcode-select.out"; then
	cat "$TMP/xcode-select.out" >&2
	fail "Xcode validation failed to select a qualifying stable Xcode"
fi
need "$(cat "$TMP/xcode-select.out")" "Selected stable Xcode 26.0" "Xcode selection notice"
need "$(cat "$TMP/xcode-select.out")" "iPhoneOS SDK 26.0" "Xcode SDK notice"
file_has "$TMP/xcode-github-env" "DEVELOPER_DIR=$TMP/xcode-apps/Xcode_26.0.app/Contents/Developer" "selected Xcode GITHUB_ENV"
forbid "$(cat "$TMP/xcode-github-env")" "26.1_beta" "beta selection guard"

rm -rf "$TMP/xcode-apps"; mkdir -p "$TMP/xcode-apps"
make_mock_xcode "$TMP/xcode-apps" "Xcode_26.0" "26.0" "26.0"
if ! run_xcode_gate "$TMP/xcode-apps" "$TMP/xcode-apps/Xcode_26.0.app/Contents/Developer" "$TMP/xcode-default.out"; then
	fail "Xcode validation rejected a qualifying default"
fi
need "$(cat "$TMP/xcode-default.out")" "Using default stable Xcode 26.0" "default Xcode notice"
[[ ! -s $TMP/xcode-github-env ]] || fail "qualifying default Xcode must not write DEVELOPER_DIR"

for case in old-xcode old-sdk beta missing; do
	rm -rf "$TMP/xcode-apps"; mkdir -p "$TMP/xcode-apps"
	case "$case" in
	old-xcode)
		make_mock_xcode "$TMP/xcode-apps" "Xcode_16.4" "16.4" "18.4"
		default="$TMP/xcode-apps/Xcode_16.4.app/Contents/Developer"
		needle="Xcode 16.4 is older than 26"
		;;
	old-sdk)
		make_mock_xcode "$TMP/xcode-apps" "Xcode_26.0" "26.0" "25.4"
		default="$TMP/xcode-apps/Xcode_26.0.app/Contents/Developer"
		needle="iPhoneOS SDK 25.4 is older than 26"
		;;
	beta)
		make_mock_xcode "$TMP/xcode-apps" "Xcode_26.0_beta" "26.0 beta 1" "26.0"
		default="$TMP/xcode-apps/Xcode_26.0_beta.app/Contents/Developer"
		needle="beta Xcode is not allowed"
		;;
	missing)
		default="$TMP/xcode-apps/Xcode_missing.app/Contents/Developer"
		needle="developer directory is unavailable"
		;;
	esac
	if run_xcode_gate "$TMP/xcode-apps" "$default" "$TMP/xcode-fail.out"; then
		fail "Xcode validation accepted $case"
	fi
	need "$(cat "$TMP/xcode-fail.out")" "$needle" "Xcode rejection $case"
	[[ ! -s $TMP/xcode-github-env ]] || fail "Xcode failure $case must not write DEVELOPER_DIR"
done

# ---------------------------------------------------------------------------
# Inline workflow source gate against fixture repositories and mocked gh.
# ---------------------------------------------------------------------------
step_run "verify immutable stable main release source inline" >"$TMP/source-gate.sh" ||
	fail "could not extract inline source gate"
[ -s "$TMP/source-gate.sh" ] || fail "inline source gate is empty"
bash -n "$TMP/source-gate.sh" || fail "inline source gate has syntax errors"
command -v jq >/dev/null 2>&1 || fail "jq is required"

mkdir -p "$TMP/gate-bin"
cat >"$TMP/gate-bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'gh %s\n' "$*" >> "${MOCK_GH_LOG:?}"
if [ "${MOCK_GH_FAIL:-0}" = 1 ]; then
	printf 'RAW_GH_FAILURE_SENTINEL\n' >&2
	exit 7
fi
case "$*" in
"api repos/verilyfun/verily/releases/tags/"*)
	if [ -n "${MOCK_RELEASE_JSON:-}" ]; then printf '%s\n' "$MOCK_RELEASE_JSON"; else printf 'HTTP 404: Not Found\n' >&2; exit 1; fi
	;;
"api --paginate --slurp repos/verilyfun/verily/actions/workflows/ios-store.yml/runs?per_page=100")
	if [ -n "${MOCK_PRIOR_RUNS:-}" ]; then printf '%s\n' "$MOCK_PRIOR_RUNS"; else printf '%s\n' '[{"workflow_runs":[]}]'; fi
	;;
"api --paginate --slurp repos/verilyfun/verily/actions/runs/"*"/jobs?filter=all&per_page=100")
	if [ -n "${MOCK_PRIOR_JOBS:-}" ]; then printf '%s\n' "$MOCK_PRIOR_JOBS"; else printf '%s\n' '[{"jobs":[]}]'; fi
	;;
"api repos/verilyfun/verily/actions/workflows/signing-readiness.yml/runs?head_sha="*) printf '%s\n' "${MOCK_READINESS_RUNS:-}" ;;
"api repos/verilyfun/verily/actions/runs/12/jobs?filter=latest&per_page=100") printf '%s\n' "${MOCK_READINESS_JOBS:-}" ;;
*)
	printf 'unexpected gh call: %s\n' "$*" >&2
	exit 2
	;;
esac
EOF
chmod +x "$TMP/gate-bin/gh"

make_gate_repo() {
	local dir="$1" cargo_version="${2:-0.1.0}" app_version="${3:-0.1.0}" bundle_id="${4:-fun.verily.app}" build_number="${5:-7}"
	rm -rf "$dir"
	mkdir -p "$dir/ios" "$dir/tool/store"
	git init -q "$dir"
	git -C "$dir" symbolic-ref HEAD refs/heads/main
	git -C "$dir" config user.name "Verily Test"
	git -C "$dir" config user.email "test@verily.invalid"
	cat >"$dir/Cargo.toml" <<EOF
[package]
name = "verily_kit"
version = "$cargo_version"
edition = "2024"
EOF
	cat >"$dir/leptoskit.toml" <<EOF
[app]
name = "verily_kit"
version = "$app_version"
platforms = ["web", "ios", "android"]

[native]
package_id = "$bundle_id"
EOF
	[ -d "$dir/ios" ] || mkdir -p "$dir/ios"
	cat >"$dir/Cargo.lock" <<EOF
# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "verily_kit"
version = "$cargo_version"

[[package]]
name = "verily_kit_app"
version = "0.1.0"
EOF
	printf '{\n  "build": %s\n}\n' "$build_number" >"$dir/build.json"
	cp "$ROOT/ios/Info.plist" "$dir/ios/Info.plist"
	cp "$ROOT/tool/store/check_release_version.sh" "$dir/tool/store/check_release_version.sh"
	cp "$ROOT/tool/store/check_signing_readiness.sh" "$dir/tool/store/check_signing_readiness.sh"
	cp "$ROOT/tool/release_source.sh" "$dir/tool/release_source.sh"
	git -C "$dir" add .
	git -C "$dir" commit -q -m "fixture"
	git -C "$dir" update-ref refs/remotes/origin/main HEAD
	git -C "$dir" rev-parse HEAD
}
run_gate() {
	local repo="$1" event="$2" sha="$3" dry_run="$4" release_json="${5:-}" head_branch="${6:-v0.1.0}"
	local readiness_runs readiness_jobs env_name path wf_event ref=refs/heads/main
	readiness_runs="${MOCK_READINESS_RUNS:-$(jq -cn --arg sha "${READY_SHA:-$sha}" '{workflow_runs:[{id:12,head_sha:$sha,head_branch:"main",event:"push",path:".github/workflows/signing-readiness.yml",repository:{full_name:"verilyfun/verily"},head_repository:{full_name:"verilyfun/verily"},status:"completed",conclusion:"success",run_number:1,run_attempt:1,run_started_at:"2026-01-01T00:00:00Z"}]}')}"
	readiness_jobs="${MOCK_READINESS_JOBS:-$(printf '%s\n' 'Reject inherited signing token' 'Android Play signing token present' 'iOS signing token present' | jq -R --arg sha "${READY_SHA:-$sha}" '{name:.,head_sha:$sha,status:"completed",conclusion:"success"}' | jq -s '{jobs:.}')}"
	case "$event" in
	workflow_run) env_name=workflow_run; path=.github/workflows/release.yml; wf_event=push ;;
	release-signal) env_name=workflow_run; path=.github/workflows/store-release-published.yml; wf_event=release ;;
	workflow_dispatch) env_name=workflow_dispatch; path=; wf_event=; head_branch= ;;
	release) env_name=release; path=; wf_event=; ref=refs/tags/v0.1.0 ;;
	*) fail "unknown test event $event" ;;
	esac
	: >"$TMP/gh.log"
	: >"$TMP/github.out"
	(cd "$repo" && env PATH="$TMP/gate-bin:$PATH" \
		EVENT_NAME="$env_name" EXPECTED_SHA="$sha" DRY_RUN="$dry_run" \
		REF="${MOCK_REF-$ref}" \
		WORKFLOW_CONCLUSION="${MOCK_WORKFLOW_CONCLUSION-success}" \
		WORKFLOW_EVENT="${MOCK_WORKFLOW_EVENT-$wf_event}" \
		WORKFLOW_PATH="${MOCK_WORKFLOW_PATH-$path}" \
		WORKFLOW_HEAD_BRANCH="$head_branch" \
		WORKFLOW_HEAD_REPOSITORY="${MOCK_WORKFLOW_HEAD_REPOSITORY-verilyfun/verily}" \
		GH_TOKEN=fixture-token GITHUB_REPOSITORY=verilyfun/verily \
		GITHUB_OUTPUT="$TMP/github.out" MOCK_GH_LOG="$TMP/gh.log" \
		MOCK_RELEASE_JSON="$release_json" \
		MOCK_PRIOR_RUNS="${MOCK_PRIOR_RUNS:-}" MOCK_PRIOR_JOBS="${MOCK_PRIOR_JOBS:-}" \
		MOCK_READINESS_RUNS="$readiness_runs" MOCK_READINESS_JOBS="$readiness_jobs" \
		bash "$TMP/source-gate.sh") >"$TMP/gate.out" 2>&1
}
VALID_RELEASE_JSON='{"tag_name":"v0.1.0","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z"}'

repo="$TMP/gate-release"
sha="$(make_gate_repo "$repo")"
git -C "$repo" tag -a v0.1.0 -m "release fixture" "$sha"
if ! run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	cat "$TMP/gate.out" >&2
	fail "inline gate rejected automatic published stable release"
fi
file_has "$TMP/github.out" "sha=$sha" "gate SHA output"
file_has "$TMP/github.out" "version=0.1.0" "gate version output"
file_has "$TMP/github.out" "build_number=7" "gate build output"
file_has "$TMP/github.out" "app_name=verily_kit" "gate app name output"
file_has "$TMP/github.out" "bundle_id=fun.verily.app" "gate bundle output"
file_has "$TMP/github.out" "is_release=true" "gate release output"
file_has "$TMP/gh.log" "repos/verilyfun/verily/releases/tags/v0.1.0" "published release lookup"
file_has "$TMP/gh.log" "signing-readiness.yml/runs?head_sha=$sha" "protected preflight readiness lookup"
if ! run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" refs/tags/v0.1.0; then
	fail "inline gate rejected refs/tags release workflow head_branch"
fi
if ! run_gate "$repo" release-signal "$sha" false "$VALID_RELEASE_JSON" "unexpected-release-head-branch"; then
	cat "$TMP/gate.out" >&2
	fail "inline gate rejected later published stable release signal"
fi
file_has "$TMP/github.out" "is_release=true" "published release signal output"
if run_gate "$repo" workflow_run "$sha" false "" v0.1.0; then
	fail "inline gate accepted tag route before GitHub release publication"
fi
need "$(cat "$TMP/gate.out")" "published GitHub release for v0.1.0 was not found" "delayed publication tag route rejection"
if ! run_gate "$repo" release-signal "$sha" false "$VALID_RELEASE_JSON" "refs/heads/main"; then
	fail "inline gate rejected delayed matching stable release signal"
fi
file_has "$TMP/github.out" "is_release=true" "delayed publication signal output"
if run_gate "$repo" release "$sha" false "$VALID_RELEASE_JSON" "v0.1.0"; then
	fail "inline gate accepted direct release event outside main context"
fi
need "$(cat "$TMP/gate.out")" "signing workflows must run on refs/heads/main" "direct release tag ref rejection"
if ( export MOCK_REF=refs/heads/main; run_gate "$repo" release "$sha" false "$VALID_RELEASE_JSON" "v0.1.0" ); then
	fail "inline gate accepted direct release event"
fi
need "$(cat "$TMP/gate.out")" "unsupported event release" "direct release event rejection"
if MOCK_REF=refs/tags/v0.1.0 run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted non-main workflow run ref"
fi
need "$(cat "$TMP/gate.out")" "signing workflows must run on refs/heads/main" "main branch restriction"
for spec in \
	"MOCK_WORKFLOW_CONCLUSION|failure|release workflow_run must have succeeded" \
	"MOCK_WORKFLOW_HEAD_REPOSITORY|other/repo|release workflow_run must come from verilyfun/verily" \
	"MOCK_WORKFLOW_PATH|.github/workflows/other.yml|unsupported release workflow_run path" \
	"MOCK_WORKFLOW_EVENT|release|unsupported release workflow_run path"; do
	IFS='|' read -r key value needle <<<"$spec"
	if ( export "$key=$value"; run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0 ); then
		fail "inline gate accepted invalid route $key=$value"
	fi
	need "$(cat "$TMP/gate.out")" "$needle" "route rejection $key=$value"
done
if ( export MOCK_WORKFLOW_PATH=.github/workflows/store-release-published.yml MOCK_WORKFLOW_EVENT=push; \
	run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0 ); then
	fail "inline gate accepted signal workflow with push event"
fi
need "$(cat "$TMP/gate.out")" "unsupported release workflow_run path" "signal route wrong event rejection"
untagged_repo="$TMP/gate-untagged"
untagged_sha="$(make_gate_repo "$untagged_repo")"
if run_gate "$untagged_repo" release-signal "$untagged_sha" false "$VALID_RELEASE_JSON" "v0.1.0"; then
	fail "published release signal accepted missing tag"
fi
need "$(cat "$TMP/gate.out")" "published release signal tag v0.1.0 does not peel" "published signal tag rejection"
if MOCK_READINESS_RUNS='{"workflow_runs":[]}' run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted missing protected readiness evidence"
fi
need "$(cat "$TMP/gate.out")" "signing readiness did not succeed" "missing protected readiness rejection"
if MOCK_READINESS_RUNS='{"workflow_runs":[{"id":12,"head_sha":"'$sha'","head_branch":"main","event":"push","path":".github/workflows/signing-readiness.yml","repository":{"full_name":"verilyfun/verily"},"head_repository":{"full_name":"verilyfun/verily"},"status":"completed","conclusion":"failure","run_number":1,"run_attempt":1,"run_started_at":"2026-01-01T00:00:00Z"}]}' \
	run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted failed protected readiness evidence"
fi
need "$(cat "$TMP/gate.out")" "signing readiness did not succeed" "failed protected readiness rejection"
prior_runs='[{"workflow_runs":[{"id":55,"display_title":"ios-store '$sha'","event":"workflow_run"}]}]'
prior_jobs='[{"jobs":[{"name":"Build and validate signed iOS IPA","status":"completed","conclusion":"success"}]}]'
if ! MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS="$prior_jobs" \
	run_gate "$repo" release-signal "$sha" false "$VALID_RELEASE_JSON" "unexpected-release-head-branch"; then
	cat "$TMP/gate.out" >&2
	fail "deduplicated published release signal run failed"
fi
file_has "$TMP/github.out" "is_release=false" "duplicate published release skip output"
need "$(cat "$TMP/gate.out")" "skipping duplicate signing" "duplicate skip message"
if grep -Fq 'signing-readiness.yml/runs' "$TMP/gh.log"; then
	fail "duplicate automatic signing must skip before readiness lookup"
fi
if ! MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS="$prior_jobs" \
	run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "tag route should also deduplicate a prior same-SHA signing"
fi
file_has "$TMP/github.out" "is_release=false" "same-SHA tag route duplicate skip output"
if MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS='[{"jobs":[{"name":"Build and validate signed iOS IPA","status":"completed","conclusion":"failure"}]}]' \
	run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	:
else
	fail "prior failed signing must not suppress a new signing run"
fi
other_runs='[{"workflow_runs":[{"id":56,"display_title":"ios-store 4444444444444444444444444444444444444444","event":"workflow_run"}]}]'
if ! MOCK_PRIOR_RUNS="$other_runs" MOCK_PRIOR_JOBS="$prior_jobs" \
	run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "prior success for another SHA must not suppress this signing run"
fi
file_has "$TMP/github.out" "is_release=true" "different-SHA prior success output"
if ! run_gate "$repo" workflow_run "$sha" false "$VALID_RELEASE_JSON" refs/heads/other; then
	fail "inline gate failed instead of skipping an unrelated release workflow head_branch"
fi
file_has "$TMP/github.out" "is_release=false" "mismatched head branch output"
need "$(cat "$TMP/gate.out")" "not stable tag" "mismatched head branch skip message"

printf 'notes\n' >"$repo/notes.txt"
git -C "$repo" add notes.txt
git -C "$repo" commit -q -m "docs after release"
git -C "$repo" update-ref refs/remotes/origin/main HEAD
nontag_sha="$(git -C "$repo" rev-parse HEAD)"
if ! run_gate "$repo" workflow_run "$nontag_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	cat "$TMP/gate.out" >&2
	fail "inline gate failed on non-release automatic push"
fi
file_has "$TMP/github.out" "is_release=false" "non-release automatic output"
need "$(cat "$TMP/gate.out")" "skipping automatic iOS build" "non-release skip notice"
[[ ! -s $TMP/gh.log ]] || fail "non-release automatic push must not query releases"

if ! run_gate "$repo" workflow_dispatch "$nontag_sha" true "" ""; then
	cat "$TMP/gate.out" >&2
	fail "inline gate rejected manual dry run on main HEAD"
fi
file_has "$TMP/github.out" "is_release=false" "manual dry-run output"
[[ ! -s $TMP/gh.log ]] || fail "manual dry run must not query releases"
if run_gate "$repo" workflow_dispatch "$nontag_sha" false "" ""; then
	fail "inline gate accepted manual signed build on non-release main HEAD"
fi
need "$(cat "$TMP/gate.out")" "requires main HEAD to be the published stable release" "manual signed rejection"

release_repo="$TMP/gate-release-manual"
tagged_sha="$(make_gate_repo "$release_repo")"
git -C "$release_repo" tag -a v0.1.0 -m "release fixture" "$tagged_sha"
if ! run_gate "$release_repo" workflow_dispatch "$tagged_sha" true "" ""; then
	fail "inline gate rejected manual dry run on tagged commit"
fi
file_has "$TMP/github.out" "is_release=false" "manual dry-run tagged output"
[[ ! -s $TMP/gh.log ]] || fail "manual dry run on tagged commit must not query releases"
if ! run_gate "$release_repo" workflow_dispatch "$tagged_sha" false "$VALID_RELEASE_JSON" ""; then
	cat "$TMP/gate.out" >&2
	fail "inline gate rejected manual signed build on release commit"
fi
file_has "$TMP/github.out" "is_release=true" "manual signed release output"

if run_gate "$release_repo" workflow_run "0000000000000000000000000000000000000000" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted wrong SHA"
fi
need "$(cat "$TMP/gate.out")" "does not match expected" "wrong SHA rejection"
printf '\n# dirty\n' >>"$release_repo/leptoskit.toml"
if run_gate "$release_repo" workflow_run "$tagged_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted tracked modification"
fi
need "$(cat "$TMP/gate.out")" "tracked modifications" "dirty tree rejection"
git -C "$release_repo" checkout -- leptoskit.toml
git -C "$release_repo" update-ref -d refs/remotes/origin/main
if run_gate "$release_repo" workflow_run "$tagged_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted missing origin/main"
fi
need "$(cat "$TMP/gate.out")" "origin/main is missing" "missing origin/main rejection"
git -C "$release_repo" update-ref refs/remotes/origin/main "$tagged_sha"

nonmain="$TMP/gate-nonmain"
make_gate_repo "$nonmain" >/dev/null
git -C "$nonmain" checkout -q -b feature
printf 'feature\n' >"$nonmain/feature.txt"
git -C "$nonmain" add feature.txt
git -C "$nonmain" commit -q -m "feature"
nonmain_sha="$(git -C "$nonmain" rev-parse HEAD)"
if run_gate "$nonmain" workflow_dispatch "$nonmain_sha" true "" ""; then
	fail "inline gate accepted commit outside origin/main"
fi
need "$(cat "$TMP/gate.out")" "not on origin/main" "non-main ancestry rejection"

# A graduated release never lands on main. Its commit only sets the version of
# the main commit it was cut from.
make_cut() {
	local dir="$1" base file
	base="$(git -C "$dir" rev-parse HEAD)"
	printf 'later\n' >"$dir/later.txt"
	git -C "$dir" add later.txt; git -C "$dir" commit -q -m "feat: later"
	git -C "$dir" update-ref refs/remotes/origin/main HEAD
	git -C "$dir" checkout -q --detach "$base"
	for file in Cargo.toml leptoskit.toml; do
		sed 's/^version = "0\.1\.0"$/version = "0.2.0"/' "$dir/$file" >"$TMP/cut-file"
		cat "$TMP/cut-file" >"$dir/$file"
	done
	replace_lock_root_version "$dir/Cargo.lock" 0.2.0
	printf '{\n  "build": 43\n}\n' >"$dir/build.json"
	mkdir -p "$dir/.monochange/releases/abc"
	printf '{"version":"0.2.0","cut_base_commit":"%s"}\n' "$base" >"$dir/.monochange/releases/abc/release.json"
}
commit_cut() {
	git -C "$1" add -A; git -C "$1" commit -q -m "chore(release): release v0.2.0"
	git -C "$1" tag -a v0.2.0 -m "release fixture"
	git -C "$1" rev-parse HEAD
}
CUT_RELEASE_JSON='{"tag_name":"v0.2.0","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z"}'

cut_repo="$TMP/gate-cut"
cut_base="$(make_gate_repo "$cut_repo")"
make_cut "$cut_repo"
cut_sha="$(commit_cut "$cut_repo")"
if ! READY_SHA="$cut_base" run_gate "$cut_repo" release-signal "$cut_sha" false "$CUT_RELEASE_JSON" v0.2.0; then
	cat "$TMP/gate.out" >&2
	fail "inline gate rejected a graduated release"
fi
file_has "$TMP/github.out" "sha=$cut_sha" "graduated release sha output"
file_has "$TMP/github.out" "version=0.2.0" "graduated release version output"
file_has "$TMP/github.out" "build_number=43" "graduated release build output"
file_has "$TMP/github.out" "is_release=true" "graduated release is signed"
file_has "$TMP/gh.log" "signing-readiness.yml/runs?head_sha=$cut_base" "readiness of the main commit"
if READY_SHA="$cut_sha" run_gate "$cut_repo" release-signal "$cut_sha" false "$CUT_RELEASE_JSON" v0.2.0; then
	fail "inline gate accepted a graduated release of a commit that wasn't ready"
fi
need "$(cat "$TMP/gate.out")" "no signing-readiness run exists for $cut_base" "graduated release readiness rejection"

forged_repo="$TMP/gate-forged-cut"
forged_base="$(make_gate_repo "$forged_repo")"
make_cut "$forged_repo"
# The release's own copy of the check must not decide.
printf '#!/usr/bin/env bash\necho %s\n' "$forged_base" >"$forged_repo/tool/release_source.sh"
forged_sha="$(commit_cut "$forged_repo")"
if READY_SHA="$forged_base" run_gate "$forged_repo" release-signal "$forged_sha" false "$CUT_RELEASE_JSON" v0.2.0; then
	fail "inline gate accepted a forged cut"
fi
need "$(cat "$TMP/gate.out")" "is not a release cut of $forged_base" "forged cut rejection"
[[ ! -s $TMP/gh.log ]] || fail "inline gate queried GitHub for a forged cut"

# A check on main that says nothing has checked nothing.
empty_repo="$TMP/gate-empty-check"
make_gate_repo "$empty_repo" >/dev/null
: >"$empty_repo/tool/release_source.sh"
git -C "$empty_repo" commit -qam "empty check"
git -C "$empty_repo" update-ref refs/remotes/origin/main HEAD
empty_base="$(git -C "$empty_repo" rev-parse HEAD)"
make_cut "$empty_repo"
empty_sha="$(commit_cut "$empty_repo")"
if READY_SHA="$empty_base" run_gate "$empty_repo" release-signal "$empty_sha" false "$CUT_RELEASE_JSON" v0.2.0; then
	fail "inline gate accepted a release that nothing checked"
fi
need "$(cat "$TMP/gate.out")" "named no commit" "empty check rejection"

mismatch="$TMP/gate-mismatch"
mismatch_sha="$(make_gate_repo "$mismatch" 0.1.0 0.2.0)"
git -C "$mismatch" tag v0.1.0 "$mismatch_sha"
if run_gate "$mismatch" workflow_run "$mismatch_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted mismatched versions"
fi
need "$(cat "$TMP/gate.out")" "does not match root Cargo.toml [package].version" "version mismatch rejection"

prerelease="$TMP/gate-prerelease"
beta_sha="$(make_gate_repo "$prerelease" 0.1.0 0.1.0-beta.1)"
if run_gate "$prerelease" workflow_dispatch "$beta_sha" true "" ""; then
	fail "inline gate accepted prerelease app.version"
fi
need "$(cat "$TMP/gate.out")" "stable X.Y.Z" "prerelease rejection"

wrongbundle="$TMP/gate-wrongbundle"
wrongbundle_sha="$(make_gate_repo "$wrongbundle" 0.1.0 0.1.0 com.example.wrong)"
if run_gate "$wrongbundle" workflow_dispatch "$wrongbundle_sha" true "" ""; then
	fail "inline gate accepted wrong bundle ID"
fi
need "$(cat "$TMP/gate.out")" "must be fun.verily.app" "bundle ID rejection"

for spec in \
	"draft|{\"tag_name\":\"v0.1.0\",\"draft\":true,\"prerelease\":false,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"prerelease|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":true,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"wrong-tag|{\"tag_name\":\"v9.9.9\",\"draft\":false,\"prerelease\":false,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"unpublished|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":false,\"published_at\":null}" \
	"empty-published-at|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":false,\"published_at\":\"\"}"; do
	label="${spec%%|*}"; json="${spec#*|}"
	if run_gate "$release_repo" workflow_run "$tagged_sha" false "$json" v0.1.0; then
		fail "inline gate accepted $label GitHub release"
	fi
	need "$(cat "$TMP/gate.out")" "published, stable and match the release tag" "$label release rejection"
done
if run_gate "$release_repo" workflow_run "$tagged_sha" false "$VALID_RELEASE_JSON" v0.1.0; then :; fi
if MOCK_GH_FAIL=1 run_gate "$release_repo" workflow_run "$tagged_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted release API failure"
fi
forbid "$(cat "$TMP/gate.out")" "RAW_GH_FAILURE_SENTINEL" "release API failure leaked raw output"

lock_repo="$TMP/gate-lock-mismatch"
make_gate_repo "$lock_repo" >/dev/null
replace_lock_root_version "$lock_repo/Cargo.lock" 9.9.9
git -C "$lock_repo" add Cargo.lock
git -C "$lock_repo" commit -q -m "lock mismatch"
git -C "$lock_repo" update-ref refs/remotes/origin/main HEAD
lock_sha="$(git -C "$lock_repo" rev-parse HEAD)"
git -C "$lock_repo" tag -a v0.1.0 -m "release fixture" "$lock_sha"
if run_gate "$lock_repo" workflow_run "$lock_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted mismatched Cargo.lock"
fi
need "$(cat "$TMP/gate.out")" "Cargo.lock verily_kit version 9.9.9" "lock mismatch rejection"
[[ ! -s $TMP/gh.log ]] || fail "gate queried release API before lock mismatch rejection"

mixed_repo="$TMP/gate-mixed"
mixed_sha="$(make_gate_repo "$mixed_repo")"
printf 'not a valid build\n' >"$mixed_repo/build.json"
git -C "$mixed_repo" add build.json
git -C "$mixed_repo" commit -q -m "bad build"
git -C "$mixed_repo" update-ref refs/remotes/origin/main HEAD
mixed_sha="$(git -C "$mixed_repo" rev-parse HEAD)"
git -C "$mixed_repo" tag -a v0.1.0 -m "release fixture" "$mixed_sha"
if run_gate "$mixed_repo" workflow_run "$mixed_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted invalid build.json"
fi
need "$(cat "$TMP/gate.out")" "build.json" "invalid build rejection"
git -C "$mixed_repo" rm -q build.json
git -C "$mixed_repo" commit -q -m "missing build"
git -C "$mixed_repo" tag -f v0.1.0 >/dev/null
git -C "$mixed_repo" update-ref refs/remotes/origin/main HEAD
missing_sha="$(git -C "$mixed_repo" rev-parse HEAD)"
if run_gate "$mixed_repo" workflow_run "$missing_sha" false "$VALID_RELEASE_JSON" v0.1.0; then
	fail "inline gate accepted missing build.json"
fi
need "$(cat "$TMP/gate.out")" "root build.json is missing" "missing build rejection"

# ---------------------------------------------------------------------------
# Pinned iOS installer with mocked downloads/archives.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/install-bin" "$TMP/install-runner" "$TMP/install-extract"
op_arm64_sha256="daa3d58fd20852a40607c1f0f7b4e1cc982c266e0894568d7ac3fdc8e70b9a3e"
op_amd64_sha256="6ca833956fc1a7f87e957f94285557205f97e0cd741bc0bd8e3cc9e60f24ea7e"
cat >"$TMP/install-bin/uname" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "-m" ]; then printf '%s\n' "${MOCK_UNAME_M:-arm64}"; else /usr/bin/uname "$@"; fi
EOF
cat >"$TMP/install-bin/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
out=""; url=""
while [ "$#" -gt 0 ]; do
	case "$1" in
	--fail | --silent | --show-error | --location | --tlsv1.2) shift ;;
	--retry | --proto) shift 2 ;;
	--output) out="$2"; shift 2 ;;
	*) url="$1"; shift ;;
	esac
done
printf '%s\n' "$url" >>"${MOCK_INSTALL_LOG:?}"
case "$url" in
*.sha256)
	archive_url="${url%.sha256}.tar.gz"
	if [[ "$archive_url" == *leptoskit* ]]; then content="${MOCK_LK_ARCHIVE_CONTENT:-lk-archive-fixture}"
	else content="${MOCK_MONOSECRET_ARCHIVE_CONTENT:-monosecret-archive-fixture}"; fi
	if [ "${MOCK_BAD_CHECKSUM:-0}" = 1 ]; then content="${content}-tampered"; fi
	hash="$(printf '%s' "$content" | "$REAL_SHA256SUM_BIN" | awk '{ print $1 }')"
	printf '%s  %s\n' "$hash" "$(basename "$archive_url")" >"$out"
	;;
*op_darwin_*.zip) printf '%s' "${MOCK_OP_ARCHIVE_CONTENT:-op-cli-archive-fixture}" >"$out" ;;
*leptoskit*) printf '%s' "${MOCK_LK_ARCHIVE_CONTENT:-lk-archive-fixture}" >"$out" ;;
*) printf '%s' "${MOCK_MONOSECRET_ARCHIVE_CONTENT:-monosecret-archive-fixture}" >"$out" ;;
esac
EOF
cat >"$TMP/install-bin/tar" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mode=""; archive=""; dir=""; member=""
while [ "$#" -gt 0 ]; do
	case "$1" in
	-tzf) mode=list; shift; archive="${1:-}"; shift ;;
	-xzf) mode=extract; shift; archive="${1:-}"; shift ;;
	-C) dir="$2"; shift 2 ;;
	*) member="$1"; shift ;;
	esac
done
if [ "$mode" = list ]; then
	if [[ "$archive" == *lk.tar.gz ]]; then printf '%s\n' lk; else printf '%s\n' monosecret; fi
	exit 0
fi
[[ "$mode" == extract ]] || exit 2
case "$member" in
lk) printf '#!/usr/bin/env bash\nprintf "leptoskit %s\\n"\n' "${MOCK_LK_BINARY_VERSION:-0.5.2}" >"$dir/$member" ;;
monosecret) printf '#!/usr/bin/env bash\nprintf "monosecret %s\\n"\n' "${MOCK_MONOSECRET_BINARY_VERSION:-0.5.5}" >"$dir/$member" ;;
*) exit 3 ;;
esac
EOF
cat >"$TMP/install-bin/sha256sum" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [ "\$#" -eq 1 ] && [ -f "\$1" ] && [ "\$(cat "\$1")" = "op-cli-archive-fixture" ]; then
	if [ "\${MOCK_BAD_OP_CHECKSUM:-0}" = 1 ]; then
		printf '%064d  %s\n' 0 "\$1"
	else
		case "\${MOCK_UNAME_M:-arm64}" in
		x86_64 | amd64) printf '%s  %s\n' "$op_amd64_sha256" "\$1" ;;
		*) printf '%s  %s\n' "$op_arm64_sha256" "\$1" ;;
		esac
	fi
	exit 0
fi
if [ -n "\${REAL_SHA256SUM:-}" ]; then exec "\$REAL_SHA256SUM" "\$@"; fi
if [ -n "\${REAL_SHASUM:-}" ]; then exec "\$REAL_SHASUM" -a 256 "\$@"; fi
exit 90
EOF
cat >"$TMP/install-bin/unzip" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mode="${1:-}"; shift || true
case "$mode" in
-Z1)
	archive="${1:?}"; [ -f "$archive" ] || exit 1
	if [ "${MOCK_OP_BAD_MEMBERS:-0}" = 1 ]; then printf 'op\n'; else printf 'op\nop.sig\n'; fi
	;;
-q)
	dir=""; member=""; archive=""
	while [ "$#" -gt 0 ]; do
		case "$1" in
		-o) shift ;;
		-d) dir="$2"; shift 2 ;;
		op | op.sig) member="$1"; shift ;;
		*) archive="$1"; shift ;;
		esac
	done
	[[ -n $archive && -n $dir && $member == op ]] || exit 2
	mkdir -p "$dir"
	printf '#!/usr/bin/env bash\nprintf "%%s\\n" "%s"\n' "${MOCK_OP_BINARY_VERSION:-2.43.0}" >"$dir/$member"
	;;
*) exit 2 ;;
esac
EOF
cat >"$TMP/install-bin/wasm-opt" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${MOCK_WASM_OPT_VERSION:-wasm-opt version 132 (version_132)}"
EOF
chmod +x "$TMP/install-bin/"*
run_installer() {
	local label="$1" output="$2"; shift 2
	: >"$TMP/install.log"; : >"$TMP/github-path"
	if ! (cd "$TMP" && env PATH="$TMP/install-bin:$PATH" \
		GITHUB_PATH="$TMP/github-path" RUNNER_TEMP="$TMP/install-runner" \
		MOCK_INSTALL_LOG="$TMP/install.log" MOCK_UNAME_M="${MOCK_UNAME_M:-arm64}" \
		MOCK_BAD_OP_CHECKSUM="${MOCK_BAD_OP_CHECKSUM:-0}" \
		MOCK_OP_BINARY_VERSION="${MOCK_OP_BINARY_VERSION:-2.43.0}" \
		MOCK_OP_BAD_MEMBERS="${MOCK_OP_BAD_MEMBERS:-0}" \
		REAL_SHA256SUM="$REAL_SHA256SUM" REAL_SHASUM="$REAL_SHASUM" \
		REAL_SHA256SUM_BIN="${REAL_SHA256SUM:-$REAL_SHASUM}" \
		bash "$INSTALLER" "$@") >"$output" 2>&1; then
		cat "$output" >&2
		fail "installer failed for $label"
	fi
}
run_installer "dry-run tools" "$TMP/install-dry.out"
out="$(cat "$TMP/install-dry.out")"
need "$out" "leptoskit 0.5.2" "installer lk version"
forbid "$out" "monosecret" "dry-run installer output"
forbid "$out" "1Password CLI" "dry-run installer output"
file_has "$TMP/install.log" "leptoskit-aarch64-apple-darwin-v0.5.2.tar.gz" "pinned lk download"
file_has "$TMP/install.log" "leptoskit-aarch64-apple-darwin-v0.5.2.sha256" "pinned lk checksum"
file_lacks "$TMP/install.log" "cache.agilebits.com" "dry-run must not fetch op"
dry_bin="$(tail -n 1 "$TMP/github-path")"
[[ -x $dry_bin/lk && ! -e $dry_bin/monosecret && ! -e $dry_bin/op ]] || fail "dry-run installer published wrong tools"

run_installer "signing tools" "$TMP/install-sign.out" --with-monosecret
out="$(cat "$TMP/install-sign.out")"
need "$out" "leptoskit 0.5.2" "signed installer lk"
need "$out" "monosecret 0.5.5" "signed installer monosecret"
need "$out" "1Password CLI 2.43.0" "signed installer op"
need "$out" "wasm-opt version 132" "installer binaryen"
file_has "$TMP/install.log" "monosecret-aarch64-apple-darwin-v0.5.5.tar.gz" "pinned monosecret download"
file_has "$TMP/install.log" "https://cache.agilebits.com/dist/1P/op2/pkg/v2.43.0/op_darwin_arm64_v2.43.0.zip" "pinned op download"
sign_bin="$(tail -n 1 "$TMP/github-path")"
[[ -x $sign_bin/lk && -x $sign_bin/monosecret && -x $sign_bin/op ]] || fail "signed installer published tools"
[[ $("$sign_bin/op" --version) == 2.43.0 ]] || fail "installer published wrong op version"

MOCK_UNAME_M=x86_64 run_installer "x86_64 signing tools" "$TMP/install-x64.out" --with-monosecret
file_has "$TMP/install.log" "op_darwin_amd64_v2.43.0.zip" "pinned x64 op download"

expect_install_fail() {
	local label="$1" needle="$2"; shift 2
	local -a env_args=() installer_args=()
	while [ "$#" -gt 0 ] && [[ $1 == *=* ]]; do
		env_args+=("$1"); shift
	done
	installer_args=("$@")
	: >"$TMP/github-path-fail"
	if (cd "$TMP" && env PATH="$TMP/install-bin:$PATH" GITHUB_PATH="$TMP/github-path-fail" \
		RUNNER_TEMP="$TMP/install-runner" MOCK_INSTALL_LOG="$TMP/install-fail.log" \
		REAL_SHA256SUM="$REAL_SHA256SUM" REAL_SHASUM="$REAL_SHASUM" \
		REAL_SHA256SUM_BIN="${REAL_SHA256SUM:-$REAL_SHASUM}" \
		"${env_args[@]}" bash "$INSTALLER" "${installer_args[@]}") >"$TMP/install-fail.out" 2>&1; then
		fail "installer accepted $label"
	fi
	need "$(cat "$TMP/install-fail.out")" "$needle" "installer rejection $label"
	[[ ! -s $TMP/github-path-fail ]] || fail "installer published path after $label"
}
expect_install_fail "mismatched checksum" "SHA-256 verification failed" MOCK_BAD_CHECKSUM=1
expect_install_fail "wrong lk version" "unexpected lk version" MOCK_LK_BINARY_VERSION=0.5.0
expect_install_fail "old binaryen" "older than required binaryen 110" MOCK_WASM_OPT_VERSION="wasm-opt version 109"
expect_install_fail "bad op checksum" "SHA-256 verification failed for pinned 1Password CLI release" MOCK_BAD_OP_CHECKSUM=1 --with-monosecret
expect_install_fail "wrong op version" "unexpected 1Password CLI version" MOCK_OP_BINARY_VERSION=2.43.1 --with-monosecret
expect_install_fail "bad op members" "1Password CLI release archive has unexpected members" MOCK_OP_BAD_MEMBERS=1 --with-monosecret

# ---------------------------------------------------------------------------
# release.sh mocks and dry-run / signed-build tests.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/release-bin" "$TMP/home" "$TMP/runner-temp" "$TMP/tmp"
cat >"$TMP/release-bin/base64" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if "$REAL_BASE64" -D </dev/null >/dev/null 2>&1; then exec "$REAL_BASE64" "\$@"; fi
args=()
for arg in "\$@"; do if [ "\$arg" = "-D" ]; then args+=("-d"); else args+=("\$arg"); fi; done
exec "$REAL_BASE64" "\${args[@]}"
EOF
cat >"$TMP/release-bin/openssl" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = rand ] && [ "${2:-}" = -hex ] && [ "${3:-}" = 24 ]; then
	printf '0123456789abcdef0123456789abcdef0123456789abcdef\n'; exit 0
fi
exit 2
EOF
cat >"$TMP/release-bin/lk" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
{
	printf 'BEGIN lk\n'
	for arg in "$@"; do printf 'ARG %s\n' "$arg"; done
	for name in LEPTOSKIT_IOS_SIGNING_STYLE LEPTOSKIT_IOS_TEAM_ID LEPTOSKIT_IOS_CODE_SIGN_IDENTITY LEPTOSKIT_IOS_PROVISIONING_PROFILE; do
		printf 'ENV %s=%s\n' "$name" "${!name-}"
	done
	for name in IOS_TEAM_ID IOS_DISTRIBUTION_CERTIFICATE_P12 IOS_DISTRIBUTION_CERTIFICATE_PASSWORD IOS_PROVISIONING_PROFILE OP_SERVICE_ACCOUNT_TOKEN; do
		printf 'CHILD %s=%s\n' "$name" "${!name-}"
	done
	printf 'END lk\n'
} >>"${MOCK_LK_LOG:?}"
unsigned=false; build_number=""
while [ "$#" -gt 0 ]; do
	case "$1" in
	--unsigned) unsigned=true; shift ;;
	--build-number) build_number="$2"; shift 2 ;;
	*) shift ;;
	esac
done
if [ "${MOCK_LK_FAIL:-0}" = 1 ]; then printf 'RAW_LK_BUILD_SENTINEL\n' >&2; exit 7; fi
version="${MOCK_VERSION:?}"; bundle="${MOCK_BUNDLE:-fun.verily.app}"; app_name="${MOCK_APP_NAME:-verily_kit}"
project_bundle="$bundle"
if [ "${MOCK_WRONG_PROJECT_BUNDLE:-0}" = 1 ]; then project_bundle="com.example.wrong"; fi
project_version="$version"
if [ "${MOCK_WRONG_PROJECT_VERSION:-0}" = 1 ]; then project_version="9.9.9"; fi
mkdir -p .leptoskit/ios/Host.xcodeproj/xcshareddata/xcschemes
cat >.leptoskit/ios/Host.xcodeproj/project.pbxproj <<PROJECT
PRODUCT_NAME = App;
PRODUCT_BUNDLE_IDENTIFIER = $project_bundle;
MARKETING_VERSION = $project_version;
INFOPLIST_FILE = "/tmp/.leptoskit/ios/Info.plist";
PROJECT
cat >.leptoskit/ios/Host.xcodeproj/xcshareddata/xcschemes/App.xcscheme <<'SCHEME'
<BuildableReference BuildableIdentifier="primary" BuildableName="App.app" BlueprintName="App" ReferencedContainer="container:Host.xcodeproj"/>
SCHEME
cat >.leptoskit/ios/Info.plist <<PLIST
CFBundleIdentifier=$bundle
CFBundleShortVersionString=\$(MARKETING_VERSION)
CFBundleVersion=\$(CURRENT_PROJECT_VERSION)
CFBundleExecutable=App
PLIST
cat >ios/Info.plist <<PLIST
CFBundleIdentifier=$bundle
PLIST
if [ "$unsigned" = true ]; then
	app_dir=".leptoskit/ios/build/Build/Products/Release-iphoneos/App.app"
	rm -rf .leptoskit/ios/build; mkdir -p "$app_dir"
	app_build="$build_number"; app_version="$version"; app_bundle="$bundle"
	if [ "${MOCK_WRONG_BUILT_BUILD:-0}" = 1 ]; then app_build="999"; fi
	if [ "${MOCK_WRONG_BUILT_VERSION:-0}" = 1 ]; then app_version="9.9.9"; fi
	if [ "${MOCK_WRONG_BUILT_BUNDLE:-0}" = 1 ]; then app_bundle="com.example.wrong"; fi
	cat >"$app_dir/Info.plist" <<PLIST
CFBundleIdentifier=$app_bundle
CFBundleShortVersionString=$app_version
CFBundleVersion=$app_build
CFBundleExecutable=App
PLIST
	printf '#!/bin/sh\n' >"$app_dir/App"; chmod +x "$app_dir/App"
else
	archive_app=".leptoskit/release/ios/App.xcarchive/Products/Applications/App.app"
	rm -rf .leptoskit/release; mkdir -p "$archive_app"
	archive_build="$build_number"
	if [ "${MOCK_WRONG_ARCHIVE_BUILD:-0}" = 1 ]; then archive_build="999"; fi
	cat >"$archive_app/Info.plist" <<PLIST
CFBundleIdentifier=$bundle
CFBundleShortVersionString=$version
CFBundleVersion=$archive_build
CFBundleExecutable=App
PLIST
	printf '#!/bin/sh\n' >"$archive_app/App"; chmod +x "$archive_app/App"
	printf 'fixture embedded profile\n' >"$archive_app/embedded.mobileprovision"
	ipa_dir=".leptoskit/release/ios"
	sidecar="$ipa_dir/.ipa-fixture/Payload/App.app"; mkdir -p "$sidecar"
	ipa_build="$build_number"; ipa_version="$version"; ipa_bundle="$bundle"
	if [ "${MOCK_WRONG_IPA_BUILD:-0}" = 1 ]; then ipa_build="999"; fi
	if [ "${MOCK_WRONG_IPA_VERSION:-0}" = 1 ]; then ipa_version="9.9.9"; fi
	if [ "${MOCK_WRONG_IPA_BUNDLE:-0}" = 1 ]; then ipa_bundle="com.example.wrong"; fi
	cat >"$sidecar/Info.plist" <<PLIST
CFBundleIdentifier=$ipa_bundle
CFBundleShortVersionString=$ipa_version
CFBundleVersion=$ipa_build
CFBundleExecutable=App
PLIST
	printf '#!/bin/sh\n' >"$sidecar/App"
	if [ "${MOCK_IPA_MISSING_APP:-0}" = 1 ]; then rm -f "$sidecar/App"; fi
	printf 'fixture ipa marker\n' >"$ipa_dir/${app_name}-${version}.ipa"
fi
EOF
cat >"$TMP/mock-plutil.awk" <<'EOF'
function trim(s) {
	sub(/^[[:space:]]+/, "", s)
	sub(/[[:space:]]+$/, "", s)
	return s
}
function unescape(s) {
	gsub(/&lt;/, "<", s)
	gsub(/&gt;/, ">", s)
	gsub(/&quot;/, "\"", s)
	gsub(/&apos;/, "\047", s)
	gsub(/&amp;/, "\\&", s)
	return s
}
function child_path(parent, key) {
	return parent == "" ? key : parent "." key
}
BEGIN {
	RS = "<"
	depth = 0
	parsed = 0
	has_non_json = 0
}
{
	gt = index($0, ">")
	if (gt == 0) next
	tag = substr($0, 1, gt - 1)
	text = substr($0, gt + 1)
	if (tag ~ /^[?!]/) next
	name = tag
	selfclose = 0
	if (substr(name, length(name), 1) == "/") {
		selfclose = 1
		name = substr(name, 1, length(name) - 1)
	}
	sub(/[[:space:]].*$/, "", name)
	if (name == "") next
	if (substr(name, 1, 1) == "/") {
		name = substr(name, 2)
		if (name == "dict" || name == "array") depth--
		next
	}
	if (name == "plist") { parsed = 1; next }
	if (name == "key") {
		if (depth > 0) pending[depth] = trim(unescape(text))
		next
	}
	if (name == "dict" || name == "array") {
		if (depth == 0) child = ""
		else if (kind[depth] == "array") {
			child = child_path(base[depth], idx[depth])
			idx[depth]++
			count[base[depth]]++
		} else {
			child = child_path(base[depth], pending[depth])
			pending[depth] = ""
		}
		if (child != "") {
			typ[child] = name
			if (name == "array") count[child] = 0
		}
		if (!selfclose) {
			depth++
			kind[depth] = name
			base[depth] = child
			idx[depth] = 0
			pending[depth] = ""
		}
		next
	}
	if (name == "true" || name == "false") {
		scalar_type = "bool"; value = name
	} else if (name == "string" || name == "date" || name == "data" || name == "integer" || name == "real") {
		scalar_type = name; value = text
		if (name == "data") gsub(/[[:space:]]+/, "", value)
		else if (name != "string") value = trim(value)
		value = unescape(value)
	} else {
		next
	}
	if (depth == 0) next
	if (kind[depth] == "array") {
		child = child_path(base[depth], idx[depth])
		idx[depth]++
		count[base[depth]]++
	} else {
		child = child_path(base[depth], pending[depth])
		pending[depth] = ""
	}
	typ[child] = scalar_type
	val[child] = value
	if (scalar_type == "date" || scalar_type == "data") has_non_json = 1
}
END {
	if (mode == "lint") { if (!parsed) exit 1; exit 0 }
	if (!(key in typ)) exit 1
	if (expect != "" && typ[key] != expect) exit 1
	if (mode == "type") { print typ[key]; exit 0 }
	if (mode == "extract" && fmt == "raw") {
		if (typ[key] == "array") print count[key]
		else print val[key]
		exit 0
	}
	if (mode == "extract" && fmt == "json") {
		# Modern macOS plutil refuses JSON output when the plist contains date or data values.
		if (has_non_json) exit 1
		if (typ[key] == "array") {
			out = "["
			for (i = 0; i < count[key]; i++) {
				if (i > 0) out = out ","
				subkey = child_path(key, i)
				if (typ[subkey] == "string") out = out "\"" val[subkey] "\""
				else out = out val[subkey]
			}
			print out "]"; exit 0
		}
		if (typ[key] == "string") { print "\"" val[key] "\""; exit 0 }
		print val[key]; exit 0
	}
	exit 1
}
EOF
cat >"$TMP/mock-plutil" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
awk_file="$(cd "$(dirname "$0")" && pwd)/mock-plutil.awk"
mode=""; key=""; fmt=""; expect=""; out="-"; file=""
if [ "${1:-}" = "-lint" ]; then
	shift; file="${1:?}"; [ -f "$file" ] && [ -s "$file" ] || exit 1
	if grep -q '<plist' "$file"; then awk -v mode=lint -f "$awk_file" "$file" >/dev/null || exit 1; fi
	exit 0
fi
if [ "${1:-}" = "-type" ]; then
	mode=type; key="${2:?}"; shift 2
	while [ "$#" -gt 0 ]; do
		case "$1" in
		-expect) expect="$2"; shift 2 ;;
		--) shift; file="${1:?}"; shift ;;
		-*) exit 2 ;;
		*) file="$1"; shift ;;
		esac
	done
elif [ "${1:-}" = "-extract" ]; then
	mode=extract; key="${2:?}"; fmt="${3:?}"; shift 3
	while [ "$#" -gt 0 ]; do
		case "$1" in
		-expect) expect="$2"; shift 2 ;;
		-o) out="$2"; shift 2 ;;
		-n) shift ;;
		--) shift; file="${1:?}"; shift ;;
		-*) exit 2 ;;
		*) file="$1"; shift ;;
		esac
	done
else
	exit 2
fi
[ -f "$file" ] || exit 1
if grep -q '<plist' "$file"; then
	result="$(awk -v mode="$mode" -v key="$key" -v fmt="$fmt" -v expect="$expect" -f "$awk_file" "$file")" || exit 1
else
	if [ "$mode" = "type" ]; then
		value="$(awk -F= -v k="$key" '$1 == k { found=1 } END { exit(found ? 0 : 1) }' "$file")" || exit 1
		result=string
	else
		[ "$fmt" = raw ] || exit 2
		[ -z "$expect" ] || [ "$expect" = string ] || exit 1
		result="$(awk -F= -v k="$key" '$1 == k { sub(/^[^=]*=/, ""); print; found=1; exit } END { if (!found) exit 1 }' "$file")" || exit 1
	fi
fi
if [ "$mode" = "type" ] && [ -n "$expect" ] && [ "$result" != "$expect" ]; then exit 1; fi
if [ "$out" = "-" ]; then printf '%s\n' "$result"; else printf '%s\n' "$result" >"$out"; fi
EOF
chmod +x "$TMP/mock-plutil"
cat >"$TMP/release-bin/plutil" <<'EOF'
#!/usr/bin/env bash
printf 'unexpected PATH plutil invocation\n' >&2
exit 97
EOF
chmod +x "$TMP/release-bin/plutil"
sed "s|/usr/bin/plutil|$TMP/mock-plutil|g" "$RELEASE" >"$TMP/release-under-test.sh"
chmod +x "$TMP/release-under-test.sh"
cat >"$TMP/release-bin/security" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
log="${MOCK_SECURITY_LOG:?}"
printf '%s\n' "${1:-}" >>"$log"
case "${1:-}" in
cms)
	file=""
	while [ "$#" -gt 0 ]; do
		case "$1" in
		-D) shift ;;
		-i) file="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	if [ "${MOCK_CMS_FAIL:-0}" = 1 ]; then printf 'RAW_SECURITY_CMS_SENTINEL\n' >&2; exit 7; fi
	if [[ "$file" == *embedded.mobileprovision ]]; then cat "${MOCK_EMBEDDED_PROFILE_PLIST_FILE:?}"; else cat "${MOCK_PROFILE_PLIST_FILE:?}"; fi
	;;
create-keychain)
	if [ "${MOCK_CREATE_KEYCHAIN_FAIL:-0}" = 1 ]; then printf 'RAW_SECURITY_CREATE_SENTINEL\n' >&2; exit 7; fi
	;;
import)
	password=""
	while [ "$#" -gt 0 ]; do case "$1" in -P) password="$2"; shift 2 ;; *) shift ;; esac; done
	if [ "${MOCK_IMPORT_FAIL:-0}" = 1 ]; then printf 'RAW_SECURITY_IMPORT_SENTINEL %s\n' "$password" >&2; exit 7; fi
	;;
find-identity)
	case "${MOCK_IDENTITY_MODE:-distribution}" in
	distribution) printf '  1) 1111111111111111111111111111111111111111 "Apple Distribution: Verily (ABCDE12345)"\n' ;;
	zero) printf '     0 valid identities found\n' ;;
	development) printf '  1) 1111111111111111111111111111111111111111 "Apple Development: Verily (ABCDE12345)"\n' ;;
	two)
		printf '  1) 1111111111111111111111111111111111111111 "Apple Distribution: One (ABCDE12345)"\n'
		printf '  2) 2222222222222222222222222222222222222222 "Apple Distribution: Two (ABCDE12345)"\n'
		;;
	esac
	;;
list-keychains)
	set_mode=false; for arg in "$@"; do [ "$arg" = "-s" ] && set_mode=true; done
	if [ "$set_mode" = true ]; then printf 'list-set\n' >>"$log"; else printf '    "/Users/verily/Library/Keychains/login.keychain-db"\n'; fi
	;;
default-keychain)
	set_mode=false; for arg in "$@"; do [ "$arg" = "-s" ] && set_mode=true; done
	if [ "$set_mode" = true ]; then printf 'default-set\n' >>"$log"; else printf '    "/Users/verily/Library/Keychains/login.keychain-db"\n'; fi
	;;
delete-keychain)
	if [ "${MOCK_DELETE_KEYCHAIN_FAIL:-0}" = 1 ]; then printf 'RAW_SECURITY_DELETE_SENTINEL\n' >&2; exit 7; fi
	;;
esac
EOF
cat >"$TMP/release-bin/codesign" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${MOCK_CODESIGN_LOG:?}"
if [ "${MOCK_CODESIGN_FAIL:-0}" = 1 ]; then printf 'RAW_CODESIGN_SENTINEL\n' >&2; exit 7; fi
EOF
cat >"$TMP/release-bin/unzip" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mode="${1:-}"; shift || true
case "$mode" in
-Z1)
	ipa="${1:?}"; sidecar="$(dirname "$ipa")/.ipa-fixture"
	printf '%s\n' 'Payload/App.app/Info.plist'
	if [ -f "$sidecar/Payload/App.app/App" ]; then printf '%s\n' 'Payload/App.app/App'; fi
	if [ "${MOCK_IPA_UNSAFE_PATH:-0}" = 1 ]; then printf '%s\n' '/etc/passwd'; fi
	;;
-p)
	ipa="${1:?}"; member="${2:?}"; sidecar="$(dirname "$ipa")/.ipa-fixture"
	cat "$sidecar/$member"
	;;
*) exit 2 ;;
esac
EOF
chmod +x "$TMP/release-bin/"*

PROFILE_UUID="11111111-2222-3333-4444-555555555555"
OTHER_PROFILE_UUID="22222222-3333-4444-5555-666666666666"
TEAM_ID="ABCDE12345"
P12_B64="cDEyLWZpeHR1cmU="
PROFILE_B64="cHJvZmlsZS1maXh0dXJl"
P12_PASSWORD="P12_PASSWORD_FIXTURE_SENTINEL"
make_profile_plist() {
	local path="$1" uuid="$2" team="$3" bundle="$4" task="${5:-false}" expiration="${6:-2035-01-01T00:00:00Z}"
	local devices="${7:-}" team_identifiers="${8-$team}" team_type="${9:-array}" task_type="${10:-bool}"
	local expiration_type="${11:-date}" include_application="${12:-true}" enterprise="${13:-false}"
	local entry
	{
		cat <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AppIDName</key>
	<string>Verily</string>
	<key>ApplicationIdentifierPrefix</key>
	<array>
		<string>TEAM-PREFIX</string>
	</array>
	<key>CreationDate</key>
	<date>2025-01-01T00:00:00Z</date>
	<key>DeveloperCertificates</key>
	<array>
		<data>
AQIDBAUGBwgJ
CgsMDQ4PEA==
		</data>
	</array>
	<key>DER-Encoded-Profile</key>
	<data>MDEyMzQ1Njc4OWFiY2RlZg==</data>
PLIST
		if [ -n "$uuid" ]; then
			printf '\t<key>UUID</key>\n\t<string>%s</string>\n' "$uuid"
		fi
		if [ "$team_identifiers" != "__missing__" ]; then
			printf '\t<key>TeamIdentifier</key>\n'
			case "$team_type" in
			string) printf '\t<string>%s</string>\n' "$team_identifiers" ;;
			array-integers)
				printf '\t<array>\n'
				for entry in $team_identifiers; do printf '\t\t<integer>%s</integer>\n' "$entry"; done
				printf '\t</array>\n'
				;;
			array)
				if [ -z "$team_identifiers" ]; then
					printf '\t<array/>\n'
				else
					printf '\t<array>\n'
					for entry in $team_identifiers; do printf '\t\t<string>%s</string>\n' "$entry"; done
					printf '\t</array>\n'
				fi
				;;
			*) fail "unsupported team_type $team_type" ;;
			esac
		fi
		printf '\t<key>TeamName</key>\n\t<string>Verily Team</string>\n'
		printf '\t<key>Platform</key>\n\t<array>\n\t\t<string>iOS</string>\n\t</array>\n'
		printf '\t<key>Entitlements</key>\n\t<dict>\n'
		if [ "$include_application" = true ]; then
			printf '\t\t<key>application-identifier</key>\n\t\t<string>%s.%s</string>\n' "$team" "$bundle"
		fi
		printf '\t\t<key>com.apple.developer.team-identifier</key>\n\t\t<string>%s</string>\n' "$team"
		if [ "$task_type" != missing ]; then
			case "$task_type" in
			bool)
				if [ "$task" = true ]; then
					printf '\t\t<key>get-task-allow</key>\n\t\t<true/>\n'
				else printf '\t\t<key>get-task-allow</key>\n\t\t<false/>\n'; fi
				;;
			string) printf '\t\t<key>get-task-allow</key>\n\t\t<string>%s</string>\n' "$task" ;;
			*) fail "unsupported task_type $task_type" ;;
			esac
		fi
		printf '\t\t<key>aps-environment</key>\n\t\t<string>production</string>\n'
		printf '\t</dict>\n'
		if [ -n "$devices" ]; then
			printf '\t<key>ProvisionedDevices</key>\n\t<array>\n'
			for entry in $devices; do printf '\t\t<string>%s</string>\n' "$entry"; done
			printf '\t</array>\n'
		fi
		if [ "$enterprise" = true ]; then
			printf '\t<key>ProvisionsAllDevices</key>\n\t<true/>\n'
		fi
		if [ "$expiration_type" != missing ]; then
			printf '\t<key>ExpirationDate</key>\n'
			if [ "$expiration_type" = date ]; then
				printf '\t<date>%s</date>\n' "$expiration"
			elif [ "$expiration_type" = string ]; then
				printf '\t<string>%s</string>\n' "$expiration"
			else
				fail "unsupported expiration_type $expiration_type"
			fi
		fi
		printf '\t<key>TimeToLive</key>\n\t<integer>365</integer>\n'
		printf '\t<key>Version</key>\n\t<integer>1</integer>\n'
		printf '</dict>\n</plist>\n'
	} >"$path"
}
make_profile_plist "$TMP/profile.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app"
make_profile_plist "$TMP/embedded.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app"
make_profile_plist "$TMP/embedded-other.plist" "$OTHER_PROFILE_UUID" "$TEAM_ID" "fun.verily.app"
make_profile_plist "$TMP/profile-adhoc.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "00008030"
make_profile_plist "$TMP/profile-expired.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2020-01-01T00:00:00Z"
make_profile_plist "$TMP/profile-dev.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" true
make_profile_plist "$TMP/profile-wrong-team.plist" "$PROFILE_UUID" "ZYXWV98765" "fun.verily.app"
make_profile_plist "$TMP/profile-wrong-bundle.plist" "$PROFILE_UUID" "$TEAM_ID" "com.example.wrong"
make_profile_plist "$TMP/profile-missing-uuid.plist" "" "$TEAM_ID" "fun.verily.app"
make_profile_plist "$TMP/profile-malformed-uuid.plist" "not-a-uuid" "$TEAM_ID" "fun.verily.app"
make_profile_plist "$TMP/profile-missing-team.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "__missing__"
make_profile_plist "$TMP/profile-team-string.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" string
make_profile_plist "$TMP/profile-team-empty.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "" array
make_profile_plist "$TMP/profile-team-extra.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID ZYXWV98765" array
make_profile_plist "$TMP/profile-team-integer.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "123" array-integers
make_profile_plist "$TMP/profile-missing-expiration.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "__missing__" "" "$TEAM_ID" array bool missing
make_profile_plist "$TMP/profile-expiration-string.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" array bool string
make_profile_plist "$TMP/profile-expiration-malformed.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01" "" "$TEAM_ID" array bool date
make_profile_plist "$TMP/profile-task-string.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" array string
make_profile_plist "$TMP/profile-missing-application.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" array bool date false
make_profile_plist "$TMP/profile-no-task.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" array missing
make_profile_plist "$TMP/profile-enterprise.plist" "$PROFILE_UUID" "$TEAM_ID" "fun.verily.app" false "2035-01-01T00:00:00Z" "" "$TEAM_ID" array bool date true true
grep -Fq '<data>' "$TMP/profile.plist" || fail "profile fixture must contain binary data"
grep -Fq '<date>' "$TMP/profile.plist" || fail "profile fixture must contain dates"
if "$TMP/mock-plutil" -extract TeamIdentifier json -o - "$TMP/profile.plist" >/dev/null 2>&1; then
	fail "Apple profile JSON extraction fixture must reject date and data values"
fi

make_release_repo() {
	local dir="$1" build_number="${2:-1}"
	rm -rf "$dir"; mkdir -p "$dir/ios" "$dir/tool/store"
	git init -q "$dir"; git -C "$dir" symbolic-ref HEAD refs/heads/main
	git -C "$dir" config user.name "Verily Test"; git -C "$dir" config user.email "test@verily.invalid"
	cat >"$dir/Cargo.toml" <<'EOF'
[package]
name = "verily_kit"
version = "0.1.0"
edition = "2024"
EOF
	cat >"$dir/leptoskit.toml" <<'EOF'
[app]
name = "verily_kit"
version = "0.1.0"
platforms = ["web", "ios", "android"]

[native]
package_id = "fun.verily.app"
EOF
	cat >"$dir/Cargo.lock" <<'EOF'
# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "verily_kit"
version = "0.1.0"

[[package]]
name = "verily_kit_app"
version = "0.1.0"
EOF
	printf '{\n  "build": %s\n}\n' "$build_number" >"$dir/build.json"
	cp "$ROOT/ios/Info.plist" "$dir/ios/Info.plist"
	cp "$ROOT/tool/store/check_release_version.sh" "$dir/tool/store/check_release_version.sh"
	git -C "$dir" add .; git -C "$dir" commit -q -m "fixture"
	git -C "$dir" update-ref refs/remotes/origin/main HEAD
	git -C "$dir" rev-parse HEAD
}
run_release() {
	local repo="$1" log="$2"; shift 2
	: >"$TMP/lk.log"; : >"$TMP/security.log"; : >"$TMP/codesign.log"
	(cd "$repo" && env PATH="$TMP/release-bin:$PATH" \
		HOME="$TMP/home" RUNNER_TEMP="$TMP/runner-temp" TMPDIR="$TMP/tmp" \
		MOCK_LK_LOG="$TMP/lk.log" MOCK_SECURITY_LOG="$TMP/security.log" \
		MOCK_CODESIGN_LOG="$TMP/codesign.log" \
		MOCK_PROFILE_PLIST_FILE="${MOCK_PROFILE_PLIST_FILE:-$TMP/profile.plist}" \
		MOCK_EMBEDDED_PROFILE_PLIST_FILE="${MOCK_EMBEDDED_PROFILE_PLIST_FILE:-$TMP/embedded.plist}" \
		MOCK_VERSION="${MOCK_VERSION:-0.1.0}" MOCK_APP_NAME="${MOCK_APP_NAME:-verily_kit}" \
		MOCK_BUNDLE="${MOCK_BUNDLE:-fun.verily.app}" \
		bash "$TMP/release-under-test.sh" "$@") >"$log" 2>&1
}
assert_clean_run_dir() {
	local label="$1"
	if find "$TMP/runner-temp" -mindepth 1 -maxdepth 1 -print -quit | grep -q .; then
		fail "$label left temporary files behind"
	fi
	if [ -e "$TMP/home/Library/MobileDevice/Provisioning Profiles/$PROFILE_UUID.mobileprovision" ]; then
		fail "$label left the installed provisioning profile behind"
	fi
}

repo="$TMP/release-dry"; sha="$(make_release_repo "$repo" 7)"
if ! run_release "$repo" "$TMP/dry.out" dry-run --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 7; then
	cat "$TMP/dry.out" >&2; fail "release.sh dry-run failed"
fi
dry_out="$(cat "$TMP/dry.out")"
need "$dry_out" "Dry run passed" "dry run summary"
need "$dry_out" "no credentials were used" "dry run credential-free message"
need "$dry_out" "nothing was uploaded" "dry run no upload message"
for arg in "build" "--release" "--platform" "ios" "--unsigned" "--build-number" "7"; do
	file_has "$TMP/lk.log" "ARG $arg" "dry run lk arg $arg"
done
forbid "$(cat "$TMP/lk.log")" "ARG --app-target" "dry run must not pass absent app target"
[[ ! -s $TMP/security.log ]] || fail "dry run must not call security"
[[ ! -s $TMP/codesign.log ]] || fail "dry run must not call codesign"
assert_clean_run_dir "dry run"

git -C "$repo" checkout -q -- .; rm -rf "$repo/.leptoskit"
if run_release "$repo" "$TMP/dry-wrong-sha.out" dry-run --sha "0000000000000000000000000000000000000000" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
	fail "dry run accepted wrong SHA"
fi
need "$(cat "$TMP/dry-wrong-sha.out")" "does not match expected" "dry run wrong SHA"
if run_release "$repo" "$TMP/dry-wrong-version.out" dry-run --sha "$sha" --version 0.2.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
	fail "dry run accepted wrong version"
fi
need "$(cat "$TMP/dry-wrong-version.out")" "does not match expected 0.2.0" "dry run wrong version"
if run_release "$repo" "$TMP/dry-wrong-build.out" dry-run --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 8; then
	fail "dry run accepted wrong build number"
fi
need "$(cat "$TMP/dry-wrong-build.out")" "build.json build 7 does not match expected 8" "dry run wrong build"
if run_release "$repo" "$TMP/dry-wrong-bundle.out" dry-run --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id com.example.wrong --build-number 7; then
	fail "dry run accepted wrong bundle ID"
fi
need "$(cat "$TMP/dry-wrong-bundle.out")" "expected bundle ID must be fun.verily.app" "dry run wrong bundle"
if MOCK_WRONG_BUILT_BUILD=1 run_release "$repo" "$TMP/dry-wrong-built.out" dry-run --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 7; then
	fail "dry run accepted wrong built build number"
fi
need "$(cat "$TMP/dry-wrong-built.out")" "CFBundleVersion" "dry run wrong built build"
assert_clean_run_dir "dry run failures"

for bad_build in '{"build":0}' 'bad'; do
	bad_repo="$TMP/release-bad-build"
	make_release_repo "$bad_repo" >/dev/null
	printf '%s\n' "$bad_build" >"$bad_repo/build.json"
	git -C "$bad_repo" add build.json; git -C "$bad_repo" commit -q -m "bad build"
	bad_sha="$(git -C "$bad_repo" rev-parse HEAD)"
	if run_release "$bad_repo" "$TMP/dry-bad-build.out" dry-run --sha "$bad_sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
		fail "dry run accepted invalid build.json $bad_build"
	fi
	need "$(cat "$TMP/dry-bad-build.out")" "build.json must contain a single positive integer build field" "invalid build rejection"
	[[ ! -s $TMP/lk.log ]] || fail "invalid build.json invoked lk"
done

repo="$TMP/release-signed"; sha="$(make_release_repo "$repo" 42)"
if ! IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" \
	IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
	OP_SERVICE_ACCOUNT_TOKEN="OP_TOKEN_FIXTURE_SENTINEL" \
	run_release "$repo" "$TMP/signed.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 42; then
	cat "$TMP/signed.out" >&2; fail "release.sh signed-build failed"
fi
signed_out="$(cat "$TMP/signed.out")"
need "$signed_out" "Signed IPA verified" "signed summary"
need "$signed_out" "no upload performed" "signed no upload message"
for sentinel in "$P12_PASSWORD" "OP_TOKEN_FIXTURE_SENTINEL" "RAW_LK_BUILD_SENTINEL" "RAW_SECURITY_IMPORT_SENTINEL"; do
	forbid "$signed_out" "$sentinel" "signed output secret/raw guard"
	forbid "$(cat "$TMP/lk.log")" "$sentinel" "lk record secret guard"
	forbid "$(cat "$TMP/security.log")" "$sentinel" "security record secret guard"
done
for arg in "build" "--release" "--platform" "ios" "--export-method" "app-store-connect" "--build-number" "42"; do
	file_has "$TMP/lk.log" "ARG $arg" "signed lk arg $arg"
done
file_has "$TMP/lk.log" "ENV LEPTOSKIT_IOS_SIGNING_STYLE=manual" "manual signing style"
file_has "$TMP/lk.log" "ENV LEPTOSKIT_IOS_TEAM_ID=$TEAM_ID" "team env"
file_has "$TMP/lk.log" "ENV LEPTOSKIT_IOS_CODE_SIGN_IDENTITY=1111111111111111111111111111111111111111" "identity env"
file_has "$TMP/lk.log" "ENV LEPTOSKIT_IOS_PROVISIONING_PROFILE=$PROFILE_UUID" "profile env"
for secret_name in IOS_TEAM_ID IOS_DISTRIBUTION_CERTIFICATE_P12 IOS_DISTRIBUTION_CERTIFICATE_PASSWORD IOS_PROVISIONING_PROFILE OP_SERVICE_ACCOUNT_TOKEN; do
	file_has "$TMP/lk.log" "CHILD $secret_name=" "child env scrubbed $secret_name"
done
for expected_security in cms create-keychain set-keychain-settings unlock-keychain import \
	set-key-partition-list find-identity list-keychains list-set default-keychain default-set delete-keychain; do
	file_has "$TMP/security.log" "$expected_security" "security operation $expected_security"
done
file_has "$TMP/codesign.log" "--verify --deep --strict" "codesign verification"
file_has "$TMP/codesign.log" "App.xcarchive/Products/Applications/App.app" "codesign archive target"
assert_clean_run_dir "signed build success"

for profile_case in \
	"profile-adhoc.plist|development or ad hoc profile" \
	"profile-expired.plist|is expired" \
	"profile-dev.plist|get-task-allow is true" \
	"profile-wrong-team.plist|not for the expected Apple team" \
	"profile-wrong-bundle.plist|application-identifier" \
	"profile-missing-uuid.plist|missing UUID" \
	"profile-malformed-uuid.plist|UUID is malformed" \
	"profile-missing-team.plist|missing TeamIdentifier" \
	"profile-team-string.plist|TeamIdentifier must be an array" \
	"profile-team-empty.plist|must identify exactly one Apple team" \
	"profile-team-extra.plist|must identify exactly one Apple team" \
	"profile-team-integer.plist|must contain a team ID string" \
	"profile-missing-expiration.plist|missing ExpirationDate" \
	"profile-expiration-string.plist|missing ExpirationDate" \
	"profile-expiration-malformed.plist|ExpirationDate is malformed" \
	"profile-task-string.plist|get-task-allow entitlement is not a boolean" \
	"profile-missing-application.plist|missing application-identifier entitlement" \
	"profile-enterprise.plist|enterprise profile with ProvisionsAllDevices"; do
	file="${profile_case%%|*}"; message="${profile_case#*|}"
	repo="$TMP/release-profile-$file"; sha="$(make_release_repo "$repo")"
	if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
		IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
		MOCK_PROFILE_PLIST_FILE="$TMP/$file" \
		run_release "$repo" "$TMP/profile-fail.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
		fail "signed build accepted invalid profile $file"
	fi
	need "$(cat "$TMP/profile-fail.out")" "$message" "profile rejection $file"
	! grep -Fq "create-keychain" "$TMP/security.log" || fail "invalid profile $file must fail before keychain creation"
	[[ ! -s $TMP/lk.log ]] || fail "invalid profile $file must fail before lk build"
	assert_clean_run_dir "invalid profile $file"
done

repo="$TMP/release-profile-no-task"; sha="$(make_release_repo "$repo")"
if ! IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
	MOCK_PROFILE_PLIST_FILE="$TMP/profile-no-task.plist" \
	run_release "$repo" "$TMP/profile-no-task.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
	cat "$TMP/profile-no-task.out" >&2
	fail "signed build rejected a profile without get-task-allow"
fi
need "$(cat "$TMP/profile-no-task.out")" "Signed IPA verified" "profile without get-task-allow success"
assert_clean_run_dir "profile without get-task-allow"

repo="$TMP/release-missing-env"; sha="$(make_release_repo "$repo")"
if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
	run_release "$repo" "$TMP/missing-env.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
	fail "signed build accepted missing distribution password"
fi
need "$(cat "$TMP/missing-env.out")" "IOS_DISTRIBUTION_CERTIFICATE_PASSWORD" "missing signing field"
[[ ! -s $TMP/security.log ]] || fail "missing signing field must fail before security"
[[ ! -s $TMP/lk.log ]] || fail "missing signing field must fail before lk"

for failure in import lk codesign; do
	repo="$TMP/release-fail-$failure"; sha="$(make_release_repo "$repo")"
	if [ "$failure" = import ]; then
		if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
			IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
			MOCK_IMPORT_FAIL=1 \
			run_release "$repo" "$TMP/fail-$failure.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
			fail "signed build succeeded despite import failure"
		fi
		need "$(cat "$TMP/fail-$failure.out")" "raw security output suppressed" "import failure message"
		forbid "$(cat "$TMP/fail-$failure.out")" "RAW_SECURITY_IMPORT_SENTINEL" "import raw output"
		forbid "$(cat "$TMP/fail-$failure.out")" "$P12_PASSWORD" "import password leak"
	elif [ "$failure" = lk ]; then
		if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
			IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
			MOCK_LK_FAIL=1 \
			run_release "$repo" "$TMP/fail-$failure.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
			fail "signed build succeeded despite lk failure"
		fi
		need "$(cat "$TMP/fail-$failure.out")" "raw build output suppressed" "lk failure message"
		forbid "$(cat "$TMP/fail-$failure.out")" "RAW_LK_BUILD_SENTINEL" "lk raw output"
	else
		if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
			IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
			MOCK_CODESIGN_FAIL=1 \
			run_release "$repo" "$TMP/fail-$failure.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
			fail "signed build succeeded despite codesign failure"
		fi
		need "$(cat "$TMP/fail-$failure.out")" "code signature verification failed" "codesign failure"
		forbid "$(cat "$TMP/fail-$failure.out")" "RAW_CODESIGN_SENTINEL" "codesign raw output"
	fi
	file_has "$TMP/security.log" "delete-keychain" "cleanup delete-keychain after $failure failure"
	assert_clean_run_dir "$failure failure"
done

repo="$TMP/release-fail-embedded"; sha="$(make_release_repo "$repo")"
if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
	IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
	MOCK_EMBEDDED_PROFILE_PLIST_FILE="$TMP/embedded-other.plist" \
	run_release "$repo" "$TMP/fail-embedded.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
	fail "signed build accepted different embedded profile"
fi
need "$(cat "$TMP/fail-embedded.out")" "different provisioning profile" "embedded profile mismatch"
assert_clean_run_dir "embedded profile failure"

for ipa_case in "MOCK_WRONG_IPA_BUILD|CFBundleVersion" "MOCK_IPA_MISSING_APP|does not contain Payload/App.app/App"; do
	var="${ipa_case%%|*}"; message="${ipa_case#*|}"
	repo="$TMP/release-ipa-$var"; sha="$(make_release_repo "$repo")"
	if ( export "$var=1"; IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
		IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
		run_release "$repo" "$TMP/ipa-fail.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1 ); then
		fail "signed build accepted invalid IPA case $var"
	fi
	need "$(cat "$TMP/ipa-fail.out")" "$message" "IPA rejection $var"
	file_has "$TMP/security.log" "delete-keychain" "cleanup after IPA failure $var"
	assert_clean_run_dir "IPA failure $var"
done

for mode in zero development two; do
	repo="$TMP/release-identity-$mode"; sha="$(make_release_repo "$repo")"
	if IOS_TEAM_ID="$TEAM_ID" IOS_DISTRIBUTION_CERTIFICATE_P12="$P12_B64" \
		IOS_DISTRIBUTION_CERTIFICATE_PASSWORD="$P12_PASSWORD" IOS_PROVISIONING_PROFILE="$PROFILE_B64" \
		MOCK_IDENTITY_MODE="$mode" \
		run_release "$repo" "$TMP/identity-$mode.out" signed-build --sha "$sha" --version 0.1.0 --app-name verily_kit --bundle-id fun.verily.app --build-number 1; then
		fail "signed build accepted identity mode $mode"
	fi
	if [ "$mode" = development ]; then
		need "$(cat "$TMP/identity-$mode.out")" "not an Apple Distribution certificate" "development identity rejection"
	else
		need "$(cat "$TMP/identity-$mode.out")" "exactly one code signing identity" "$mode identity rejection"
	fi
	file_has "$TMP/security.log" "delete-keychain" "cleanup after identity failure $mode"
	assert_clean_run_dir "identity failure $mode"
done

if command -v actionlint >/dev/null 2>&1; then
	actionlint -no-color "$WORKFLOW" || fail "actionlint rejected ios-store workflow"
fi

echo "iOS store signing contract tests passed."
