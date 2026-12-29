#!/usr/bin/env bash
# Offline signing contract tests for Verily Google Play automation.
# shellcheck disable=SC2030,SC2031
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKFLOW="$ROOT/.github/workflows/android-store.yml"
TOOLS="$ROOT/tool/store/android"
RELEASE="$TOOLS/release.sh"
INSTALLER="$TOOLS/install-tools.sh"
MONOSECRET="$TOOLS/monosecret.toml"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-android-store-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT
BASE_PATH="$PATH"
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
extract_run_block() {
	local marker="$1" output="$2"
	awk -v marker="$marker" '
		BEGIN { found = 0; in_run = 0; content_indent = -1 }
		!found && index($0, "- name: " marker) { found = 1; next }
		found && !in_run && /^[[:space:]]*run: \|/ { in_run = 1; next }
		found && in_run {
			if ($0 ~ /^[[:space:]]*$/) { print ""; next }
			match($0, /^[[:space:]]*/)
			indent = RLENGTH
			if (content_indent == -1) content_indent = indent
			if (indent < content_indent) exit
			print substr($0, content_indent + 1)
		}
	' "$WORKFLOW" >"$output"
}
list_regular_files() {
	local dir="$1" entry
	(cd "$dir" || exit 1
		for entry in * .[!.]* ..?*; do
			if [ -f "$entry" ] && [ ! -L "$entry" ]; then printf '%s\n' "$entry"; fi
		done)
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
# Static workflow, MonoSecret, manifest and toolchain checks.
# ---------------------------------------------------------------------------
for path in "$WORKFLOW" "$RELEASE" "$INSTALLER" "$MONOSECRET"; do
	[ -f "$path" ] || fail "missing required file: $path"
done
tool_files="$(list_regular_files "$TOOLS" | LC_ALL=C sort | paste -sd, -)"
[[ $tool_files == "install-tools.sh,monosecret.toml,release.sh" ]] ||
	fail "unexpected files in tool/store/android: $tool_files"
for script in "$RELEASE" "$INSTALLER"; do
	[[ $(head -n 1 "$script") == "#!/usr/bin/env bash" ]] || fail "tool script must be Bash: $script"
done

file_has "$WORKFLOW" "  workflow_run:" "automatic trigger"
file_has "$WORKFLOW" "    workflows: [release, store-release-published]" "release workflow trigger"
file_has "$WORKFLOW" "    types: [completed]" "release completion trigger"
file_has "$WORKFLOW" "  workflow_dispatch:" "manual trigger"
file_has "$WORKFLOW" "        default: true" "manual dry-run default"
file_has "$WORKFLOW" "  group: android-store-release-\${{ github.event.workflow_run.head_sha || github.sha }}" "concurrency group by immutable SHA"
file_has "$WORKFLOW" "  cancel-in-progress: false" "concurrency no cancellation"
for bad in "  push:" "  release:" "  pull_request:" "  pull_request_target:" \
	"  schedule:" "  workflow_call:" "  repository_dispatch:"; do
	file_lacks "$WORKFLOW" "$bad" "trigger guard"
done
file_has "$WORKFLOW" "permissions: {}" "top-level permissions"
for bad in "contents: write" "actions: write" "id-token:" "secrets.GITHUB_TOKEN" \
	"set -x" "lk publish" "lk cloud" "--submit" "androidpublisher" "googleapis" \
	"fastlane" "gh release" "github.run_number" "RUN_NUMBER" "review" "solana" \
	"SOLANA" "verify_apk" "build-solana"; do
	file_lacks "$WORKFLOW" "$bad" "no write/store/trace/review scope"
done
[[ $(grep -Fc "permissions:" "$WORKFLOW") -eq 4 ]] || fail "expected top-level plus three job permission blocks"
[[ $(grep -Fc "      contents: read" "$WORKFLOW") -eq 3 ]] || fail "each job must request read-only contents"
[[ $(grep -Fc "persist-credentials: false" "$WORKFLOW") -eq 3 ]] || fail "all checkouts must disable credential persistence"
[[ $(grep -Fc "fetch-depth: 0" "$WORKFLOW") -eq 3 ]] || fail "all checkouts must fetch full history"
[[ $(grep -Fc "actions/checkout@11d5960a326750d5838078e36cf38b85af677262" "$WORKFLOW") -eq 3 ]] ||
	fail "all checkouts must use pinned checkout"
[[ $(grep -Fc "dtolnay/rust-toolchain@df2a88e9fe4098bad09cb42c3dec7187f15861fc" "$WORKFLOW") -eq 1 ]] ||
	fail "signing job must use pinned Rust action"
[[ $(grep -Fc "toolchain: nightly-2026-10-21" "$WORKFLOW") -eq 1 ]] || fail "pinned Rust toolchain"
[[ $(grep -Fc "targets: wasm32-unknown-unknown,aarch64-linux-android" "$WORKFLOW") -eq 1 ]] ||
	fail "Android and Wasm targets"
[[ $(grep -Fc "secrets.OP_SERVICE_ACCOUNT_TOKEN" "$WORKFLOW") -eq 1 ]] ||
	fail "only the protected signing job may reference the environment token"
while IFS= read -r line; do
	case "$line" in
	*"@ "[0-9a-f]*) fail "unpinned action: $line" ;;
	esac
done < <(grep -E '^[[:space:]]+- uses:' "$WORKFLOW" || true)
pred="$(job_block preflight)"
dry="$(job_block dry-run)"
build="$(job_block build-play-aab)"
need "$pred" "github.repository == 'verilyfun/verily'" "repository guard"
need "$pred" "github.ref == 'refs/heads/main'" "main ref guard"
need "$pred" "github.event.workflow_run.conclusion == 'success'" "successful release guard"
need "$pred" "github.event.workflow_run.event == 'push'" "release push guard"
need "$pred" "github.event.workflow_run.event == 'release'" "release signal event guard"
need "$pred" "github.event.workflow_run.path == '.github/workflows/release.yml'" "release path guard"
need "$pred" "github.event.workflow_run.path == '.github/workflows/store-release-published.yml'" "signal path guard"
need "$pred" "github.event.workflow_run.head_repository.full_name == 'verilyfun/verily'" "release origin guard"
need "$pred" "github.event_name == 'workflow_dispatch'" "manual dispatch guard"
need "$pred" "github.event.workflow_run.head_sha" "immutable event SHA"
need "$pred" "tool/store/check_release_version.sh" "centralized metadata checker"
need "$pred" "tool/store/check_signing_readiness.sh" "protected readiness check"
need "$pred" "android-store.yml/runs?per_page=100" "prior signing run history"
need "$pred" "display_title == \$title" "dedupe by exact run title"
need "$pred" "already succeeded" "duplicate skip notice"
need "$pred" "fun.verily.app" "package check"
need "$pred" "published, non-draft and non-prerelease" "published release guard"
need "$pred" "route=release-signal" "release signal route"
need "$pred" "route=tag" "tag route"
need "$pred" "unsupported release workflow_run path" "unsupported route rejection"
need "$pred" "published release signal tag" "published signal tag guard"
forbid "$pred" "github.event_name == 'release'" "published release direct event guard"
forbid "$pred" "github.event.release" "published release payload guard"
for bad in "secrets." "environment:" "monosecret" "install-tools.sh"; do
	forbid "$pred" "$bad" "preflight credential boundary"
done
for bad in "secrets." "environment:" "monosecret" "install-tools.sh" "lk build"; do
	forbid "$dry" "$bad" "dry-run credential boundary"
done
need "$dry" "bash tool/store/android/release.sh dry-run" "dry-run script"
need "$build" "name: android-play-aab" "protected signing environment"
need "$build" "secrets.OP_SERVICE_ACCOUNT_TOKEN" "protected environment token"
need "$build" "install-tools.sh" "signed tool install"
need "$build" "--file tool/store/android/monosecret.toml" "isolated MonoSecret file"
need "$build" "run --profile play_aab" "isolated profile"
for field in PLAY_KEYSTORE_BASE64 PLAY_KEYSTORE_PASSWORD PLAY_KEY_ALIAS PLAY_KEY_PASSWORD; do
	need "$build" "--include $field" "isolated include $field"
done
need "$build" "bash tool/store/android/release.sh build-play-aab" "Play build script"
need "$build" "github.ref == 'refs/heads/main'" "signed main branch restriction"
need "$build" "github.event_name == 'workflow_run'" "signed workflow_run job guard"
need "$build" "github.event.workflow_run.path == '.github/workflows/store-release-published.yml'" "signed signal path guard"
need "$build" "github.event.workflow_run.event == 'release'" "signed signal event guard"
need "$build" "Re-verify immutable origin commit and release tag before repository scripts" "signed source recheck"
need "$build" "route=release-signal" "signed signal source recheck"
need "$build" "WORKFLOW_PATH:-} == .github/workflows/store-release-published.yml" "signed signal path reverify"
need "$build" "signing requires a workflow_run on refs/heads/main" "signed main ref reverify"
need "$build" "bash tool/store/check_signing_readiness.sh \"\$source_sha\"" "signed protected readiness recheck"
need "$build" 'git show "$origin_main:tool/release_source.sh"' "signed job asks the copy of the check on main"
need "$build" "GH_TOKEN: \${{ github.token }}" "signed readiness read token"
need "$build" "tool/store/check_release_version.sh --root \"\$PWD\"" "signed metadata recheck"
need "$build" "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02" "pinned artifact retention action"
need "$build" "verily-android-play-aab-" "artifact name prefix"
file_has "$WORKFLOW" "tool/store/android/release.sh dry-run --sha \"\$EXPECTED_SHA\" --version \"\$EXPECTED_VERSION\" --build-number \"\$BUILD_NUMBER\"" "dry run args"
file_lacks "$WORKFLOW" "--app-target" "workflow uses named platform, not absent target"

profile="$(awk '/^\[profiles\.play_aab\.defaults\]$/ { f = 1 } f { print }' "$MONOSECRET")"
need "$(cat "$MONOSECRET")" "uri = \"onepassword+token://verily\"" "verily vault provider"
need "$profile" "inherit = false" "play_aab isolation"
need "$profile" "providers = [\"verily_1password\"]" "1Password provider"
need "$profile" "op://verily/android-play-aab/" "vault item refs"
need "$profile" 'ref = { item = "android-play-aab", field = "KEYSTORE_BASE64" }' "keystore ref"
need "$profile" 'ref = { item = "android-play-aab", field = "KEYSTORE_PASSWORD" }' "keystore password ref"
need "$profile" 'ref = { item = "android-play-aab", field = "KEY_ALIAS" }' "key alias ref"
need "$profile" 'ref = { item = "android-play-aab", field = "KEY_PASSWORD" }' "key password ref"
need "$profile" "ephemeral = true" "ephemeral token"
need "$profile" "providers = [\"env\"]" "env-only token"
[[ $(grep -Fc 'ref = {' <<<"$profile") -eq 4 ]] || fail "play_aab must resolve exactly four fields"
for bad in "IOS_TEAM_ID" "IOS_PROVISIONING_PROFILE" "android-solana" "review" "DATABASE_URL"; do
	forbid "$profile" "$bad" "play_aab profile isolation"
done

for needle in "LEPTOSKIT_VERSION=0.5.2" "MONOSECRET_VERSION=0.5.5" \
	"MONOSECRET_SHA256=43c4745646ace7e8576d17f162edb7d38ab52a3595a11254ef77192599268e8b" \
	"OP_VERSION=2.43.0" "BINARYEN_VERSION=132" "BUNDLETOOL_VERSION=1.18.3" \
	"GRADLE_WRAPPER_SHA256=3b8a25775a69158b5ad2b1d17a80a88dc7b40a352a73eb27d06c612a7ce68e98" \
	"ANDROID_PLATFORM_VERSION=android-36" "ANDROID_BUILD_TOOLS_VERSION=36.0.0" \
	"ANDROID_NDK_VERSION=27.1.12297006" "ANDROID_CMAKE_VERSION=3.31.6" \
	"Android NDK" "verify_sha256" "unexpected monosecret version"; do
	file_has "$INSTALLER" "$needle" "pinned Android installer"
done
file_lacks "$INSTALLER" "cargo install" "installer must not use cargo install"
file_lacks "$INSTALLER" "REVIEW_ENABLED" "installer must not carry review paths"
file_lacks "$INSTALLER" "openbudget" "installer must be Verily specific"

for needle in "set -euo pipefail" "trap cleanup EXIT" "trap 'exit 130' INT" "trap 'exit 143' TERM" \
	"PACKAGE_ID=fun.verily.app" "tool/store/check_release_version.sh" \
	"mktemp -d \"\$runner_temp/verily-android-store.XXXXXXXX\"" \
	"private signing workspace must be outside the repository" \
	"storepass:env LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD" \
	"LEPTOSKIT_ANDROID_KEYSTORE=\"\$keystore_path\"" \
	"LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD=\"\$keystore_password\"" \
	"LEPTOSKIT_ANDROID_KEY_ALIAS=\"\$key_alias\"" \
	"LEPTOSKIT_ANDROID_KEY_PASSWORD=\"\$key_password\"" \
	"unset \"\$name\"" "lk_path\" build --release --platform android --build-number" \
	"bundletool validate --bundle=" "bundletool dump manifest --bundle=" \
	"jarsigner_path\" -verify" "keytool_path\" -printcert -jarfile" \
	"SHA256SUMS" "staged Android artifact directory contains unexpected files" \
	"raw build output suppressed" "could not read the signing keystore" \
	"could not verify the signing key alias" \
	"public dry-run must be credential-free" "does not match build.json build"; do
	file_has "$RELEASE" "$needle" "release script safety"
done
for bad in "set -x" "lk publish" "--submit" "androidpublisher" "googleapis" \
	"solana" "SOLANA" "verify_apk" "app-target" "custody" "altool"; do
	file_lacks "$RELEASE" "$bad" "release script scope guard"
done

# Native Android build support must exist for this automation.
apk_manifest="$ROOT/android/app/src/main/AndroidManifest.xml"
[ -f "$apk_manifest" ] || fail "Android app manifest is missing"
apk_gradle="$ROOT/android/app/build.gradle.kts"
file_has "$apk_gradle" "LEPTOSKIT_ANDROID_KEYSTORE" "Android host signing config"
file_has "$apk_gradle" "LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD" "Android host keystore password"
file_has "$apk_gradle" "LEPTOSKIT_ANDROID_KEY_ALIAS" "Android host key alias"
file_has "$apk_gradle" "LEPTOSKIT_ANDROID_KEY_PASSWORD" "Android host key password"
[[ -x "$ROOT/android/gradlew" ]] || fail "Android gradle wrapper script missing"
[ -f "$ROOT/android/gradle/wrapper/gradle-wrapper.jar" ] || fail "Android gradle wrapper jar missing"
[[ $(sha256sum "$ROOT/android/gradle/wrapper/gradle-wrapper.jar" | awk '{print $1}') == 3b8a25775a69158b5ad2b1d17a80a88dc7b40a352a73eb27d06c612a7ce68e98 ]] ||
	fail "Android gradle wrapper checksum changed"
[[ -f "$ROOT/leptoskit.toml" ]] || fail "leptoskit.toml missing"
grep -Eq '^platforms *= *\[[^]]*"android"' "$ROOT/leptoskit.toml" || fail "leptoskit.toml must enable android"
grep -Fq 'package_id = "fun.verily.app"' "$ROOT/leptoskit.toml" || fail "leptoskit package id mismatch"

# ---------------------------------------------------------------------------
# Workflow preflight gate and release.sh direct source/dry-run checks.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/gate-bin"
cat >"$TMP/gate-bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${MOCK_GH_LOG:?}"
if [ "${MOCK_GH_FAIL:-0}" = 1 ]; then printf 'RAW_GH_API_FAILURE\n' >&2; exit 1; fi
case "$*" in
"api repos/verilyfun/verily/releases/tags/"*)
	if [ -n "${MOCK_RELEASE_JSON:-}" ]; then printf '%s\n' "$MOCK_RELEASE_JSON"; else printf 'HTTP 404: Not Found\n' >&2; exit 1; fi
	;;
"api --paginate --slurp repos/verilyfun/verily/actions/workflows/android-store.yml/runs?per_page=100")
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
extract_run_block "Verify origin, immutable tag and SHA before repository scripts" "$TMP/preflight-step.sh"
[ -s "$TMP/preflight-step.sh" ] || fail "could not extract preflight verification script"
bash -n "$TMP/preflight-step.sh" || fail "preflight script has syntax errors"

make_repo() {
	local dir="$1" build_number="${2:-42}" package="${3:-fun.verily.app}" platforms="${4:-[\"web\", \"ios\", \"android\"]}"
	rm -rf "$dir"; mkdir -p "$dir/tool/store" "$dir/android/app/src/main"
	printf '// Android host fixture\n' >"$dir/android/app/build.gradle.kts"
	printf '<manifest />\n' >"$dir/android/app/src/main/AndroidManifest.xml"
	git init -q "$dir"; git -C "$dir" symbolic-ref HEAD refs/heads/main
	git -C "$dir" config user.name "Verily Test"; git -C "$dir" config user.email "test@verily.invalid"
	cat >"$dir/Cargo.toml" <<'EOF'
[package]
name = "verily_kit"
version = "0.1.0"
edition = "2024"
EOF
	cat >"$dir/leptoskit.toml" <<EOF
[app]
name = "verily_kit"
version = "0.1.0"
platforms = $platforms

[native]
package_id = "$package"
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
	cp "$ROOT/tool/store/check_release_version.sh" "$dir/tool/store/check_release_version.sh"
	cp "$ROOT/tool/store/check_signing_readiness.sh" "$dir/tool/store/check_signing_readiness.sh"
	cp "$ROOT/tool/release_source.sh" "$dir/tool/release_source.sh"
	git -C "$dir" add .; git -C "$dir" commit -q -m "fixture"
	git -C "$dir" update-ref refs/remotes/origin/main HEAD
	git -C "$dir" rev-parse HEAD
}
fixture_snapshot() {
	git -C "$1" add -A
	git -C "$1" commit -q -m "fixture update"
	git -C "$1" update-ref refs/remotes/origin/main HEAD
}
fixture_release_tag() {
	git -C "$1" tag -a v0.1.0 -m "release fixture" "$2"
}
run_preflight() {
	local label="$1" repo="$2"; shift 2
	local sha_for_ready readiness_runs readiness_jobs
	sha_for_ready="${READY_SHA:-${HEAD_SHA:-${EXPECTED_SHA:-}}}"
	[ -n "$sha_for_ready" ] || sha_for_ready="$OTHER_SHA"
	readiness_runs="${MOCK_READINESS_RUNS:-$(jq -cn --arg sha "$sha_for_ready" '{workflow_runs:[{id:12,head_sha:$sha,head_branch:"main",event:"push",path:".github/workflows/signing-readiness.yml",repository:{full_name:"verilyfun/verily"},head_repository:{full_name:"verilyfun/verily"},status:"completed",conclusion:"success",run_number:1,run_attempt:1,run_started_at:"2026-01-01T00:00:00Z"}]}')}"
	readiness_jobs="${MOCK_READINESS_JOBS:-$(printf '%s\n' 'Reject inherited signing token' 'Android Play signing token present' 'iOS signing token present' | jq -R --arg sha "$sha_for_ready" '{name:.,head_sha:$sha,status:"completed",conclusion:"success"}' | jq -s '{jobs:.}')}"
	: >"$TMP/preflight-gh-$label"; : >"$TMP/preflight-out-$label"
	(cd "$repo" && env PATH="$TMP/gate-bin:$BASE_PATH" \
		EVENT_NAME="${EVENT_NAME:-workflow_run}" EVENT_SHA="${EVENT_SHA:-$OTHER_SHA}" \
		REF="${REF:-refs/heads/main}" REF_TYPE="${REF_TYPE:-branch}" \
		WORKFLOW_CONCLUSION="${WORKFLOW_CONCLUSION:-success}" \
		WORKFLOW_EVENT="${WORKFLOW_EVENT:-push}" \
		WORKFLOW_PATH="${WORKFLOW_PATH:-.github/workflows/release.yml}" \
		HEAD_BRANCH="${HEAD_BRANCH:-v0.1.0}" \
		HEAD_REPOSITORY="${HEAD_REPOSITORY:-verilyfun/verily}" \
		HEAD_SHA="${HEAD_SHA:-$EXPECTED_SHA}" INPUT_DRY_RUN="${INPUT_DRY_RUN:-}" \
		RELEASE_TAG="${RELEASE_TAG:-}" \
		GH_TOKEN=synthetic-read-token GITHUB_REPOSITORY=verilyfun/verily \
		GITHUB_OUTPUT="$TMP/preflight-out-$label" \
		MOCK_GH_LOG="$TMP/preflight-gh-$label" MOCK_RELEASE_JSON="${MOCK_RELEASE_JSON:-}" \
		MOCK_PRIOR_RUNS="${MOCK_PRIOR_RUNS:-}" MOCK_PRIOR_JOBS="${MOCK_PRIOR_JOBS:-}" \
		MOCK_READINESS_RUNS="$readiness_runs" MOCK_READINESS_JOBS="$readiness_jobs" \
		bash "$TMP/preflight-step.sh") >"$TMP/preflight-$label.log" 2>&1
}
preflight_ok() {
	local label="$1" repo="$2"; shift 2
	if ! run_preflight "$label" "$repo" "$@"; then
		cat "$TMP/preflight-$label.log" >&2; fail "preflight unexpectedly failed: $label"
	fi
}
preflight_fail() {
	local label="$1" repo="$2" needle="$3"; shift 3
	if run_preflight "$label" "$repo" "$@"; then
		cat "$TMP/preflight-$label.log" >&2; fail "preflight unexpectedly passed: $label"
	fi
	need "$(cat "$TMP/preflight-$label.log")" "$needle" "preflight rejection: $label"
	! grep -Fq "signing=true" "$TMP/preflight-out-$label" ||
		fail "preflight emitted signing=true after rejection: $label"
}

OTHER_SHA=3333333333333333333333333333333333333333
valid_release_json='{"tag_name":"v0.1.0","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z"}'
preflight_repo="$TMP/preflight-repo"
EXPECTED_SHA="$(make_repo "$preflight_repo")"
HEAD_SHA="$EXPECTED_SHA" preflight_ok no-tag "$preflight_repo" HEAD_BRANCH=v0.1.0
file_has "$TMP/preflight-out-no-tag" "signing=false" "no-tag skip output"
file_has "$TMP/preflight-out-no-tag" "version=0.1.0" "no-tag version output"
file_has "$TMP/preflight-out-no-tag" "build_number=42" "no-tag build output"
[[ ! -s $TMP/preflight-gh-no-tag ]] || fail "preflight queried release API without tag"
need "$(cat "$TMP/preflight-no-tag.log")" "skipping signed Android build" "no-tag skip notice"

tagged_repo="$TMP/preflight-tagged"
EXPECTED_SHA="$(make_repo "$tagged_repo")"
fixture_release_tag "$tagged_repo" "$EXPECTED_SHA"
HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" preflight_ok valid "$tagged_repo"
file_has "$TMP/preflight-out-valid" "sha=$EXPECTED_SHA" "valid sha output"
file_has "$TMP/preflight-out-valid" "version=0.1.0" "valid version output"
file_has "$TMP/preflight-out-valid" "build_number=42" "valid build output"
file_has "$TMP/preflight-out-valid" "signing=true" "valid signing output"
file_has "$TMP/preflight-gh-valid" "repos/verilyfun/verily/releases/tags/v0.1.0" "release API endpoint"
need "$(cat "$TMP/preflight-valid.log")" "Verified workflow_run source" "valid summary"
HEAD_SHA="$EXPECTED_SHA" HEAD_BRANCH=refs/tags/v0.1.0 MOCK_RELEASE_JSON="$valid_release_json" \
	preflight_ok valid-ref "$tagged_repo"
file_has "$TMP/preflight-out-valid-ref" "signing=true" "refs/tags head_branch accepted"
file_has "$TMP/preflight-gh-valid" "signing-readiness.yml/runs?head_sha=$EXPECTED_SHA" "protected readiness lookup"

(
	export WORKFLOW_PATH=.github/workflows/store-release-published.yml WORKFLOW_EVENT=release \
		HEAD_BRANCH=unexpected-release-head-branch HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json"
	preflight_ok release-signal "$tagged_repo"
)
file_has "$TMP/preflight-out-release-signal" "signing=true" "published release signal output"
file_has "$TMP/preflight-gh-release-signal" "signing-readiness.yml/runs?head_sha=$EXPECTED_SHA" "published release readiness lookup"

(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON=""
	preflight_fail delayed-publication-tag "$tagged_repo" "could not query the published GitHub release"
)
(
	export WORKFLOW_PATH=.github/workflows/store-release-published.yml WORKFLOW_EVENT=release \
		HEAD_BRANCH=refs/heads/main HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json"
	preflight_ok delayed-publication-signal "$tagged_repo"
)
file_has "$TMP/preflight-out-delayed-publication-signal" "signing=true" "delayed publication signal output"

(
	export EVENT_NAME=release EVENT_SHA="$EXPECTED_SHA" REF=refs/tags/v0.1.0 REF_TYPE=tag \
		RELEASE_TAG=v0.1.0 HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json"
	preflight_fail direct-release "$tagged_repo" "unsupported event: release"
)
(
	export EVENT_NAME=workflow_run REF=refs/tags/v0.1.0 REF_TYPE=tag \
		HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json"
	preflight_fail non-main-ref "$tagged_repo" "runs must start from refs/heads/main"
)

(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_READINESS_RUNS='{"workflow_runs":[]}'
	preflight_fail missing-readiness "$tagged_repo" "signing readiness did not succeed for release commit"
)
(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_READINESS_RUNS='{"workflow_runs":[{"id":12,"head_sha":"'$EXPECTED_SHA'","head_branch":"main","event":"push","path":".github/workflows/signing-readiness.yml","repository":{"full_name":"verilyfun/verily"},"head_repository":{"full_name":"verilyfun/verily"},"status":"completed","conclusion":"failure","run_number":1,"run_attempt":1,"run_started_at":"2026-01-01T00:00:00Z"}]}'
	preflight_fail failed-readiness "$tagged_repo" "signing readiness did not succeed for release commit"
)

prior_runs='[{"workflow_runs":[{"id":55,"display_title":"android-store '$EXPECTED_SHA'","event":"workflow_run"}]}]'
prior_jobs='[{"jobs":[{"name":"Build and verify signed Play AAB","status":"completed","conclusion":"success"}]}]'
(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS="$prior_jobs"
	preflight_ok deduped "$tagged_repo"
)
file_has "$TMP/preflight-out-deduped" "signing=false" "duplicate skip output"
need "$(cat "$TMP/preflight-deduped.log")" "skipping duplicate signing" "duplicate skip message"
if grep -Fq 'signing-readiness.yml/runs' "$TMP/preflight-gh-deduped"; then
	fail "duplicate Android signing must skip before readiness lookup"
fi
prior_jobs='[{"jobs":[{"name":"Build and verify signed Play AAB","status":"completed","conclusion":"failure"}]}]'
(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS="$prior_jobs"
	preflight_ok prior-failed "$tagged_repo"
)
file_has "$TMP/preflight-out-prior-failed" "signing=true" "prior failed signing must not skip"
other_runs='[{"workflow_runs":[{"id":56,"display_title":"android-store 4444444444444444444444444444444444444444","event":"workflow_run"}]}]'
(
	export HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_PRIOR_RUNS="$other_runs" MOCK_PRIOR_JOBS='[{"jobs":[{"name":"Build and verify signed Play AAB","status":"completed","conclusion":"success"}]}]'
	preflight_ok prior-other-sha "$tagged_repo"
)
file_has "$TMP/preflight-out-prior-other-sha" "signing=true" "different-SHA prior success output"
(
	export WORKFLOW_PATH=.github/workflows/store-release-published.yml WORKFLOW_EVENT=release \
		HEAD_BRANCH=unexpected-release-head-branch HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		MOCK_PRIOR_RUNS="$prior_runs" MOCK_PRIOR_JOBS='[{"jobs":[{"name":"Build and verify signed Play AAB","status":"completed","conclusion":"success"}]}]'
	preflight_ok deduped-signal "$tagged_repo"
)
file_has "$TMP/preflight-out-deduped-signal" "signing=false" "same-SHA signal duplicate skip output"
if grep -Fq 'signing-readiness.yml/runs' "$TMP/preflight-gh-deduped-signal"; then
	fail "duplicate signal signing must skip before readiness lookup"
fi

stale_repo="$TMP/preflight-stale"
EXPECTED_SHA="$(make_repo "$stale_repo")"
fixture_release_tag "$stale_repo" "$EXPECTED_SHA"
printf 'next\n' >"$stale_repo/next.txt"
fixture_snapshot "$stale_repo"
EXPECTED_SHA="$(git -C "$stale_repo" rev-parse HEAD)"
HEAD_SHA="$EXPECTED_SHA" preflight_ok stale-tag "$stale_repo"
file_has "$TMP/preflight-out-stale-tag" "signing=false" "stale tag skip"
[[ ! -s $TMP/preflight-gh-stale-tag ]] || fail "preflight queried release API for stale tag"

EXPECTED_SHA="$(git -C "$tagged_repo" rev-parse HEAD)"
for spec in \
	"WORKFLOW_CONCLUSION|failure|release workflow_run must have succeeded" \
	"WORKFLOW_EVENT|workflow_dispatch|unsupported release workflow_run path" \
	"WORKFLOW_PATH|.github/workflows/other.yml|unsupported release workflow_run path" \
	"HEAD_REPOSITORY|other/repo|release workflow_run must come from verilyfun/verily"; do
	IFS='|' read -r key value needle <<<"$spec"
	label="reject-${key//_/-}"
	(
		export "$key=$value"
		HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
			preflight_fail "$label" "$tagged_repo" "$needle"
	)
done
(
	export WORKFLOW_PATH=.github/workflows/store-release-published.yml WORKFLOW_EVENT=push
	HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		preflight_fail reject-signal-wrong-event "$tagged_repo" "unsupported release workflow_run path"
)
HEAD_SHA="$EXPECTED_SHA" HEAD_BRANCH=refs/heads/other MOCK_RELEASE_JSON="$valid_release_json" \
	preflight_ok wrong-branch "$tagged_repo"
file_has "$TMP/preflight-out-wrong-branch" "signing=false" "wrong tag head_branch skip"

for spec in \
	"draft|{\"tag_name\":\"v0.1.0\",\"draft\":true,\"prerelease\":false,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"prerelease|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":true,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"unpublished|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":false,\"published_at\":null}" \
	"empty-published-at|{\"tag_name\":\"v0.1.0\",\"draft\":false,\"prerelease\":false,\"published_at\":\"\"}" \
	"wrong-tag|{\"tag_name\":\"v9.9.9\",\"draft\":false,\"prerelease\":false,\"published_at\":\"2026-01-01T00:00:00Z\"}" \
	"malformed|{\"tag_name\":"; do
	label="${spec%%|*}"; json="${spec#*|}"
	HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$json" \
		preflight_fail "release-$label" "$tagged_repo" "must be published, non-draft and non-prerelease before signing"
done
if MOCK_GH_FAIL=1 HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
	run_preflight api-error "$tagged_repo"; then
	fail "preflight accepted release API failure"
fi
need "$(cat "$TMP/preflight-api-error.log")" "could not query the published GitHub release" "API failure message"
forbid "$(cat "$TMP/preflight-api-error.log")" "RAW_GH_API_FAILURE" "API failure raw output"

# Use the real preflight script with manual dispatch env.
if ! (cd "$tagged_repo" && env PATH="$TMP/gate-bin:$BASE_PATH" \
	EVENT_NAME=workflow_dispatch EVENT_SHA="$EXPECTED_SHA" REF=refs/heads/main REF_TYPE=branch \
	WORKFLOW_CONCLUSION= WORKFLOW_EVENT= WORKFLOW_PATH= HEAD_BRANCH= HEAD_REPOSITORY= \
	HEAD_SHA= INPUT_DRY_RUN=true GH_TOKEN=synthetic-read-token GITHUB_REPOSITORY=verilyfun/verily \
	GITHUB_OUTPUT="$TMP/preflight-out-manual" MOCK_GH_LOG="$TMP/preflight-gh-manual" \
	MOCK_RELEASE_JSON="$valid_release_json" bash "$TMP/preflight-step.sh") >"$TMP/preflight-manual.log" 2>&1; then
	cat "$TMP/preflight-manual.log" >&2; fail "manual dry-run preflight failed"
fi
file_has "$TMP/preflight-out-manual" "signing=false" "manual dry-run signing=false"
file_has "$TMP/preflight-out-manual" "version=0.1.0" "manual dry-run version"
[[ ! -s $TMP/preflight-gh-manual ]] || fail "manual dry-run called release API"
if (cd "$tagged_repo" && env PATH="$TMP/gate-bin:$BASE_PATH" \
	EVENT_NAME=workflow_dispatch EVENT_SHA="$EXPECTED_SHA" REF=refs/heads/main REF_TYPE=branch \
	INPUT_DRY_RUN=false GH_TOKEN=synthetic-read-token GITHUB_REPOSITORY=verilyfun/verily \
	GITHUB_OUTPUT="$TMP/preflight-out-manual-fail" \
	MOCK_GH_LOG="$TMP/preflight-gh-manual-fail" bash "$TMP/preflight-step.sh") >"$TMP/preflight-manual-fail.log" 2>&1; then
	fail "manual dry_run=false must be rejected"
fi
need "$(cat "$TMP/preflight-manual-fail.log")" "dry_run must be true" "manual signed rejection"

# Version, package, platform, build, ancestry and API guard negatives.
for case in cargo-mismatch lock-mismatch bad-build missing-build wrong-package wrong-platform; do
	repo="$TMP/preflight-$case"
	EXPECTED_SHA="$(make_repo "$repo")"
	case "$case" in
	cargo-mismatch)
		sed -i 's/^version = "0.1.0"/version = "9.9.9"/' "$repo/Cargo.toml"
		needle="release version metadata check failed"
		;;
	lock-mismatch)
		replace_lock_root_version "$repo/Cargo.lock" 9.9.9
		needle="Cargo.lock verily_kit version 9.9.9"
		;;
	bad-build)
		printf '{"build":0}\n' >"$repo/build.json"
		needle="build.json must contain a single positive integer build field"
		;;
	missing-build)
		rm "$repo/build.json"
		needle="build.json can't be read"
		;;
	wrong-package)
		rm -rf "$repo"; EXPECTED_SHA="$(make_repo "$repo" 42 com.example.wrong)"
		needle="package_id must be fun.verily.app"
		;;
	wrong-platform)
		rm -rf "$repo"; EXPECTED_SHA="$(make_repo "$repo" 42 fun.verily.app '["web", "ios"]')"
		needle="platforms must include android"
		;;
	esac
	[[ $case == wrong-package || $case == wrong-platform ]] || fixture_snapshot "$repo"
	EXPECTED_SHA="$(git -C "$repo" rev-parse HEAD)"
	fixture_release_tag "$repo" "$EXPECTED_SHA"
	HEAD_SHA="$EXPECTED_SHA" MOCK_RELEASE_JSON="$valid_release_json" \
		preflight_fail "$case" "$repo" "$needle"
	[[ ! -s $TMP/preflight-gh-$case ]] || fail "preflight queried release API before $case rejection"
done

nonmain="$TMP/preflight-nonmain"
make_repo "$nonmain" >/dev/null
git -C "$nonmain" checkout -q -b feature
printf 'feature\n' >"$nonmain/feature.txt"
git -C "$nonmain" add feature.txt; git -C "$nonmain" commit -q -m "feature"
nonmain_sha="$(git -C "$nonmain" rev-parse HEAD)"
if (cd "$nonmain" && env PATH="$TMP/gate-bin:$BASE_PATH" \
	EVENT_NAME=workflow_dispatch EVENT_SHA="$nonmain_sha" REF=refs/heads/main REF_TYPE=branch \
	INPUT_DRY_RUN=true GH_TOKEN=synthetic GITHUB_REPOSITORY=verilyfun/verily \
	GITHUB_OUTPUT="$TMP/preflight-out-nonmain" \
	MOCK_GH_LOG="$TMP/preflight-gh-nonmain" bash "$TMP/preflight-step.sh") >"$TMP/preflight-nonmain.log" 2>&1; then
	fail "preflight accepted non-main commit"
fi
need "$(cat "$TMP/preflight-nonmain.log")" "not on origin/main" "non-main ancestry rejection"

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
cut_repo="$TMP/preflight-cut"
cut_base="$(make_repo "$cut_repo")"
make_cut "$cut_repo"
cut_sha="$(commit_cut "$cut_repo")"
export WORKFLOW_EVENT=release WORKFLOW_PATH=.github/workflows/store-release-published.yml
HEAD_SHA="$cut_sha" READY_SHA="$cut_base" HEAD_BRANCH=v0.2.0 MOCK_RELEASE_JSON="$CUT_RELEASE_JSON" \
	preflight_ok cut "$cut_repo"
file_has "$TMP/preflight-out-cut" "sha=$cut_sha" "graduated release sha output"
file_has "$TMP/preflight-out-cut" "version=0.2.0" "graduated release version output"
file_has "$TMP/preflight-out-cut" "build_number=43" "graduated release build output"
file_has "$TMP/preflight-out-cut" "signing=true" "graduated release is signed"
file_has "$TMP/preflight-gh-cut" "signing-readiness.yml/runs?head_sha=$cut_base" "readiness of the main commit"
if ! (cd "$cut_repo" && bash "$RELEASE" source-check --sha "$cut_sha" --mode workflow_run) >"$TMP/cut-source.out" 2>&1; then
	cat "$TMP/cut-source.out" >&2; fail "release.sh rejected a graduated release"
fi
HEAD_SHA="$cut_sha" READY_SHA="$cut_sha" HEAD_BRANCH=v0.2.0 MOCK_RELEASE_JSON="$CUT_RELEASE_JSON" \
	preflight_fail cut-not-ready "$cut_repo" "no signing-readiness run exists for $cut_base"

forged_repo="$TMP/preflight-forged-cut"
forged_base="$(make_repo "$forged_repo")"
make_cut "$forged_repo"
# The release's own copy of the check must not decide.
printf '#!/usr/bin/env bash\necho %s\n' "$forged_base" >"$forged_repo/tool/release_source.sh"
forged_sha="$(commit_cut "$forged_repo")"
HEAD_SHA="$forged_sha" READY_SHA="$forged_base" HEAD_BRANCH=v0.2.0 MOCK_RELEASE_JSON="$CUT_RELEASE_JSON" \
	preflight_fail forged-cut "$forged_repo" "is not a release cut of $forged_base"
[[ ! -s $TMP/preflight-gh-forged-cut ]] || fail "preflight queried GitHub for a forged cut"
if (cd "$forged_repo" && bash "$RELEASE" source-check --sha "$forged_sha" --mode workflow_run) >"$TMP/forged-source.out" 2>&1; then
	fail "release.sh accepted a forged cut"
fi
need "$(cat "$TMP/forged-source.out")" "no release cut of it" "release.sh forged cut rejection"

# A check on main that says nothing has checked nothing.
empty_repo="$TMP/preflight-empty-check"
make_repo "$empty_repo" >/dev/null
: >"$empty_repo/tool/release_source.sh"
fixture_snapshot "$empty_repo"
empty_base="$(git -C "$empty_repo" rev-parse HEAD)"
make_cut "$empty_repo"
empty_sha="$(commit_cut "$empty_repo")"
HEAD_SHA="$empty_sha" READY_SHA="$empty_base" HEAD_BRANCH=v0.2.0 MOCK_RELEASE_JSON="$CUT_RELEASE_JSON" \
	preflight_fail empty-check "$empty_repo" "named no commit"
if (cd "$empty_repo" && bash "$RELEASE" source-check --sha "$empty_sha" --mode workflow_run) >"$TMP/empty-source.out" 2>&1; then
	fail "release.sh accepted a release that nothing checked"
fi
need "$(cat "$TMP/empty-source.out")" "named no commit" "release.sh empty check rejection"
unset WORKFLOW_EVENT WORKFLOW_PATH

# release.sh direct public dry-run and source-check.
dry_repo="$TMP/dry-repo"
dry_sha="$(make_repo "$dry_repo")"
if ! (cd "$dry_repo" && env PATH="$TMP/gate-bin:$BASE_PATH" bash "$RELEASE" dry-run \
	--sha "$dry_sha" --version 0.1.0 --build-number 42) >"$TMP/dry.out" 2>&1; then
	cat "$TMP/dry.out" >&2; fail "release.sh dry-run rejected clean main commit"
fi
need "$(cat "$TMP/dry.out")" "Public dry-run passed" "dry-run summary"
if (cd "$dry_repo" && env PLAY_KEYSTORE_BASE64=secret bash "$RELEASE" dry-run \
	--sha "$dry_sha" --version 0.1.0 --build-number 42) >"$TMP/dry-secret.out" 2>&1; then
	fail "dry-run accepted signing credentials"
fi
need "$(cat "$TMP/dry-secret.out")" "credential-free" "dry-run credential rejection"
if (cd "$dry_repo" && bash "$RELEASE" dry-run --sha "$dry_sha" --version 9.9.9 --build-number 42) \
	>"$TMP/dry-version.out" 2>&1; then
	fail "dry-run accepted mismatched version"
fi
need "$(cat "$TMP/dry-version.out")" "does not match leptoskit.toml app.version" "dry-run version guard"
if (cd "$dry_repo" && bash "$RELEASE" dry-run --sha "$dry_sha" --version 0.1.0 --build-number 41) \
	>"$TMP/dry-build.out" 2>&1; then
	fail "dry-run accepted mismatched build counter"
fi
need "$(cat "$TMP/dry-build.out")" "does not match build.json build 42" "dry-run build counter guard"
if (cd "$dry_repo" && bash "$RELEASE" dry-run --sha "$OTHER_SHA" --version 0.1.0 --build-number 42) \
	>"$TMP/dry-sha.out" 2>&1; then
	fail "dry-run accepted wrong SHA"
fi
need "$(cat "$TMP/dry-sha.out")" "does not match expected" "dry-run SHA guard"
if (cd "$dry_repo" && env OP_SERVICE_ACCOUNT_TOKEN=secret bash "$RELEASE" dry-run \
	--sha "$dry_sha" --version 0.1.0 --build-number 42) >"$TMP/dry-token.out" 2>&1; then
	fail "dry-run accepted service token"
fi
need "$(cat "$TMP/dry-token.out")" "credential-free" "dry-run token guard"

# ---------------------------------------------------------------------------
# Signed Play AAB build and verification with mocked Android/JDK tools.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/mock-bin" "$TMP/mock-proof"
cat >"$TMP/mock-bin/lk" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
record() {
	local arg name
	{
		printf 'BEGIN lk\n'
		for arg in "$@"; do printf 'ARG %s\n' "$arg"; done
		for name in LEPTOSKIT_ANDROID_KEYSTORE LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD \
			LEPTOSKIT_ANDROID_KEY_ALIAS LEPTOSKIT_ANDROID_KEY_PASSWORD \
			LEPTOSKIT_ANDROID_KEYSTORE_BASE64 PLAY_KEYSTORE_BASE64 \
			PLAY_KEYSTORE_PASSWORD PLAY_KEY_ALIAS PLAY_KEY_PASSWORD OP_SERVICE_ACCOUNT_TOKEN; do
			printf 'ENV %s=%s\n' "$name" "${!name-}"
		done
		printf 'END lk\n'
	} >>"${MOCK_RECORD:?}"
}
record "$@"
if [ "${MOCK_LK_FAIL:-0}" = 1 ]; then
	printf 'RAW_LK_FAILURE %s %s\n' "${LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD-}" "${OP_SERVICE_ACCOUNT_TOKEN-}" >&2
	exit 9
fi
if [ -n "${LEPTOSKIT_ANDROID_KEYSTORE:-}" ]; then
	stat -c '%a' "$LEPTOSKIT_ANDROID_KEYSTORE" >"$MOCK_PROOF_DIR/keystore.mode"
	cp "$LEPTOSKIT_ANDROID_KEYSTORE" "$MOCK_PROOF_DIR/keystore.copy"
	case "$LEPTOSKIT_ANDROID_KEYSTORE" in
	"$MOCK_REPO_ROOT"/*) printf 'inside\n' >"$MOCK_PROOF_DIR/keystore.location" ;;
	*) printf 'outside\n' >"$MOCK_PROOF_DIR/keystore.location" ;;
	esac
fi
[ "${1:-}" = build ] || exit 3
build_number=""; previous=""
for arg in "$@"; do
	if [ "$previous" = "--build-number" ]; then build_number="$arg"; fi
	previous="$arg"
done
[ -n "$build_number" ] || exit 4
if [ "${MOCK_LK_SKIP_ARTIFACTS:-0}" = 1 ]; then exit 0; fi
dir="$PWD/.leptoskit/release/android"; mkdir -p "$dir"
version="${MOCK_APP_VERSION:?}"; name="${MOCK_APP_NAME:-verily_kit}"
printf 'synthetic signed AAB %s %s\n' "$version" "$build_number" >"$dir/$name-$version.aab"
exit 0
EOF
cat >"$TMP/mock-bin/keytool" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
record() {
	local arg name
	{
		printf 'BEGIN keytool\n'
		for arg in "$@"; do printf 'ARG %s\n' "$arg"; done
		for name in LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD LEPTOSKIT_ANDROID_KEY_ALIAS \
			LEPTOSKIT_ANDROID_KEYSTORE OP_SERVICE_ACCOUNT_TOKEN; do
			printf 'ENV %s=%s\n' "$name" "${!name-}"
		done
		printf 'END keytool\n'
	} >>"${MOCK_RECORD:?}"
}
record "$@"
fp_display() {
	local s out="" i
	s="$(printf '%s' "$1" | tr 'A-F' 'a-f')"
	for ((i = 0; i < 64; i += 2)); do out+="${s:i:2}:"; done
	printf '%s' "${out%:}" | tr 'a-f' 'A-F'
}
is_list=false; for arg in "$@"; do [ "$arg" = "-list" ] && is_list=true; done
if [ "$is_list" = true ]; then
	if [ "${MOCK_KEYTOOL_LIST_FAIL:-0}" = 1 ]; then
		printf 'RAW_KEYTOOL_LIST_FAILURE %s\n' "${LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD-}" >&2; exit 6
	fi
	printf 'Alias name: %s\n' "${MOCK_KEYSTORE_ALIAS:-verily-upload}"
	printf 'Entry type: %s\n' "${MOCK_KEYSTORE_ENTRY_TYPE:-PrivateKeyEntry}"
	printf 'Certificate fingerprints:\n\t SHA256: %s\n' "$(fp_display "${MOCK_KEYSTORE_FP:?}")"
	if [ "${MOCK_KEYSTORE_MULTIPLE_FP:-0}" = 1 ]; then
		printf '\t SHA256: %s\n' "$(fp_display "${MOCK_KEYSTORE_FP:?}")"
	fi
	exit 0
fi
if [ "${MOCK_KEYTOOL_PRINTCERT_FAIL:-0}" = 1 ]; then printf 'RAW_KEYTOOL_PRINTCERT_FAILURE\n' >&2; exit 7; fi
if [ "${MOCK_KEYTOOL_PRINTCERT_EMPTY:-0}" = 1 ]; then exit 0; fi
printf 'Signer #1:\nCertificate #1:\nCertificate fingerprints:\n'
printf '\t SHA256: %s\n' "$(fp_display "${MOCK_KEYTOOL_PRINTCERT_FP:-${MOCK_KEYSTORE_FP:?}}")"
if [ "${MOCK_KEYTOOL_MULTIPLE_FP:-0}" = 1 ]; then
	printf '\t SHA256: %s\n' "$(fp_display "${MOCK_KEYTOOL_PRINTCERT_FP:-${MOCK_KEYSTORE_FP:?}}")"
fi
if [ "${MOCK_KEYTOOL_MULTIPLE_SIGNERS:-0}" = 1 ]; then
	printf 'Signer #2:\nCertificate #1:\nCertificate fingerprints:\n\t SHA256: %s\n' \
		"$(fp_display "${MOCK_KEYTOOL_PRINTCERT_FP:-${MOCK_KEYSTORE_FP:?}}")"
fi
EOF
cat >"$TMP/mock-bin/jarsigner" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${MOCK_RECORD:?}"
if [ "${MOCK_JARSIGNER_FAIL:-0}" = 1 ]; then printf 'RAW_JARSIGNER_FAILURE\n' >&2; exit 7; fi
if [ "${MOCK_JARSIGNER_UNSIGNED:-0}" = 1 ]; then printf '\njar is unsigned.\n'; exit 0; fi
if [ "${MOCK_JARSIGNER_EMPTY:-0}" = 1 ]; then exit 0; fi
printf '\njar verified.\n'
EOF
cat >"$TMP/mock-bin/bundletool" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${MOCK_RECORD:?}"
case "${1:-}" in
validate)
	if [ "${MOCK_BUNDLETOOL_VALIDATE_FAIL:-0}" = 1 ]; then printf 'RAW_BUNDLETOOL_VALIDATE_FAILURE\n' >&2; exit 8; fi
	;;
dump)
	if [ "${MOCK_BUNDLETOOL_DUMP_FAIL:-0}" = 1 ]; then printf 'RAW_BUNDLETOOL_DUMP_FAILURE\n' >&2; exit 8; fi
	if [ "${MOCK_BUNDLETOOL_EMPTY:-0}" = 1 ]; then exit 0; fi
	printf '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="%s" android:versionCode="%s" android:versionName="%s" />\n' \
		"${MOCK_AAB_PACKAGE:-fun.verily.app}" "${MOCK_AAB_CODE:?}" "${MOCK_AAB_VERSION:?}"
	;;
*) exit 9 ;;
esac
EOF
chmod +x "$TMP/mock-bin/"*

build_repo="$TMP/build-repo"
build_sha="$(make_repo "$build_repo")"
fixture_release_tag "$build_repo" "$build_sha"
BUILD_NUM=42
KEYSTORE_BYTES="synthetic verily archive signing bytes"
printf '%s' "$KEYSTORE_BYTES" >"$TMP/expected-keystore"
KEYSTORE_B64="$(printf '%s' "$KEYSTORE_BYTES" | base64 | tr -d '\r\n')"
KS_PASS="synthetic-keystore-pass-sentinel"
KEY_PASS="synthetic-key-pass-sentinel"
ALIAS="verily-upload"
OP_TOKEN="synthetic-op-token-sentinel"
CERT_FP="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
ALT_FP="ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"

run_build() {
	local label="$1"; shift
	rm -rf "$TMP/runner-$label" "$TMP/proof-$label" "$build_repo/.leptoskit"
	mkdir -p "$TMP/runner-$label" "$TMP/proof-$label"
	: >"$TMP/record-$label"
	(cd "$build_repo" && env PATH="$TMP/mock-bin:$BASE_PATH" \
		RUNNER_TEMP="$TMP/runner-$label" \
		MOCK_RECORD="$TMP/record-$label" MOCK_PROOF_DIR="$TMP/proof-$label" \
		MOCK_REPO_ROOT="$build_repo" MOCK_APP_VERSION="0.1.0" MOCK_APP_NAME="verily_kit" \
		MOCK_KEYSTORE_FP="${MOCK_KEYSTORE_FP-$CERT_FP}" \
		MOCK_KEYTOOL_PRINTCERT_FP="${MOCK_KEYTOOL_PRINTCERT_FP-$CERT_FP}" \
		MOCK_KEYSTORE_ALIAS="${MOCK_KEYSTORE_ALIAS-$ALIAS}" \
		MOCK_KEYSTORE_ENTRY_TYPE="${MOCK_KEYSTORE_ENTRY_TYPE-PrivateKeyEntry}" \
		MOCK_AAB_PACKAGE="${MOCK_AAB_PACKAGE-fun.verily.app}" \
		MOCK_AAB_VERSION="${MOCK_AAB_VERSION-0.1.0}" \
		MOCK_AAB_CODE="${MOCK_AAB_CODE-$BUILD_NUM}" \
		PLAY_KEYSTORE_BASE64="${PLAY_KEYSTORE_BASE64-$KEYSTORE_B64}" \
		PLAY_KEYSTORE_PASSWORD="${PLAY_KEYSTORE_PASSWORD-$KS_PASS}" \
		PLAY_KEY_ALIAS="${PLAY_KEY_ALIAS-$ALIAS}" \
		PLAY_KEY_PASSWORD="${PLAY_KEY_PASSWORD-$KEY_PASS}" \
		OP_SERVICE_ACCOUNT_TOKEN="${OP_SERVICE_ACCOUNT_TOKEN-$OP_TOKEN}" \
		bash "$RELEASE" build-play-aab --sha "$build_sha" --version 0.1.0 --build-number "$BUILD_NUM") \
		>"$TMP/build-$label.out" 2>&1
}
assert_no_secrets() {
	local output
	output="$(cat "$TMP/build-$1.out")"
	local bad
	for bad in "$KS_PASS" "$KEY_PASS" "$OP_TOKEN" "$KEYSTORE_B64" "$CERT_FP" \
		"RAW_LK_FAILURE" "RAW_KEYTOOL_LIST_FAILURE" "RAW_KEYTOOL_PRINTCERT_FAILURE" \
		"RAW_JARSIGNER_FAILURE" "RAW_BUNDLETOOL_VALIDATE_FAILURE" "RAW_BUNDLETOOL_DUMP_FAILURE"; do
		forbid "$output" "$bad" "build output secret/raw leak"
	done
	for bad in "$OP_TOKEN" "$KEYSTORE_B64"; do
		forbid "$(cat "$TMP/record-$1")" "$bad" "record secret leak"
	done
}
assert_cleanup() {
	if compgen -G "$TMP/runner-$1/verily-android-store.*" >/dev/null; then
		fail "private signing workspace was not removed ($1)"
	fi
}

if ! run_build ok; then
	cat "$TMP/build-ok.out" >&2; fail "signed Play AAB build failed"
fi
out="$(cat "$TMP/build-ok.out")"
need "$out" "Built and verified signed play-aab" "Play success summary"
need "$out" "staged verily-0.1.0-build-42-release.aab and SHA256SUMS" "staged artifact summary"
stage="$build_repo/.leptoskit/android-store-artifacts"
files="$(list_regular_files "$stage" | LC_ALL=C sort)"
expected_files="$(printf '%s\n' SHA256SUMS verily-0.1.0-build-42-release.aab | LC_ALL=C sort)"
[[ $files == "$expected_files" ]] || fail "Play staging contract mismatch: $files"
(cd "$stage" && sha256sum --check --strict --status SHA256SUMS) || fail "Play SHA256SUMS failed"
assert_cleanup ok
assert_no_secrets ok
[[ $(cat "$TMP/proof-ok/keystore.mode") == 600 ]] || fail "decoded keystore mode is not 600"
[[ $(cat "$TMP/proof-ok/keystore.location") == outside ]] || fail "decoded keystore inside repository"
cmp -s "$TMP/proof-ok/keystore.copy" "$TMP/expected-keystore" || fail "decoded keystore mismatch"
record="$TMP/record-ok"
grep -Fxq 'ARG build' "$record" || fail "lk build missing"
grep -Fxq 'ARG --release' "$record" || fail "lk release missing"
grep -Fxq 'ARG --platform' "$record" || fail "lk platform missing"
grep -Fxq 'ARG android' "$record" || fail "lk android missing"
grep -Fxq 'ARG --build-number' "$record" || fail "lk build number flag missing"
grep -Fxq 'ARG 42' "$record" || fail "lk build number value missing"
! grep -Fq 'ARG --app-target' "$record" || fail "lk must not receive absent app target"
grep -Fq "ENV PLAY_KEYSTORE_BASE64=" "$record" || fail "play keystore base64 inherited"
grep -Fq "ENV PLAY_KEYSTORE_PASSWORD=" "$record" || fail "play password inherited"
grep -Fq "ENV PLAY_KEY_ALIAS=" "$record" || fail "play alias inherited"
grep -Fq "ENV PLAY_KEY_PASSWORD=" "$record" || fail "play key password inherited"
grep -Fq "ENV OP_SERVICE_ACCOUNT_TOKEN=" "$record" || fail "service token inherited"
grep -Fq "ENV LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD=$KS_PASS" "$record" || fail "lk missing keystore password"
grep -Fq "ENV LEPTOSKIT_ANDROID_KEY_ALIAS=$ALIAS" "$record" || fail "lk missing alias"
grep -Fq "ENV LEPTOSKIT_ANDROID_KEY_PASSWORD=$KEY_PASS" "$record" || fail "lk missing key password"
grep -Fq "ENV LEPTOSKIT_ANDROID_KEYSTORE=$TMP/runner-ok/verily-android-store." "$record" ||
	fail "lk missing private keystore path"
grep -Fxq 'ARG -list' "$record" || fail "keytool list args missing"
grep -Fxq 'ARG -storepass:env' "$record" || fail "keytool must use storepass env"
grep -Fxq 'ARG LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD' "$record" || fail "keytool storepass env name missing"
! grep -Fq -- "-storepass $KS_PASS" "$record" || fail "keytool password leaked in argv"
grep -Fxq 'ARG -printcert' "$record" || fail "keytool printcert missing"
grep -Fxq 'ARG -jarfile' "$record" || fail "keytool jarfile missing"
grep -Fq 'validate --bundle=' "$record" || fail "bundletool validate missing"
grep -Fq 'dump manifest --bundle=' "$record" || fail "bundletool dump missing"
grep -Fq -- '--module=base' "$record" || fail "bundletool module base missing"
grep -Fq -- '-verify ' "$record" || fail "jarsigner verify missing"

expect_build_fail() {
	local label="$1" needle="$2"; shift 2
	local -a assignments=()
	while [ "$#" -gt 0 ]; do assignments+=("$1"); shift; done
	if (
		for assignment in "${assignments[@]}"; do export "${assignment?}"; done
		run_build "$label"
	); then
		fail "build accepted $label"
	fi
	need "$(cat "$TMP/build-$label.out")" "$needle" "build rejection $label"
	[[ ! -e "$build_repo/.leptoskit/android-store-artifacts" ]] || fail "failed build $label left staged artifacts"
	assert_cleanup "$label"
	assert_no_secrets "$label"
}

expect_build_fail missing-field "missing MonoSecret field PLAY_KEY_PASSWORD" PLAY_KEY_PASSWORD=
expect_build_fail debug-alias "debug key" PLAY_KEY_ALIAS=androiddebugkey
expect_build_fail bad-base64 "could not decode PLAY_KEYSTORE_BASE64" PLAY_KEYSTORE_BASE64='***not-base64***'
expect_build_fail wrong-alias "could not verify the signing key alias" MOCK_KEYSTORE_ALIAS=other-alias
expect_build_fail keytool-list-fail "could not read the signing keystore" MOCK_KEYTOOL_LIST_FAIL=1
expect_build_fail keytool-printcert-fail "keytool failed to inspect the signed AAB certificate" MOCK_KEYTOOL_PRINTCERT_FAIL=1
expect_build_fail wrong-cert-fp "certificate fingerprint does not match the selected keystore" MOCK_KEYTOOL_PRINTCERT_FP="$ALT_FP"
expect_build_fail jarsigner-fail "jarsigner failed to verify the signed AAB" MOCK_JARSIGNER_FAIL=1
expect_build_fail jarsigner-unsigned "jarsigner did not verify the AAB signature" MOCK_JARSIGNER_UNSIGNED=1
expect_build_fail bundletool-validate-fail "bundletool validation failed for the signed AAB" MOCK_BUNDLETOOL_VALIDATE_FAIL=1
expect_build_fail bundletool-dump-fail "could not inspect the signed AAB manifest" MOCK_BUNDLETOOL_DUMP_FAIL=1
expect_build_fail wrong-aab-package "AAB package is not fun.verily.app" MOCK_AAB_PACKAGE=com.example.wrong
expect_build_fail wrong-aab-version "AAB versionName is not 0.1.0" MOCK_AAB_VERSION=9.9.9
expect_build_fail wrong-aab-code "AAB versionCode is not 42" MOCK_AAB_CODE=41
expect_build_fail lk-skip-artifacts "lk did not produce the signed AAB" MOCK_LK_SKIP_ARTIFACTS=1
expect_build_fail lk-fail "signed Android release build failed; raw build output suppressed" MOCK_LK_FAIL=1

if (cd "$build_repo" && env PATH="$TMP/mock-bin:$BASE_PATH" RUNNER_TEMP="$TMP/runner-wrong" \
	MOCK_RECORD="$TMP/record-wrong" MOCK_PROOF_DIR="$TMP/proof-wrong" \
	MOCK_REPO_ROOT="$build_repo" MOCK_APP_VERSION="0.1.0" MOCK_APP_NAME="verily_kit" \
	MOCK_KEYSTORE_FP="$CERT_FP" MOCK_KEYTOOL_PRINTCERT_FP="$CERT_FP" \
	MOCK_KEYSTORE_ALIAS="$ALIAS" MOCK_AAB_PACKAGE="fun.verily.app" MOCK_AAB_VERSION="0.1.0" \
	MOCK_AAB_CODE="$BUILD_NUM" PLAY_KEYSTORE_BASE64="$KEYSTORE_B64" \
	PLAY_KEYSTORE_PASSWORD="$KS_PASS" PLAY_KEY_ALIAS="$ALIAS" PLAY_KEY_PASSWORD="$KEY_PASS" \
	bash "$RELEASE" build-play-aab --sha "$OTHER_SHA" --version 0.1.0 --build-number 42) \
	>"$TMP/build-wrong-sha.out" 2>&1; then
	fail "build accepted wrong SHA"
fi
need "$(cat "$TMP/build-wrong-sha.out")" "does not match expected" "build SHA rejection"

if command -v actionlint >/dev/null 2>&1; then
	actionlint -no-color "$WORKFLOW" || fail "actionlint rejected android-store workflow"
fi

echo "Android store signing contract tests passed."
