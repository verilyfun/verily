#!/usr/bin/env bash
# shellcheck disable=SC2016 # single-quoted jq programs and workflow text are literal
# Offline tests for Solana dApp Store routing, the PR gate, declared native
# releases, the submission ledger and the APK release script. GitHub, Cargo,
# lk, the Android tools and the publisher are all mocked; no network, key or
# store is touched. Needs bash 4.4+, git, jq and taplo 0.10.0
# (tool/store/solana/install-taplo.sh); portable to BSD userlands.
# VERILY_SOLANA_STORE_REAL_CARGO=1 also asks the real Cargo about the real
# lockfile, downloading crates from crates.io.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROUTE="$ROOT/tool/store/solana/route.sh"
RELEASE="$ROOT/tool/store/solana/release.sh"
WORKFLOW="$ROOT/.github/workflows/solana-dapp-store.yml"
CI_WORKFLOW="$ROOT/.github/workflows/ci.yml"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/verily-solana-store-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT
TMP="$(cd "$TMP" && pwd)"
FIXTURE="$TMP/repo"
MOCKS="$TMP/bin"
STATE="$TMP/state"
export STATE
checks=0
# The real Cargo's toolchains, before HOME is emptied.
REAL_RUSTUP_HOME="${RUSTUP_HOME:-${HOME:-/nonexistent}/.rustup}"

# Git sees an empty home and no system configuration, so the fixture commits
# with Git's defaults: no signing, no hooks, nothing of the user's.
export HOME="$TMP/home" XDG_CONFIG_HOME="$TMP/home/.config" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL="$TMP/home/.gitconfig"
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CONFIG GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GITHUB_OUTPUT
mkdir -p "$HOME"

fail() {
	echo "FAIL: $*" >&2
	if [ -f "$TMP/out" ]; then cat "$TMP/out" >&2; fi
	exit 1
}
pass() { checks=$((checks + 1)); }
expect_ok() {
	local label="$1"
	shift
	"$@" >"$TMP/out" 2>&1 || fail "$label: expected success"
	pass
}
expect_fail() {
	local label="$1" message="$2"
	shift 2
	if "$@" >"$TMP/out" 2>&1; then fail "$label: expected failure"; fi
	grep -Fq -- "$message" "$TMP/out" || fail "$label: missing [$message]"
	pass
}
has() { grep -Fxq -- "$1" "$TMP/out" || fail "$2: missing line [$1]"; }
mentions() { grep -Fq -- "$1" "$TMP/out" || fail "$2: missing [$1]"; }
lacks() { ! grep -Fq -- "$1" "$TMP/out" || fail "$2: unexpected [$1]"; }
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -c1-64; }

[ "$(taplo --version 2>/dev/null || true)" = "taplo 0.10.0" ] ||
	fail "taplo 0.10.0 must be on PATH (bash tool/store/solana/install-taplo.sh <dir>)"

# ---------------------------------------------------------------------------
# Fixture repository and mocks.
# ---------------------------------------------------------------------------
g() { git -C "$FIXTURE" "$@"; }
put() {
	mkdir -p "$(dirname "$FIXTURE/$1")"
	printf '%s\n' "$2" >"$FIXTURE/$1"
}
# subst <path> <from> <to>: replace every occurrence literally (no sed -i).
subst() {
	local file="$FIXTURE/$1" text
	text="$(cat "$file")"
	[[ $text == *"$2"* ]] || fail "subst: [$2] is not in $1"
	printf '%s\n' "${text//"$2"/"$3"}" >"$file"
}
# pkg <name> <version> [dependency...]: one Cargo.lock entry. GIT_LOCKED names a
# package locked from a git repository instead of crates.io.
pkg() {
	local name="$1" version="$2" dep
	shift 2
	printf '\n[[package]]\nname = "%s"\nversion = "%s"\n' "$name" "$version"
	case "$name" in
	"${GIT_LOCKED:-}") printf 'source = "git+https://example.invalid/%s#0123456789abcdef"\n' "$name" ;;
	axum | cc | dispatch2 | jni | leptoskit_bridge_ffi | objc2 | pulldown | serde)
		printf 'source = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "%s"\n' \
			"$(printf '%s %s' "$name" "$version" | sha256)"
		;;
	esac
	if [ "$#" -gt 0 ]; then
		printf 'dependencies = [\n'
		for dep; do printf ' "%s",\n' "$dep"; done
		printf ']\n'
	fi
}
# version_files <version> <build> [bridge] [axum] [pulldown] [serde]
# The Android library links the bridge (and serde through it) and
# verily_capture. The interface also uses pulldown; only the server uses axum.
# Some locked packages never reach an Android build, which only Cargo knows:
# objc2 under the bridge and dispatch2 under the library are Apple-only (see
# the cargo mock), while jni and the build dependency cc under verily_capture
# are built for it. DISPATCH2, OBJC2, JNI and CC move their versions.
version_files() {
	local v="$1" bridge="${3:-0.5.2}" axum="${4:-0.8.0}" pulldown="${5:-1.0.0}" serde="${6:-1.0.200}"
	local dispatch2="${DISPATCH2:-0.3.1}" objc2="${OBJC2:-0.6.0}" jni="${JNI:-0.21.1}" cc="${CC:-1.2.0}"
	put Cargo.toml "[package]
name = \"verily_kit\"
version = \"$v\"

[workspace]
members = [\"android\", \"verily_app\", \"verily_capture\"]

[workspace.package]
version = \"$v\"
edition = \"2024\"

[workspace.dependencies]
axum = \"$axum\"
dispatch2 = \"=$dispatch2\"
leptoskit_bridge_ffi = \"=$bridge\"

[dependencies]
axum = { workspace = true }"
	{
		printf 'version = 4\n'
		pkg axum "$axum"
		pkg cc "$cc"
		pkg dispatch2 "$dispatch2"
		pkg jni "$jni"
		pkg leptoskit_bridge_ffi "$bridge" objc2 serde
		pkg objc2 "$objc2"
		pkg pulldown "$pulldown"
		pkg serde "$serde"
		pkg verily_app "$v" leptoskit_bridge_ffi pulldown verily_capture
		pkg verily_capture "$v" cc jni leptoskit_bridge_ffi
		pkg verily_kit "$v" axum verily_app
		# shellcheck disable=SC2086 # ANDROID_EXTRA is a list of names
		pkg verily_kit_android 0.1.0 dispatch2 leptoskit_bridge_ffi verily_capture ${ANDROID_EXTRA:-}
		if [ -n "${ANDROID_EXTRA:-}" ]; then pkg "$ANDROID_EXTRA" "$v"; fi
	} >"$FIXTURE/Cargo.lock"
	put android/Cargo.toml '[package]
name = "verily_kit_android"
version = "0.1.0"'
	put verily_capture/Cargo.toml "[package]
name = \"verily_capture\"
version = \"$v\""
	put verily_app/Cargo.toml '[package]
name = "verily_app"
version.workspace = true'
	put leptoskit.toml "[app]
name = \"verily_kit\"
version = \"$v\"
platforms = [\"web\", \"android\"]

[serve]
port = 8184

[native]
package_id = \"fun.verily.app\""
	put build.json "{\"build\": $2}"
}
breaking_note() { # <path>: a changeset giving verily_kit a major bump.
	put "$1" "---
verily_kit: major
---

# ${1#.changeset/} needs a new APK"
}

mkdir -p "$FIXTURE" "$MOCKS" "$STATE"
git -C "$FIXTURE" init -q -b main
version_files 0.1.0 1
mkdir -p "$FIXTURE/tool/store/solana"
cp "$ROOT/tool/store/check_release_version.sh" "$FIXTURE/tool/store/"
cp "$ROOT/tool/release_source.sh" "$FIXTURE/tool/"
put tool/store/check_signing_readiness.sh 'printf "%s\n" "$1" >"$STATE/ready.log"
[ ! -f "$STATE/not-ready" ]'
put verily_capture/src/lib.rs '// plugin'
put verily_app/src/home.rs '// screen'
put .changeset/old.md '---
verily_kit: patch
---

# An earlier change'
breaking_note .changeset/old-major.md
# The tool pins the APK's build reads, as install-tools.sh and the workflow
# spell them.
put tool/store/android/install-tools.sh '#!/usr/bin/env bash
LEPTOSKIT_VERSION=0.5.2
MONOSECRET_VERSION=0.5.5
BINARYEN_VERSION=132
ANDROID_BUILD_TOOLS_VERSION=36.0.0
ANDROID_NDK_VERSION=27.1.12297006
ANDROID_PACKAGES=(
	"platforms;android-36"
	"ndk;${ANDROID_NDK_VERSION}"
)
echo "installing"'
put .github/workflows/solana-dapp-store.yml 'name: solana-dapp-store
jobs:
  plan:
    runs-on: ubuntu-24.04
  build-apk:
    runs-on: ubuntu-24.04
    steps:
      - uses: dtolnay/rust-toolchain@df2a88e9fe4098bad09cb42c3dec7187f15861fc # pinned
        with:
          toolchain: nightly-2026-10-21
          targets: wasm32-unknown-unknown,aarch64-linux-android
      - run: bash tool/store/android/install-tools.sh
  submit:
    runs-on: ubuntu-24.04
    steps:
      - run: echo submit'
put .gitignore '.leptoskit/
tool/store/solana/listing.json'
g add -A
g commit -qm shipped
SHIPPED="$(g rev-parse HEAD)"

# scenario <name>: a branch from the shipped commit.
scenario() {
	g checkout -q -B "$1" "$SHIPPED"
}
commit() {
	g add -A
	g commit -qm "$1"
	g rev-parse HEAD
}
# change <name> <route> <commands...>: a release with those changes, routed so.
CASES=()
declare -A SHA
change() {
	local name="$1" route="$2" sha
	shift 2
	scenario "$name"
	version_files 0.2.0 2
	"$@"
	sha="$(commit "$name")"
	CASES+=("$name:$route:$sha")
	SHA[$name]="$sha"
}
edit() { printf '%s\n' "$2" >>"$FIXTURE/$1"; }
# Changes that never reach the APK, beside one that can't be placed, and
# workspace crates outside and inside the Android library's closure.
outside_the_app() {
	put verily_backend/src/jobs.rs '// server'
	put ios/App.swift '// ios'
	put android/app/src/androidTest/java/Test.kt '// test only'
	put verily_capture/apple/Camera.swift '// ios plugin'
	put verily_capture/README.md 'notes'
	# Generic edits to the build's tool files leave its pins alone.
	edit tool/store/android/install-tools.sh 'echo "release tooling"'
	edit .github/workflows/solana-dapp-store.yml '      - run: echo "another submit step"'
	put .github/workflows/release.yml '"ndk;28.0.13004108" is the Play release'"'"'s own pin'
	put brand/verily-mark.svg '<svg/>'
	# What monochange is told, and what it writes for a release.
	put monochange.toml '[package.verily_kit]'
	put .monochange/releases/0123456789abcdef/release.json '{}'
	put CHANGELOG.md '# Changelog'
	subst leptoskit.toml 'port = 8184' 'port = 9000'
}
unplaceable() {
	put verily_capture/android/Camera.kt 'class Camera'
	put newdir/notes.txt 'who knows'
}
crate() { # <name>
	put "$1/Cargo.toml" "[package]
name = \"$1\"
version = \"0.2.0\""
	put "$1/src/lib.rs" '// a new crate'
}
linked_crate() {
	ANDROID_EXTRA=verily_widgets version_files 0.2.0 2
	crate verily_widgets
}

change release skip true
change native native put verily_capture/android/Camera.kt 'class Camera'
change guest guest put verily_app/src/home.rs '// another screen'
change unrelated skip outside_the_app
change unknown unknown unplaceable
change host_lock native version_files 0.2.0 2 0.5.3
change transitive-lock native version_files 0.2.0 2 0.5.2 0.8.0 1.0.0 1.0.201
change server_lock skip version_files 0.2.0 2 0.5.2 0.8.1
change guest-lock guest version_files 0.2.0 2 0.5.2 0.8.0 1.1.0
change native_config native edit leptoskit.toml 'plugins = ["camera"]'
change guest-config guest edit leptoskit.toml '[l10n]
dir = "verily_app/l10n"'
change unknown-config unknown edit leptoskit.toml '[publish.play]
track = "internal"'
change profile native edit Cargo.toml '[profile.release]
lto = "thin"'
change edition native subst Cargo.toml 'edition = "2024"' 'edition = "2021"'
change members skip subst Cargo.toml '"verily_capture"]' '"verily_capture", "verily_site"]'
change plugin-manifest native edit verily_capture/Cargo.toml '[package.metadata.leptoskit.runtime]
android-permissions = ["android.permission.CAMERA"]'
change guest-manifest guest edit verily_app/Cargo.toml '[features]
android = []'
change build-script native put verily_capture/build.rs 'fn main() {}'
change android-asset native put android/app/src/main/assets/notes.md 'shipped in the APK'
change app-icon native put brand/verily-app-icon.png 'icon'
change font native put assets/fonts/Body.ttf 'font'
change stylesheet guest put assets/app.css 'body {}'
change unknown-asset unknown put assets/hero.png 'image'
change toolchain native put rust-toolchain.toml '[toolchain]
channel = "nightly"'
change server-crate skip crate verily_jobs
change native-crate native linked_crate
# The build's effective pins: the NDK, SDK packages, lk, the build job's
# runner and Rust toolchain. The secret tools and other jobs aren't the APK.
change ndk-pin native subst tool/store/android/install-tools.sh 27.1.12297006 28.0.13004108
change sdk-package native subst tool/store/android/install-tools.sh '"platforms;android-36"' '"platforms;android-37"'
change lk-pin native subst tool/store/android/install-tools.sh LEPTOSKIT_VERSION=0.5.2 LEPTOSKIT_VERSION=0.5.3
change wasm-opt-pin guest subst tool/store/android/install-tools.sh BINARYEN_VERSION=132 BINARYEN_VERSION=133
change secret-tool-pin skip subst tool/store/android/install-tools.sh MONOSECRET_VERSION=0.5.5 MONOSECRET_VERSION=0.5.6
change build-toolchain native subst .github/workflows/solana-dapp-store.yml nightly-2026-10-21 nightly-2026-11-01
change build-runner native subst .github/workflows/solana-dapp-store.yml '  build-apk:
    runs-on: ubuntu-24.04' '  build-apk:
    runs-on: ubuntu-26.04'
change submit-runner skip subst .github/workflows/solana-dapp-store.yml '  submit:
    runs-on: ubuntu-24.04' '  submit:
    runs-on: ubuntu-26.04'
# Locked packages Cargo does or doesn't build for the APK. The lockfile
# closure holds them all; r5 called every one native.
bump() { # <NAME=version>...: the release, with those locked versions.
	local assignment
	for assignment; do export "${assignment?}"; done
	version_files 0.2.0 2
	for assignment; do unset "${assignment%%=*}"; done
}
change apple-lock skip bump DISPATCH2=0.3.0
change apple-shared-lock guest bump OBJC2=0.6.1
change apple-pin skip subst Cargo.toml 'dispatch2 = "=0.3.1"' 'dispatch2 = "0.3.1"'
change android-lock native bump JNI=0.21.2
change build-lock native bump CC=1.2.1
change mixed-lock native bump DISPATCH2=0.3.0 OBJC2=0.6.1 JNI=0.21.2

# The repository's own Cargo configuration and toolchain file, beside a
# lockfile change Cargo is asked about.
scenario cargo-config
bump JNI=0.21.2
put .cargo/config.toml '[build]
rustc-wrapper = "/bin/false"'
put rust-toolchain.toml '[toolchain]
path = "/bin"'
CARGO_CONFIG="$(commit cargo-config)"
# Sources Cargo would fetch from outside crates.io before reading the lockfile.
scenario git-locked
GIT_LOCKED=jni bump JNI=0.21.2
GIT_LOCKED_SHA="$(commit git-locked)"
scenario git-manifest
bump JNI=0.21.2
put verily_capture/Cargo.toml '[package]
name = "verily_capture"
version = "0.2.0"

[dependencies]
jni = { git = "https://example.invalid/jni" }'
GIT_MANIFEST="$(commit git-manifest)"
scenario patched
bump JNI=0.21.2
edit Cargo.toml '
[patch."https://example.invalid/index"]
jni = { path = "vendor/jni" }'
PATCHED="$(commit patched)"

scenario bad-toml
version_files 0.2.0 2
put verily_capture/Cargo.toml '[package'
BAD_TOML="$(commit bad-toml)"
scenario no-android
version_files 0.2.0 2
subst Cargo.lock 'name = "verily_kit_android"' 'name = "verily_kit_phone"'
NO_ANDROID="$(commit no-android)"
NATIVE="${SHA[native]}" GUEST="${SHA[guest]}" UNRELATED="${SHA[unrelated]}" UNKNOWN="${SHA[unknown]}"
HOST_LOCK="${SHA[host_lock]}" SERVER_LOCK="${SHA[server_lock]}" NATIVE_CONFIG="${SHA[native_config]}"

# Releases whose native change is or isn't declared in the history since the
# shipped APK.
scenario declared
version_files 0.2.0 2
put verily_capture/android/Camera.kt 'class Camera'
breaking_note .changeset/new-camera.md
DECLARED="$(commit declared)"
g tag v0.2.0
scenario stale-build
version_files 0.2.0 1
put android/app/build.gradle.kts '// host'
breaking_note .changeset/host.md
STALE_BUILD="$(commit stale-build)"
# The pull request declared it; the release consumed the changeset.
scenario consumed
put verily_capture/android/Camera.kt 'class Camera'
breaking_note .changeset/new-camera.md
commit "native change" >/dev/null
version_files 0.2.0 2
g rm -q .changeset/new-camera.md
CONSUMED="$(commit "release 0.2.0")"
# A major note from an unrelated pull request doesn't declare another's change.
scenario unrelated-note
put verily_capture/android/Camera.kt 'class Camera'
commit "undeclared native change" >/dev/null
breaking_note .changeset/something-else.md
put docs/other.md 'another change'
commit "an unrelated breaking note" >/dev/null
version_files 0.2.0 2
UNRELATED_NOTE="$(commit "release 0.2.0")"
scenario edited-note
version_files 0.2.0 2
put verily_capture/android/Camera.kt 'class Camera'
subst .changeset/old.md 'verily_kit: patch' 'verily_kit: major'
EDITED_NOTE="$(commit edited-note)"
scenario copied-note
version_files 0.2.0 2
put verily_capture/android/Camera.kt 'class Camera'
cp "$FIXTURE/.changeset/old-major.md" "$FIXTURE/.changeset/copy.md"
COPIED_NOTE="$(commit copied-note)"
scenario compatible
version_files 0.1.1 2
put verily_capture/android/Camera.kt 'class Camera'
breaking_note .changeset/new-camera.md
COMPATIBLE="$(commit compatible)"
g checkout -q declared

cat >"$MOCKS/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$STATE/gh.log"
[ ! -f "$STATE/gh-down" ] || exit 1
url="${!#}"
case "$url" in
*/releases/tags/*) cat "$STATE/release.json" ;;
*/workflows/solana-dapp-store.yml/runs*) if [ -f "$STATE/runs.json" ]; then cat "$STATE/runs.json"; else echo '[{"total_count":0,"workflow_runs":[]}]'; fi ;;
*/actions/runs/*/jobs*) id="${url#*/actions/runs/}"; cat "$STATE/jobs-${id%%/*}.json" ;;
*) exit 1 ;;
esac
EOF
chmod +x "$MOCKS/gh"
# cargo tree for the Android library: its lockfile closure without the
# packages in not-android, which a target leaves out. It runs under env -i,
# so it finds the test's state beside itself, records how it was run, and
# checks it was given the one command route.sh may run.
printf '%s\n' dispatch2 objc2 >"$TMP/not-android"
cat >"$MOCKS/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
tmp="${0%/bin/cargo}"
state="$tmp/state"
{
	printf 'args=%s\n' "$*"
	printf 'cwd=%s\n' "$PWD"
	printf 'env=%s\n' "$(env | sed 's/=.*//' | sort | paste -sd' ' -)"
	printf 'home=%s\n' "$HOME"
	printf 'cargo_home=%s\n' "$CARGO_HOME"
	printf 'cargo_home_files=%s\n' "$(ls -A "$CARGO_HOME" | paste -sd' ' -)"
	printf 'cargo_config=%s\n' "$(paste -sd' ' - <"$CARGO_HOME/config.toml")"
	printf 'git_protocols=%s\n' "${GIT_ALLOW_PROTOCOL:-}"
	printf 'filled=%s\n' "$(find . -type f -size +0 | sort | paste -sd' ' -)"
	printf 'hidden=%s\n' "$(find . -name .cargo -o -name 'rust-toolchain*' | paste -sd' ' -)"
	printf 'placeholders=%s\n' "$(find . -type f -size 0 | sort | paste -sd' ' -)"
} >>"$state/cargo.log"
want='tree --locked --quiet --color never --target aarch64-linux-android --package verily_kit_android --edges normal,build --prefix none --format {p}'
[ "$*" = "$want" ] || { echo "unexpected cargo arguments: $*" >&2; exit 2; }
[ ! -f "$state/cargo-down" ] || { echo 'error: failed to download from crates.io' >&2; exit 101; }
if [ -f "$state/cargo-outside" ]; then echo 'verily_kit_android v0.1.0 (/elsewhere/android)'; exit 0; fi
if [ -f "$state/cargo-garbage" ]; then echo 'warning: not a package'; exit 0; fi
taplo get -o json <Cargo.lock | jq -r --rawfile skip "$tmp/not-android" --arg root "$PWD" '
	($skip | split("\n") | map(select(length > 0))) as $skip
	| [.package[] | . + {key: "\(.name) \(.version) \(.source // "")"}] as $packages
	| (reduce $packages[] as $p ({}; .[$p.name] += [$p])) as $by
	| def pick: split(" ") as [$name, $version] | [$by[$name][] | select($version == null or .version == $version)][0];
	  def line: "\(.name) v\(.version)\(if .source == null then " (\($root)/\(.name))" else "" end)";
	  {seen: {}, out: [], queue: [$by.verily_kit_android[0]]}
	| until(.queue | length == 0;
		.queue[0] as $p | .queue |= .[1:]
		| if .seen[$p.key] or any($skip[]; . == $p.name) then .
		  else .seen[$p.key] = true | .out += [$p] | .queue += [($p.dependencies // [])[] | pick] end)
	| (.out[] | line + (if .name | test("[-_](macro|macros|derive)$") then " (proc-macro)" else "" end)),
	  (.out[0] | line + " (*)")'
EOF
chmod +x "$MOCKS/cargo"
export PATH="$MOCKS:$PATH" GITHUB_REPOSITORY=verilyfun/verily

MINT=AppMint111111111111111111111111111111111111
# The publisher keypair's last 32 bytes are the SPL Token program's address,
# a known base58 vector.
TOKEN_BYTES='[6,221,246,225,215,101,161,147,217,203,225,70,206,235,121,172,28,180,133,237,95,91,55,145,58,140,245,133,126,255,0,169]'
PUBLISHER=TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA
PUBLISHER_KEYPAIR="$(jq -cn --argjson pub "$TOKEN_BYTES" '[range(32) | 7] + $pub')"
CERT="$(printf 'c%.0s' {1..64})"
listing() { # [jq filter]
	jq -n --arg sha "$SHIPPED" --arg cert "$CERT" --arg mint "$MINT" --arg publisher "$PUBLISHER" \
		'{enabled: true, package: "fun.verily.app", shipped_sha: $sha, certificate_sha256: $cert,
		  app_mint: $mint, publisher: $publisher, ledger_from_run: 1, reconciled: []}' |
		jq "${1:-.}" >"$FIXTURE/tool/store/solana/listing.json"
}
reset_state() {
	unset GITHUB_RUN_ID GITHUB_RUN_NUMBER GITHUB_RUN_ATTEMPT
	rm -rf "$STATE"
	mkdir -p "$STATE"
	printf '{"tag_name":"v0.2.0","draft":false,"prerelease":false,"published_at":"2026-12-01T00:00:00Z"}' >"$STATE/release.json"
	listing
}
# run <number> <sha> [attempts] [status] [conclusion]: a publication run for
# that commit. Every attempt has its plan job.
run() {
	local runs="$STATE/runs.json"
	[ -f "$runs" ] || echo '[{"total_count":0,"workflow_runs":[]}]' >"$runs"
	jq --argjson id "$1" --arg title "solana-dapp-store $2" --argjson attempts "${3:-1}" \
		--arg status "${4:-completed}" --arg conclusion "${5:-success}" '
		.[0].workflow_runs += [{id: $id, run_number: $id, run_attempt: $attempts, status: $status,
			conclusion: (if $status == "completed" then $conclusion else null end),
			event: "workflow_run", display_title: $title}]
		| .[0].total_count = (.[0].workflow_runs | length)' "$runs" >"$runs.new"
	mv "$runs.new" "$runs"
	jq -n --argjson attempts "${3:-1}" '[{total_count: $attempts, jobs: [range(1; $attempts + 1)
		| {name: "Plan the dApp Store release", run_attempt: ., status: "completed", conclusion: "success", steps: []}]}]' \
		>"$STATE/jobs-$1.json"
}
current_run() { # <number> [attempt] [commit shown by GitHub]
	export GITHUB_RUN_ID="$1" GITHUB_RUN_NUMBER="$1" GITHUB_RUN_ATTEMPT="${2:-1}"
	run "$1" "${3:-$DECLARED}" "$GITHUB_RUN_ATTEMPT" in_progress
}
# attempt <run> <attempt> <status> <conclusion> [started_at]: that attempt's
# submit job, its submit step in that state (JSON values).
attempt() {
	local jobs="$STATE/jobs-$1.json"
	jq --argjson attempt "$2" --argjson status "$3" --argjson conclusion "$4" --argjson started "${5:-null}" '
		.[0].jobs += [{name: "Submit release to Solana dApp Store", run_attempt: $attempt,
			status: (if $status == "completed" then "completed" else "in_progress" end),
			conclusion: (if $status != "completed" then null
			             elif $conclusion == "success" or $conclusion == "skipped" then "success" else "failure" end),
			steps: [
				{name: "Check the submission ledger", status: "completed", conclusion: "success", started_at: "2026-12-01T00:00:00Z"},
				{name: "Submit to Solana dApp Store", status: $status, conclusion: $conclusion, started_at: $started}]}]
		| .[0].total_count = (.[0].jobs | length)' "$jobs" >"$jobs.new"
	mv "$jobs.new" "$jobs"
}
STARTED='"2026-12-01T00:01:00Z"'
route() { # <origin-main> <args...>
	g update-ref refs/remotes/origin/main "$1"
	shift
	VERILY_ROOT="$FIXTURE" GITHUB_OUTPUT='' bash "$ROUTE" "$@"
}
plan() { route "$1" plan --candidate "$1" "${@:2}"; }

# ---------------------------------------------------------------------------
# Routing.
# ---------------------------------------------------------------------------
reset_state
for case in "${CASES[@]}"; do
	IFS=: read -r name want sha <<<"$case"
	expect_ok "classify $name" route "$sha" classify --base "$SHIPPED" --head "$sha"
	has "route=$want" "classify $name"
done
expect_ok "classify host lock paths" route "$HOST_LOCK" classify --base "$SHIPPED" --head "$HOST_LOCK"
has $'native\tCargo.lock' "a locked host crate"
has $'native\tCargo.toml' "a host crate's workspace pin"
expect_ok "classify server lock paths" route "$SERVER_LOCK" classify --base "$SHIPPED" --head "$SERVER_LOCK"
has $'unrelated\tCargo.lock' "a server-only lock change"
expect_ok "classify unrelated paths" route "$UNRELATED" classify --base "$SHIPPED" --head "$UNRELATED"
has $'unrelated\ttool/store/android/install-tools.sh' "a generic edit to the build's tool installer"
has $'unrelated\t.github/workflows/solana-dapp-store.yml' "a generic edit to the dApp Store workflow"
has $'unrelated\t.github/workflows/release.yml' "the Play release's own NDK pin"
has $'unrelated\tverily_capture/apple/Camera.swift' "a plugin's iOS half"
for path in monochange.toml .monochange/releases/0123456789abcdef/release.json CHANGELOG.md; do
	has "unrelated"$'\t'"$path" "monochange's $path"
done
expect_ok "classify an NDK pin" route "${SHA[ndk-pin]}" classify --base "$SHIPPED" --head "${SHA[ndk-pin]}"
has $'native\ttool/store/android/install-tools.sh' "the NDK the APK is built with"
expect_ok "classify a release bump" route "${SHA[release]}" classify --base "$SHIPPED" --head "${SHA[release]}"
for path in Cargo.toml Cargo.lock leptoskit.toml build.json verily_capture/Cargo.toml; do
	has "unrelated"$'\t'"$path" "version metadata in $path"
done
expect_fail "malformed TOML fails closed" "is not valid TOML" route "$BAD_TOML" classify --base "$SHIPPED" --head "$BAD_TOML"
expect_fail "a lock without the Android library fails closed" "does not resolve 'verily_kit_android'" \
	route "$NO_ANDROID" classify --base "$SHIPPED" --head "$NO_ANDROID"
VERILY_TAPLO=false expect_fail "another taplo is refused" "taplo 0.10.0 is required" \
	route "$SHIPPED" classify --base "$SHIPPED" --head "$SHIPPED"

# ---------------------------------------------------------------------------
# What Cargo builds for the APK decides lockfile and workspace pin changes.
# ---------------------------------------------------------------------------
cargo_calls() { if [ -f "$STATE/cargo.log" ]; then grep -c '^args=' "$STATE/cargo.log"; else echo 0; fi; }
classified() { # <name>: classify that change from the shipped commit.
	expect_ok "classify $1" route "${SHA[$1]}" classify --base "$SHIPPED" --head "${SHA[$1]}"
}
reset_state
for name in release server_lock guest-lock stylesheet; do classified "$name"; done
[ "$(cargo_calls)" -eq 0 ] || fail "changes outside the library's lockfile closure must not ask Cargo"
classified apple-lock
has $'unrelated\tCargo.lock' "an Apple-only lock change"
has $'unrelated\tCargo.toml' "an Apple-only workspace pin beside it"
[ "$(cargo_calls)" -eq 2 ] || fail "Cargo reads each commit once"
classified apple-pin
has $'unrelated\tCargo.toml' "an Apple-only workspace pin alone"
classified apple-shared-lock
has $'guest\tCargo.lock' "an Apple-only package the interface's closure also holds"
classified android-lock
has $'native\tCargo.lock' "a locked Android dependency"
classified build-lock
has $'native\tCargo.lock' "a locked build dependency"
classified mixed-lock
has $'native\tCargo.lock' "Apple-only and Android lock changes together"
has $'unrelated\tCargo.toml' "the Apple-only pin in a mixed change"

# Cargo reads a copy of the commit, never the checkout, with none of this
# environment's secrets or Cargo settings and none of the repository's.
reset_state
GH_TOKEN=leak-gh GITHUB_TOKEN=leak-github OP_SERVICE_ACCOUNT_TOKEN=leak-op CARGO_REGISTRY_TOKEN=leak-cargo \
	RUSTFLAGS='--cfg leak' RUSTC_WRAPPER=/bin/false CARGO_HOME="$HOME/.cargo" \
	expect_ok "classify beside the repository's Cargo configuration" \
	route "$CARGO_CONFIG" classify --base "$SHIPPED" --head "$CARGO_CONFIG"
has $'native\t.cargo/config.toml' "the repository's Cargo configuration is native"
log="$(cat "$STATE/cargo.log")"
for leak in GH_TOKEN GITHUB_TOKEN OP_SERVICE_ACCOUNT_TOKEN CARGO_REGISTRY_TOKEN RUSTFLAGS RUSTC_WRAPPER GITHUB_REPOSITORY STATE; do
	if grep '^env=' <<<"$log" | grep -qw -- "$leak"; then fail "Cargo must not see $leak"; fi
done
grep '^env=' <<<"$log" | grep -qw GIT_ALLOW_PROTOCOL || fail "Cargo's git must be told to fetch nothing"
grep -q '^git_protocols=none$' <<<"$log" || fail "git may use no protocol"
if grep -E '^(cwd|home|cargo_home)=' <<<"$log" | grep -Fq -- "$FIXTURE"; then fail "Cargo must not run in the checkout"; fi
if grep -Fxq -e "home=$HOME" -e "cargo_home=$HOME/.cargo" <<<"$log"; then fail "Cargo must not use this HOME or CARGO_HOME"; fi
grep -q '^cargo_home_files=config.toml$' <<<"$log" || fail "CARGO_HOME must start empty but for route.sh's configuration"
grep -q '^cargo_config=\[net\] git-fetch-with-cli = true' <<<"$log" || fail "Cargo must fetch git only through the disabled git"
grep -q '^hidden=$' <<<"$log" || fail "Cargo must not see a .cargo directory or toolchain file"
grep '^filled=' <<<"$log" | sort -u | grep -qx 'filled=./Cargo.lock ./Cargo.toml ./android/Cargo.toml ./verily_app/Cargo.toml ./verily_capture/Cargo.toml' ||
	fail "Cargo may read only the manifests and the lockfile"
for path in verily_capture/src/lib.rs leptoskit.toml .github/workflows/solana-dapp-store.yml; do
	grep '^placeholders=' <<<"$log" | grep -Fq " ./$path" || fail "$path must be an empty file in Cargo's copy"
done

# Anything Cargo can't answer from crates.io and the repository alone fails
# closed, and the others never start Cargo.
reset_state
expect_fail "a git-locked package fails closed" "without fetching from outside crates.io: Cargo.lock locks \"jni\" from" \
	route "$GIT_LOCKED_SHA" classify --base "$SHIPPED" --head "$GIT_LOCKED_SHA"
expect_fail "a git dependency fails closed" "verily_capture/Cargo.toml fetches \"jni\" from a git repository" \
	route "$GIT_MANIFEST" classify --base "$SHIPPED" --head "$GIT_MANIFEST"
expect_fail "a patch for another source fails closed" "Cargo.toml patches \"https://example.invalid/index\"" \
	route "$PATCHED" classify --base "$SHIPPED" --head "$PATCHED"
[ "$(cargo_calls)" -eq 0 ] || fail "a source outside crates.io must not reach Cargo"
VERILY_CARGO="$TMP/no-cargo" expect_fail "no cargo fails closed" "cargo is required" \
	route "${SHA[apple-lock]}" classify --base "$SHIPPED" --head "${SHA[apple-lock]}"
touch "$STATE/cargo-down"
expect_fail "Cargo can't resolve" "Cargo could not resolve what the Android app builds" \
	route "${SHA[apple-lock]}" classify --base "$SHIPPED" --head "${SHA[apple-lock]}"
expect_fail "an unresolvable lock fails the gate" "Cargo could not resolve" \
	route "$SHIPPED" pr-gate --base "$SHIPPED" --head "${SHA[apple-lock]}"
lacks "No native Android changes." "unresolvable gate"
rm "$STATE/cargo-down"
touch "$STATE/cargo-outside"
expect_fail "a package from outside the copy fails closed" "neither crates.io nor the repository" \
	route "${SHA[apple-lock]}" classify --base "$SHIPPED" --head "${SHA[apple-lock]}"
rm "$STATE/cargo-outside"
touch "$STATE/cargo-garbage"
expect_fail "output that isn't a package fails closed" "not a package" \
	route "${SHA[apple-lock]}" classify --base "$SHIPPED" --head "${SHA[apple-lock]}"
rm "$STATE/cargo-garbage"
mkdir -p "$TMP/cargo-project/.cargo"
TMPDIR="$TMP/cargo-project" expect_fail "a Cargo project around the copy fails closed" "Cargo would read" \
	route "${SHA[apple-lock]}" classify --base "$SHIPPED" --head "${SHA[apple-lock]}"

listing '.enabled = false | .shipped_sha = ""'
expect_ok "disabled listing" plan "$DECLARED"
has publish=false "disabled listing"
has route=disabled "disabled listing"
[ ! -f "$STATE/gh.log" ] || fail "disabled listing must not call GitHub"
expect_ok "checked-in listing is disabled" jq -e '
	.enabled == false and .package == "fun.verily.app" and .ledger_from_run == 1 and .reconciled == []' \
	"$ROOT/tool/store/solana/listing.json"

# ---------------------------------------------------------------------------
# Planning.
# ---------------------------------------------------------------------------
reset_state
current_run 1
expect_ok "declared native release publishes" plan "$DECLARED" --tag-hint v0.2.0
for line in publish=true route=native "sha=$DECLARED" version=0.2.0 build_number=2 "baseline=$SHIPPED" \
	package=fun.verily.app "certificate_sha256=$CERT" "app_mint=$MINT" "publisher=$PUBLISHER"; do
	has "$line" "declared native release"
done
expect_ok "dry run never publishes" plan "$DECLARED" --dry-run
has publish=false "dry run"
[ "$(grep -c releases/tags "$STATE/gh.log")" -eq 1 ] || fail "dry run must not query the release"
expect_ok "guest-only release" plan "$GUEST"
has publish=false "guest-only release"
has route=guest "guest-only release"
mentions "have not reached dApp Store users" "guest-only release says it was not delivered"
mentions "CodePush strict tracks exclude stores" "guest-only release names the gap"
expect_ok "unrelated release" plan "$UNRELATED"
has route=skip "unrelated release"
expect_ok "server-only lock release" plan "$SERVER_LOCK"
has route=skip "server-only lock release"
expect_fail "unknown path fails closed" "cannot place: newdir/notes.txt" plan "$UNKNOWN"
lacks publish=true "unknown path"
expect_ok "Apple-only lock release" plan "${SHA[apple-lock]}"
has route=skip "Apple-only lock release"
lacks publish=true "Apple-only lock release"

# A native change the pull request gate rejects must not publish either.
reset_state
expect_fail "undeclared native never publishes" "without adding a changeset that gives verily_kit a major bump" \
	plan "$NATIVE" --tag-hint v0.2.0
lacks publish=true "undeclared native"
expect_fail "undeclared native fails a dry run too" "without adding a changeset" plan "$NATIVE" --dry-run
expect_fail "an undeclared native lock bump" "without adding a changeset" plan "$HOST_LOCK" --dry-run
expect_fail "an undeclared native pin" "without adding a changeset" plan "${SHA[ndk-pin]}" --dry-run
expect_fail "an undeclared Android lock change" "without adding a changeset" plan "${SHA[android-lock]}" --dry-run
expect_fail "an undeclared build dependency change" "without adding a changeset" plan "${SHA[build-lock]}" --dry-run
expect_ok "a declaration the release consumed" plan "$CONSUMED" --dry-run
has route=native "consumed declaration"
has publish=false "consumed declaration dry run"
expect_fail "an unrelated major note doesn't declare it" "without adding a changeset" plan "$UNRELATED_NOTE" --dry-run
expect_fail "an edited old note doesn't declare it" "without adding a changeset" plan "$EDITED_NOTE" --dry-run
expect_fail "a copied old note doesn't declare it" "without adding a changeset" plan "$COPIED_NOTE" --dry-run
mentions "repeats a changeset from before" "copied old note"
expect_fail "a compatible version doesn't release the break" "keeps compatibility with the shipped 0.1.0" \
	plan "$COMPATIBLE" --dry-run

reset_state
expect_fail "stale build number" "does not exceed the shipped build" plan "$STALE_BUILD"
expect_ok "release run for another tag" plan "$DECLARED" --tag-hint v9.9.9
has route=skip "release run for another tag"
listing ".shipped_sha = \"$DECLARED\""
expect_ok "already shipped" plan "$DECLARED"
has publish=false "already shipped"
listing ".shipped_sha = \"$GUEST\""
expect_fail "unrelated history" "not on origin/main" plan "$DECLARED"
listing '.app_mint = "nope"'
expect_fail "bad mint" "app_mint must be a base58 address" plan "$DECLARED"
listing '.package = "fun.verily.other"'
expect_fail "another package" "not the listed fun.verily.other" plan "$DECLARED"
for filter in '.reviewed = []' '.enabled = "false"' '.package = "Fun.Verily"' '.ledger_from_run = 0' \
	'del(.ledger_from_run)' ".reconciled = [\"$NATIVE\"]" '.reconciled = [{sha: "x", run_id: 1, run_attempt: 1}]' \
	".reconciled = [{sha: \"$NATIVE\", run_id: 1}]" ".reconciled = [{sha: \"$NATIVE\", run_id: 1, run_attempt: 1, note: 1}]"; do
	listing "$filter"
	expect_fail "malformed listing: $filter" "listing configuration is malformed" plan "$DECLARED"
done

reset_state
printf '{"tag_name":"v0.2.0","draft":true,"prerelease":false,"published_at":""}' >"$STATE/release.json"
expect_fail "draft release" "must be published" plan "$DECLARED"
reset_state
touch "$STATE/gh-down"
expect_fail "GitHub unavailable" "could not query the published release" plan "$DECLARED"
reset_state
current_run 1
touch "$STATE/not-ready"
expect_fail "signing readiness" "signing readiness did not succeed" plan "$DECLARED"

# ---------------------------------------------------------------------------
# Final authorization and the submission ledger.
# ---------------------------------------------------------------------------
authorize() { # <candidate> [<flag> <value>...]: the planned values, with overrides.
	local candidate="$1"
	shift
	local -A want=([--version]=0.2.0 [--build-number]=2 [--baseline]="$SHIPPED" [--package]=fun.verily.app
		[--certificate]="$CERT" [--mint]="$MINT" [--publisher]="$PUBLISHER")
	while [ "$#" -gt 0 ]; do
		want[$1]="$2"
		shift 2
	done
	local args=(authorize --candidate "$candidate") flag
	for flag in "${!want[@]}"; do args+=("$flag" "${want[$flag]}"); done
	route "$candidate" "${args[@]}"
}
ledger() { authorize "$DECLARED"; }
proceeds() { # <label> <true|false>
	expect_ok "$1" ledger
	has "proceed=$2" "$1"
}
reset_state
export GITHUB_RUN_ID=2 GITHUB_RUN_NUMBER=2 GITHUB_RUN_ATTEMPT=2
expect_fail "empty history" "current run" ledger
lacks proceed=true "empty history"
run 1 "$DECLARED"
expect_fail "only an earlier plan is visible" "current run" ledger
expect_fail "a stale snapshot cannot plan a release" "current run" plan "$DECLARED"
lacks publish=true "stale snapshot"
expect_ok "dry run needs no ledger" plan "$DECLARED" --dry-run
has publish=false "dry run with stale history"
current_run 2 2
proceeds "the active rerun and earlier plans are visible" true
GITHUB_RUN_ID=1 expect_fail "wrong run id" "current run" ledger
GITHUB_RUN_NUMBER=1 expect_fail "wrong run number" "current run" ledger
GITHUB_RUN_ATTEMPT=3 expect_fail "stale attempt" "current run" ledger
GITHUB_RUN_ATTEMPT='' expect_fail "missing attempt" "current run" ledger
listing '.ledger_from_run = 3'
expect_fail "floor beyond this run" "ledger_from_run" ledger
reset_state
current_run 1 1 "$GUEST"
expect_fail "run name is for another release" "current run" ledger
reset_state
current_run 1
proceeds "no earlier runs" true
attempt 1 1 null null
attempt 1 1 '"pending"' null
attempt 1 1 '"queued"' null
proceeds "this run's submit step has not started" true

# A failure is never retried on its own; only that exact attempt reconciles.
reset_state
current_run 1 2
attempt 1 1 '"completed"' '"failure"' "$STARTED"
attempt 1 2 null null
expect_fail "an earlier attempt of this run failed" "is never retried on its own" ledger
listing ".reconciled = [{sha: \"$DECLARED\", run_id: 1, run_attempt: 1}]"
proceeds "that reconciled attempt may retry" true
listing ".reconciled = [{sha: \"$DECLARED\", run_id: 1, run_attempt: 2}]"
expect_fail "reconciling another attempt excuses nothing" "run 1 attempt 1 started submitting" ledger
reset_state
current_run 1 3
attempt 1 1 '"completed"' '"failure"' "$STARTED"
attempt 1 2 '"completed"' '"cancelled"' "$STARTED"
attempt 1 3 null null
listing ".reconciled = [{sha: \"$DECLARED\", run_id: 1, run_attempt: 1}]"
expect_fail "a reconciled commit fails again after another failure" "run 1 attempt 2 started submitting" ledger

# The reported case: run 7 failed, was reconciled, and run 8 submitted.
reset_state
listing ".ledger_from_run = 7 | .reconciled = [{sha: \"$DECLARED\", run_id: 7, run_attempt: 1}]"
run 7 "$DECLARED"
attempt 7 1 '"completed"' '"failure"' "$STARTED"
run 8 "$DECLARED"
attempt 8 1 '"completed"' '"success"' "$STARTED"
current_run 9
proceeds "a success after a reconciled failure blocks" false
expect_ok "the plan sees that success too" plan "$DECLARED"
has route=duplicate "success after reconciliation"
lacks publish=true "success after reconciliation"
listing ".ledger_from_run = 7 | .reconciled = [{sha: \"$DECLARED\", run_id: 7, run_attempt: 1}, {sha: \"$DECLARED\", run_id: 8, run_attempt: 1}]"
expect_fail "a success can't be reconciled away" "names no failed submission attempt" ledger
listing ".reconciled = [{sha: \"$DECLARED\", run_id: 7, run_attempt: 1}]"
expect_fail "history before run 7 must exist without a floor" "runs 1, 2, 3, 4, 5, 6 are missing" ledger

reset_state
current_run 1
listing ".reconciled = [{sha: \"$DECLARED\", run_id: 3, run_attempt: 1}]"
expect_fail "a reconciliation with no such attempt is stale" "names no failed submission attempt" ledger
listing ".reconciled = [{sha: \"$SHIPPED\", run_id: 3, run_attempt: 1}]"
proceeds "a reconciliation of a shipped commit is moot" true
reset_state
current_run 1 2
attempt 1 1 '"completed"' '"success"' "$STARTED"
attempt 1 2 '"pending"' null
proceeds "an earlier attempt of this run submitted" false
reset_state
run 1 "$DECLARED"
attempt 1 1 null null "$STARTED"
current_run 2
expect_fail "a started step with no status" "ended unfinished" ledger
reset_state
run 1 "$DECLARED"
attempt 1 1 '"completed"' '"success"' "$STARTED"
current_run 2
proceeds "an earlier run submitted" false
expect_ok "the plan rechecks the ledger" plan "$DECLARED"
has route=duplicate "duplicate plan"
lacks publish=true "duplicate plan"
reset_state
run 1 "$DECLARED" 1 in_progress
attempt 1 1 '"in_progress"' null "$STARTED"
current_run 2
expect_fail "an unfinished earlier run blocks" "unfinished" ledger
reset_state
run 1 "$GUEST"
attempt 1 1 '"completed"' '"success"' "$STARTED"
current_run 2
expect_fail "an unshipped earlier submission blocks" "which is not recorded as shipped" ledger
reset_state
run 1 "$SHIPPED"
attempt 1 1 '"completed"' '"success"' "$STARTED"
run 2 "$DECLARED"
attempt 2 1 '"completed"' '"skipped"' null
current_run 3
proceeds "shipped and skipped steps don't block" true

# Missing or unreadable history fails closed.
reset_state
echo '[{"message":"nope"}]' >"$STATE/runs.json"
expect_fail "malformed history fails closed" "invalid publication run history" ledger
reset_state
run 1 "$DECLARED"
current_run 3
expect_fail "a deleted run fails closed" "runs 2 are missing from the history" ledger
listing '.ledger_from_run = 2'
expect_fail "the floor doesn't hide a gap after it" "runs 2 are missing" ledger
reset_state
listing '.ledger_from_run = 3'
current_run 3
proceeds "history before the floor may be gone" true
reset_state
current_run 1
jq '.[0].total_count = 5' "$STATE/runs.json" >"$STATE/runs.new" && mv "$STATE/runs.new" "$STATE/runs.json"
expect_fail "a short run list fails closed" "GitHub listed 1 of 5 runs" ledger
reset_state
current_run 1 2
jq '.[0].jobs |= map(select(.run_attempt == 2)) | .[0].total_count = 1' "$STATE/jobs-1.json" >"$STATE/jobs.new" &&
	mv "$STATE/jobs.new" "$STATE/jobs-1.json"
expect_fail "an attempt whose jobs are gone fails closed" "attempts 1 have no jobs left" ledger
reset_state
run 1 "$DECLARED" 1 completed startup_failure
echo '[{"total_count":0,"jobs":[]}]' >"$STATE/jobs-1.json"
current_run 2
proceeds "a run that never started has no jobs" true
reset_state
run 1 "$DECLARED" 2 completed startup_failure
echo '[{"total_count":0,"jobs":[]}]' >"$STATE/jobs-1.json"
current_run 2
expect_fail "startup failure only excuses the last attempt" "attempts 1 have no jobs left" ledger
reset_state
run 1 "$DECLARED"
attempt 1 1 '"completed"' '"success"' "$STARTED"
current_run 2
jq '.[0].jobs |= map(.steps |= map(select(.name != "Submit to Solana dApp Store")))' "$STATE/jobs-1.json" >"$STATE/jobs.new" &&
	mv "$STATE/jobs.new" "$STATE/jobs-1.json"
expect_fail "a finished submit job without its step fails closed" "no longer lists its submit step" ledger
reset_state
run 1 "$DECLARED"
current_run 2
echo '[{"message":"nope"}]' >"$STATE/jobs-1.json"
expect_fail "malformed jobs fail closed" "invalid job list" ledger
expect_fail "plan fails closed on an unreadable ledger" "invalid job list" plan "$DECLARED"
lacks publish=true "unreadable ledger"

# Trusted main decides again just before submitting.
reset_state
listing '.enabled = false'
proceeds "disabled after planning" false
listing ".shipped_sha = \"$DECLARED\""
proceeds "shipped after planning" false
for change in "certificate_sha256|$(printf 'd%.0s' {1..64})|certificate" \
	"app_mint|Mint2222222222222222222222222222222222222222|mint" \
	"publisher|Pub22222222222222222222222222222222222222222|publisher" "package|fun.verily.other|package"; do
	IFS='|' read -r key value name <<<"$change"
	listing ".$key = \"$value\""
	expect_fail "the listing's $name changed" "the listing's $name changed since the plan" ledger
done
reset_state
expect_fail "the baseline changed" "the listing's baseline changed since the plan" authorize "$DECLARED" --baseline "$GUEST"
expect_fail "another planned version" "not the planned 0.3.0 build 2" authorize "$DECLARED" --version 0.3.0
expect_fail "another planned build" "not the planned 0.2.0 build 3" authorize "$DECLARED" --build-number 3
expect_fail "final submission rechecks the declaration" "without adding a changeset" authorize "$NATIVE"
expect_fail "final submission rechecks the route" "no longer needs a native release" authorize "$GUEST"

# ---------------------------------------------------------------------------
# A graduated release: a cut of a commit on main, on a branch of its own.
# ---------------------------------------------------------------------------
# cut_release <name> <main commit> <from> <version> <build>: what monochange writes.
cut_release() {
	local file
	g checkout -q -B "$1" "$2"
	for file in Cargo.toml Cargo.lock leptoskit.toml; do
		awk -v from="version = \"$3\"" -v to="version = \"$4\"" '
			$0 == "[package]" || $0 == "[app]" || $0 == "name = \"verily_kit\"" { here = 1 }
			here && $0 == from { $0 = to; here = 0 }
			{ print }' "$FIXTURE/$file" >"$TMP/cut"
		cat "$TMP/cut" >"$FIXTURE/$file"
	done
	put build.json "{\"build\": $5}"
	put CHANGELOG.md "# $4"
	put ".monochange/releases/$4/release.json" "{\"version\":\"$4\",\"cut_base_commit\":\"$2\"}"
	g rm -q --ignore-unmatch .changeset/camera.md .changeset/widget.md
	commit "release $4"
}
g checkout -q -B ahead "$SHIPPED"
put verily_capture/android/Camera.kt 'class Camera'
breaking_note .changeset/camera.md
CAMERA="$(commit "a new camera")"
put verily_backend/src/jobs.rs '// server'
commit "a server change" >/dev/null
g checkout -q -B later
put verily_capture/android/Widget.kt 'class Widget'
breaking_note .changeset/widget.md
WIDGET="$(commit "a new widget")"
put verily_capture/android/Quiet.kt 'class Quiet'
QUIET="$(commit "an undeclared native change")"
GRADUATED="$(cut_release graduated "$CAMERA" 0.1.0 0.2.0 2)"
NEXT="$(cut_release next "$WIDGET" 0.1.0 0.3.0 3)"
UNDECLARED="$(cut_release undeclared "$QUIET" 0.1.0 0.4.0 4)"
g checkout -q -B tampered "$GRADUATED"
put verily_capture/android/Camera.kt 'class Other'
TAMPERED="$(commit tampered)"
graduated() { route "$QUIET" "${@:2}" --candidate "$1"; }
release_of() { # <tag> <commit>
	g tag -f "$1" "$2" >/dev/null
	jq -n --arg tag "$1" '{tag_name: $tag, draft: false, prerelease: false, published_at: "2026-12-01T00:00:00Z"}' >"$STATE/release.json"
}
reset_state
release_of v0.2.0 "$GRADUATED"
current_run 1 1 "$GRADUATED"
expect_ok "a graduated release publishes" graduated "$GRADUATED" plan --tag-hint v0.2.0
for line in publish=true route=native "sha=$GRADUATED" version=0.2.0 build_number=2 "baseline=$SHIPPED"; do
	has "$line" "a graduated release"
done
[ "$(cat "$STATE/ready.log")" = "$CAMERA" ] || fail "signing readiness is about the commit on main, not $(cat "$STATE/ready.log")"
planned=(--version 0.2.0 --build-number 2 --baseline "$SHIPPED" --package fun.verily.app --certificate "$CERT" --mint "$MINT" --publisher "$PUBLISHER")
expect_ok "a graduated release may be submitted" graduated "$GRADUATED" authorize "${planned[@]}"
has proceed=true "a graduated release may be submitted"
expect_fail "a cut that changes code" "no release cut of it" graduated "$TAMPERED" plan --dry-run
expect_fail "a cut of an undeclared change" "$QUIET changes the native Android app without adding a changeset" \
	graduated "$UNDECLARED" plan --dry-run
: >"$FIXTURE/tool/release_source.sh"
expect_fail "a release check that says nothing" "named no commit" graduated "$GRADUATED" plan --dry-run
rm "$FIXTURE/tool/release_source.sh"
expect_fail "no release check" "no release cut of it" graduated "$GRADUATED" plan --dry-run
cp "$ROOT/tool/release_source.sh" "$FIXTURE/tool/"

# The next one follows it, though neither is an ancestor of the other.
reset_state
listing ".shipped_sha = \"$GRADUATED\" | .reconciled = [{sha: \"$GRADUATED\", run_id: 9, run_attempt: 1}]"
release_of v0.3.0 "$NEXT"
run 1 "$GRADUATED"
attempt 1 1 '"completed"' '"success"' "$STARTED"
current_run 2 1 "$NEXT"
expect_ok "the release after a graduated one publishes" graduated "$NEXT" plan --tag-hint v0.3.0
has publish=true "the release after a graduated one"
has "baseline=$GRADUATED" "the release after a graduated one"
listing ".shipped_sha = \"$NEXT\""
expect_ok "an older graduated release" graduated "$GRADUATED" plan --dry-run
has route=skip "an older graduated release"
mentions "is already shipped, or a newer one is" "an older graduated release"
listing
expect_fail "a graduated release that isn't recorded as shipped blocks the next" "submitted $GRADUATED, which is not recorded as shipped" \
	graduated "$NEXT" plan --tag-hint v0.3.0
g tag -f v0.2.0 "$DECLARED" >/dev/null
g tag -d v0.3.0 >/dev/null

# ---------------------------------------------------------------------------
# Pull request gate.
# ---------------------------------------------------------------------------
gate() { route "$SHIPPED" pr-gate --base "$SHIPPED" --head "$1"; }
declared() { # <name> <path> <content>: the native change plus that changeset.
	g checkout -q -B "$1" "$NATIVE"
	put "$2" "$3"
	commit "$1"
}
changeset() { # <name> <frontmatter> [summary]
	declared "$1" ".changeset/$1.md" "---
$2
---

${3-# Change}"
}
needs() { expect_fail "$1" "need a new changeset" gate "$2"; }
reset_state
needs "native without changeset" "$NATIVE"
needs "host lock bump without changeset" "$HOST_LOCK"
needs "native config without changeset" "$NATIVE_CONFIG"
needs "native pin without changeset" "${SHA[ndk-pin]}"
needs "patch changeset" "$(changeset patch 'verily_kit: patch')"
needs "another package's major" "$(changeset other 'something_else:
  bump: major')"
needs "object without a bump" "$(changeset typed 'verily_kit:
  type: feat')"
needs "unclosed frontmatter" "$(declared unclosed .changeset/unclosed.md '---
verily_kit: major

# Change')"
needs "major only in the prose" "$(changeset prose 'verily_kit: patch' '# Change

verily_kit: major')"
needs "no summary" "$(changeset bare 'verily_kit: major' '')"
needs "a key twice" "$(changeset twice 'verily_kit: major
verily_kit: patch')"
needs "a stray line" "$(changeset stray 'verily_kit: major
# comment')"
needs "an edited old changeset" "$(declared edited .changeset/old.md '---
verily_kit: major
---

# An earlier change')"
needs "a copied old changeset" "$(declared copied .changeset/copied.md "$(cat "$FIXTURE/.changeset/old-major.md")")"
needs "a nested changeset" "$(declared nested .changeset/nested/change.md '---
verily_kit: major
---

# Change')"
expect_ok "major changeset" gate "$(changeset major 'verily_kit: major')"
expect_ok "quoted object major changeset" gate "$(changeset object '"verily_kit":
  bump: major
  type: feat')"
expect_ok "guest change needs none" gate "$GUEST"
expect_ok "server lock change needs none" gate "$SERVER_LOCK"
mentions "No native Android changes." "server lock gate"
expect_ok "Apple-only lock change needs none" gate "${SHA[apple-lock]}"
mentions "No native Android changes." "Apple-only lock gate"
expect_ok "Apple-only workspace pin needs none" gate "${SHA[apple-pin]}"
needs "Android lock change without changeset" "${SHA[android-lock]}"
needs "build dependency lock change without changeset" "${SHA[build-lock]}"
needs "mixed lock change without changeset" "${SHA[mixed-lock]}"
expect_ok "generic CI and tooling edits need none" gate "$UNRELATED"
expect_fail "unknown change fails the gate" "cannot tell whether these reach the Android app: newdir/notes.txt" gate "$UNKNOWN"

# ---------------------------------------------------------------------------
# Real history: known merges keep their routes, and a real native change
# without a changeset neither passes the gate nor plans a release. CI fetches
# full history and must run these; a shallow local clone skips them.
# ---------------------------------------------------------------------------
history_checks=0
have_history() {
	if git -C "$ROOT" cat-file -e "$1^1^{commit}" 2>/dev/null; then return 0; fi
	[ "${GITHUB_ACTIONS:-}" != true ] || fail "real history $1 is missing; CI must fetch full history"
	return 1
}
real() { VERILY_ROOT="$ROOT" bash "$ROUTE" "$@"; }
for case in \
	5d1884cee88c73b434a97cd70f78b805063bc765:native \
	0ce25597f2103275aaf0c3ab0246ecffe6df4ffb:native \
	98720aa6af3d4bc90efc4109ce277b541b9bcc35:guest \
	39c4eb746acd130d92ce6b38a5785c36aaee99ef:skip \
	d1e696ca109b9cacb0ceeabeaa6dd6ccaaeb6a56:skip; do
	sha="${case%:*}"
	have_history "$sha" || continue
	expect_ok "real history $sha" real classify --base "$(git -C "$ROOT" rev-parse "$sha^1")" --head "$sha"
	has "route=${case#*:}" "real history $sha"
	history_checks=$((history_checks + 1))
done
REAL_NATIVE=0ce25597f2103275aaf0c3ab0246ecffe6df4ffb
if have_history "$REAL_NATIVE"; then
	real_parent="$(git -C "$ROOT" rev-parse "$REAL_NATIVE^1")"
	expect_fail "real undeclared native fails the gate" "need a new changeset" \
		real pr-gate --base "$real_parent" --head "$REAL_NATIVE"
	jq -n --arg sha "$real_parent" --arg cert "$CERT" --arg mint "$MINT" --arg publisher "$PUBLISHER" \
		'{enabled: true, package: "fun.verily.app", shipped_sha: $sha, certificate_sha256: $cert,
		  app_mint: $mint, publisher: $publisher, ledger_from_run: 1, reconciled: []}' >"$TMP/real-listing.json"
	# A later release that carries it, from before build.json existed until it did.
	REAL_RELEASE=98720aa6af3d4bc90efc4109ce277b541b9bcc35
	if git -C "$ROOT" merge-base --is-ancestor "$REAL_RELEASE" refs/remotes/origin/main 2>/dev/null; then
		expect_fail "real undeclared native never plans a release" "$REAL_NATIVE changes the native Android app without adding a changeset" \
			env VERILY_DAPP_LISTING="$TMP/real-listing.json" VERILY_ROOT="$ROOT" GITHUB_OUTPUT='' \
			bash "$ROUTE" plan --candidate "$REAL_RELEASE" --dry-run
	elif [ "${GITHUB_ACTIONS:-}" = true ]; then
		fail "origin/main must be fetched for the real release check"
	fi
	history_checks=$((history_checks + 1))
fi

# The real Cargo on the real lockfile, only when asked: it downloads crates.
# Moving the Apple-only dispatch2 is not native; moving cc, a build
# dependency of the library's crates, is, alone or beside it.
REAL_BASE=921bc52842984e533c108855b841e7a1d45326b9
if [ "${VERILY_SOLANA_STORE_REAL_CARGO:-}" = 1 ] && have_history "$REAL_BASE"; then
	real_cargo="$(PATH="${PATH#"$MOCKS:"}" command -v cargo)" || fail "VERILY_SOLANA_STORE_REAL_CARGO needs cargo"
	REAL="$TMP/real"
	git clone -q --shared --no-checkout "$ROOT" "$REAL"
	real_lock="$(git -C "$ROOT" show "$REAL_BASE:Cargo.lock")"
	crates_io='source = "registry+https://github.com/rust-lang/crates.io-index"'
	apple="name = \"dispatch2\"
version = \"0.3.1\"
$crates_io
checksum = \"1e0e367e4e7da84520dedcac1901e4da967309406d1e51017ae1abfb97adbd38\""
	apple_moved="name = \"dispatch2\"
version = \"0.3.0\"
$crates_io
checksum = \"89a09f22a6c6069a18470eb92d2298acf25463f14256d24778e1230d789a2aec\""
	build="name = \"cc\"
version = \"1.11.1\"
$crates_io
checksum = \"4ff2a8126fff0f8c839080d619675a585e61720bb12d2baceae45769fd66f155\""
	build_moved="name = \"cc\"
version = \"1.11.0\"
$crates_io
checksum = \"375989decec1a0fa424442bed520fa12ede43a48475ce8c7417d2c69b32b5f6b\""
	[[ $real_lock == *"$apple"* && $real_lock == *"$build"* ]] || fail "the real lockfile at $REAL_BASE moved"
	real_commit() { # <lockfile>: a commit on REAL_BASE with that Cargo.lock.
		local blob
		blob="$(git -C "$REAL" hash-object -w --stdin <<<"$1")"
		GIT_INDEX_FILE="$TMP/real.index" git -C "$REAL" read-tree "$REAL_BASE"
		GIT_INDEX_FILE="$TMP/real.index" git -C "$REAL" update-index --cacheinfo "100644,$blob,Cargo.lock"
		git -C "$REAL" commit-tree "$(GIT_INDEX_FILE="$TMP/real.index" git -C "$REAL" write-tree)" -p "$REAL_BASE" -m lock
	}
	real_cargo_route() { # <lockfile> <route>
		local head
		head="$(real_commit "$1")"
		expect_ok "real Cargo for $2" env VERILY_ROOT="$REAL" VERILY_CARGO="$real_cargo" RUSTUP_HOME="$REAL_RUSTUP_HOME" \
			bash "$ROUTE" classify --base "$REAL_BASE" --head "$head"
		has "route=$2" "real Cargo"
		history_checks=$((history_checks + 1))
	}
	real_cargo_route "${real_lock/"$apple"/"$apple_moved"}" guest
	real_cargo_route "${real_lock/"$build"/"$build_moved"}" native
	both="${real_lock/"$apple"/"$apple_moved"}"
	real_cargo_route "${both/"$build"/"$build_moved"}" native
fi

# ---------------------------------------------------------------------------
# Build, verify and submit.
# ---------------------------------------------------------------------------
SDK="$TMP/sdk"
mkdir -p "$SDK/build-tools/36.0.0"
cat >"$SDK/build-tools/36.0.0/apksigner" <<'EOF'
#!/usr/bin/env bash
printf 'Verified using v2 scheme (APK Signature Scheme v2): true\nNumber of signers: 1\n'
printf 'Signer #1 certificate SHA-256 digest: %s\n' "${MOCK_CERT:?}"
EOF
cat >"$SDK/build-tools/36.0.0/aapt2" <<'EOF'
#!/usr/bin/env bash
printf "package: name='%s' versionCode='%s' versionName='0.2.0' platformBuildVersionName='16'\n" \
	"${MOCK_PACKAGE:-fun.verily.app}" "${MOCK_CODE:-2}"
[ -z "${MOCK_DEBUGGABLE:-}" ] || echo application-debuggable
EOF
cat >"$MOCKS/lk" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >"$STATE/lk.log"
echo "password is $LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD"
mkdir -p .leptoskit/release/android
echo signed-apk >.leptoskit/release/android/verily_kit-0.2.0.apk
EOF
# Prints what a hostile portal might: secrets and workflow commands. Writes
# the publisher's two checkpoints as it would at the Submitted stage; MOCK_*
# turn them into the malformed, unrelated or missing states it must reject.
cat >"$MOCKS/solana-kit-publisher" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >"$STATE/publisher.log"
key="$(cat)"
[ "$key" = api-secret ] || exit 9
cp release.json "$STATE/expected.json"
env >"$STATE/publisher.env"
echo "::warning::portal says $key"
[ -z "${MOCK_PUBLISH_FAIL:-}" ] || exit 1
idempotency="" previous=""
for arg in "$@"; do
	if [ "$previous" = --idempotency-key ]; then idempotency="$arg"; fi
	previous="$arg"
done
dir=.solana-kit-publisher
mkdir -p "$dir"
jq -n --slurpfile expected release.json '{expected: $expected[0], release_id: "release-1",
	publication_id: "session-1", minimum_stage: "Submitted", submitted: true,
	mint: "SubmittedMint111111111111111111111111111111", signature: null}' | jq "${MOCK_STRICT:-.}" >"$dir/strict.json"
jq -n --arg key "$idempotency" '{version: 1, input_hash: ("a" * 64), idempotency_key: $key,
	ingestion_id: "ingestion-1", release_id: "release-1", publication_id: "session-1",
	metadata_uri: "https://example.invalid/release.json", updated_on: null, pending: null,
	uploads: [], deleted: false, preserved_submitted: false}' | jq "${MOCK_CHECKPOINT:-.}" >"$dir/checkpoint.json"
if [ -n "${MOCK_STRICT_RAW+set}" ]; then printf '%s' "$MOCK_STRICT_RAW" >"$dir/strict.json"; fi
if [ -n "${MOCK_CHECKPOINT_RAW+set}" ]; then printf '%s' "$MOCK_CHECKPOINT_RAW" >"$dir/checkpoint.json"; fi
if [ -n "${MOCK_NO_CHECKPOINT:-}" ]; then rm "$dir/checkpoint.json"; fi
EOF
chmod +x "$SDK/build-tools/36.0.0/"* "$MOCKS/lk" "$MOCKS/solana-kit-publisher"

reset_state
g checkout -q -B build "$DECLARED"
g update-ref refs/remotes/origin/main "$DECLARED"
export ANDROID_HOME="$SDK" MOCK_CERT="$CERT" DAPP_CERTIFICATE_SHA256="$CERT" DAPP_PACKAGE=fun.verily.app RUNNER_TEMP="$TMP"
identity=(--sha "$DECLARED" --version 0.2.0 --build-number 2)
in_fixture() { (cd "$FIXTURE" && env GITHUB_OUTPUT="$STATE/output" "$@"); }
build() {
	in_fixture DAPP_KEYSTORE_BASE64="$(printf keystore | base64)" DAPP_KEYSTORE_PASSWORD=store-secret \
		DAPP_KEY_ALIAS="${ALIAS:-dapp}" DAPP_KEY_PASSWORD=key-secret bash "$RELEASE" build "${identity[@]}"
}
expect_ok "signed APK build" build
lacks store-secret "build output is suppressed"
grep -Fxq 'build --release --platform android --build-number 2' "$STATE/lk.log" || fail "lk build arguments"
APK="$FIXTURE/.leptoskit/dapp-apk/verily.apk"
DIGEST="$(sha256 <"$APK")"
grep -Fxq "apk_sha256=$DIGEST" "$STATE/output" || fail "build must record the APK digest"
ALIAS=androiddebugkey expect_fail "debug key" "debug key" build
MOCK_CERT="$(printf 'd%.0s' {1..64})" expect_fail "wrong certificate" "not signed with the listed" build
[ ! -e "$APK" ] || fail "a rejected APK must not stay staged"
MOCK_DEBUGGABLE=1 expect_fail "debuggable APK" "debuggable" build
MOCK_CODE=3 expect_fail "wrong version code" "does not match" build
# Dots in the package are text, not patterns.
MOCK_PACKAGE=funXverilyXapp expect_fail "a package that only matches as a pattern" "APK package or version does not match" build
MOCK_PACKAGE=fun.verily.app.debug expect_fail "a longer package" "APK package or version does not match" build
DAPP_PACKAGE=fun.verily.other expect_fail "another listed package" "DAPP_PACKAGE must be the listed package" build
expect_ok "rebuild" build

cp "$APK" "$TMP/verily.apk"
publish() { # <command> [digest]; APK_FILE names another APK
	if [ -z "${KEEP_STATE:-}" ]; then rm -rf "$FIXTURE/.leptoskit/dapp-publish"; fi
	rm -f "$STATE/publisher.log"
	in_fixture DAPP_STORE_API_KEY=api-secret DAPP_PUBLISHER_KEYPAIR="${KEYPAIR:-$PUBLISHER_KEYPAIR}" \
		OP_SERVICE_ACCOUNT_TOKEN=op-secret DAPP_APP_MINT="$MINT" DAPP_PUBLISHER="$PUBLISHER" \
		PUBLISHER_BIN="$MOCKS/solana-kit-publisher" \
		bash "$RELEASE" "$1" "${identity[@]}" --apk "${APK_FILE:-$TMP/verily.apk}" --apk-sha256 "${2:-$DIGEST}"
}
expect_ok "verify only" publish verify
[ ! -f "$STATE/publisher.log" ] || fail "verify must not submit"
expect_fail "digest mismatch" "does not match the one the build recorded" publish submit "$(printf 'a%.0s' {1..64})"
KEYPAIR='not-json' expect_fail "bad keypair" "is not a Solana CLI keypair" publish submit
KEYPAIR="$(jq -cn '[range(64)]')" expect_fail "another signer" "is not the listed publisher" publish submit
[ ! -f "$STATE/publisher.log" ] || fail "rejected inputs must not reach the publisher"
expect_ok "submit" publish submit
mentions "Submitted verily 0.2.0 build 2" "submit"
lacks api-secret "the API key is never logged"
lacks "portal says" "publisher output is never printed"
for secret in api-secret op-secret '7,7,7'; do
	! grep -Fq -- "$secret" "$STATE/publisher.env" || fail "the publisher's environment carries [$secret]"
done
for flag in --api-key-stdin "$TMP/verily.apk" "verily 0.2.0" release.json "verily-2-$DECLARED"; do
	grep -Fxq -- "$flag" "$STATE/publisher.log" || fail "publisher argument [$flag]"
done
expect_ok "seven expected fields" jq -e --arg apk "$DIGEST" --arg cert "$CERT" --arg mint "$MINT" --arg publisher "$PUBLISHER" '
	. == {package: "fun.verily.app", version_name: "0.2.0", version_code: 2, apk_sha256: $apk,
	      certificate_sha256: $cert, app_mint: $mint, publisher: $publisher}' "$STATE/expected.json"
[ -z "$(find "$TMP" -maxdepth 1 -name 'verily-dapp.*')" ] || fail "private workspace must be removed"
MOCK_PUBLISH_FAIL=1 expect_fail "publisher failure" "reconcile it" publish submit
lacks "portal says" "a failed publisher's output is never printed"
# Only the publisher's own strict record of this release and session counts.
for case in \
	"only {submitted:true}|MOCK_STRICT={submitted: true}" \
	"an empty strict file|MOCK_STRICT_RAW=" \
	"no explicit Submitted stage|MOCK_STRICT=.minimum_stage = \"Attested\"" \
	"submitted false|MOCK_STRICT=.submitted = false" \
	"another release's expectations|MOCK_STRICT=.expected.version_code = 3" \
	"an extra strict field|MOCK_STRICT=. + {ticket: 1}" \
	"a pending signature|MOCK_STRICT=.signature = \"5sig\"" \
	"an empty release id|MOCK_STRICT=.release_id = \"\"" \
	"no release mint|MOCK_STRICT=.mint = null" \
	"a mint that is not base58|MOCK_STRICT=.mint = \"ReleaseMint1111111111111111111111111111111\"" \
	"another idempotency key|MOCK_CHECKPOINT=.idempotency_key = \"verily-1-other\"" \
	"another session|MOCK_CHECKPOINT=.publication_id = \"session-2\"" \
	"another release|MOCK_CHECKPOINT=.release_id = \"release-2\"" \
	"a pending effect|MOCK_CHECKPOINT=.pending = \"SubmitStore\"" \
	"a deleted release|MOCK_CHECKPOINT=.deleted = true" \
	"another checkpoint version|MOCK_CHECKPOINT=.version = 2" \
	"no checkpoint|MOCK_NO_CHECKPOINT=1" \
	"a malformed checkpoint|MOCK_CHECKPOINT_RAW={" \
	"an empty checkpoint|MOCK_CHECKPOINT_RAW=" \
	"two strict records|MOCK_STRICT_RAW={} {}"; do
	label="${case%%|*}" setting="${case#*|}"
	(export "${setting%%=*}=${setting#*=}" && expect_fail "$label" "did not record this release as submitted" publish submit) ||
		fail "$label"
	pass
done
# State left in the publisher's directory never steers a submission.
rm -rf "$FIXTURE/.leptoskit/dapp-publish"
mkdir -p "$FIXTURE/.leptoskit/dapp-publish/.solana-kit-publisher"
cp "$STATE/expected.json" "$FIXTURE/.leptoskit/dapp-publish/release.json"
echo '{"submitted":true}' >"$FIXTURE/.leptoskit/dapp-publish/.solana-kit-publisher/strict.json"
KEEP_STATE=1 expect_fail "stale publisher state" "already holds publisher state" publish submit
[ ! -f "$STATE/publisher.log" ] || fail "stale state must not reach the publisher"
# The publisher CLI's local file limit is inclusive: an APK of exactly 256 MiB
# reaches it, one byte more stops before it. The fixtures are sparse, so
# nothing that large is written or kept.
LIMIT_APK="$TMP/limit.apk" OVER_APK="$TMP/over.apk"
for file in "$LIMIT_APK" "$OVER_APK"; do
	dd if=/dev/null of="$file" bs=1048576 count=0 seek=256 2>/dev/null || fail "could not create a sparse APK"
done
printf x >>"$OVER_APK"
[ "$(wc -c <"$LIMIT_APK")" -eq 268435456 ] && [ "$(wc -c <"$OVER_APK")" -eq 268435457 ] ||
	fail "sparse APKs must be 256 MiB and one byte more"
LIMIT_DIGEST="$(sha256 <"$LIMIT_APK")" OVER_DIGEST="$(sha256 <"$OVER_APK")"
APK_FILE="$LIMIT_APK" expect_ok "an APK at the publisher's limit verifies" publish verify "$LIMIT_DIGEST"
APK_FILE="$LIMIT_APK" expect_ok "an APK at the publisher's limit is submitted" publish submit "$LIMIT_DIGEST"
grep -Fxq -- "$LIMIT_APK" "$STATE/publisher.log" || fail "the publisher must receive the APK at the limit"
for command in verify submit; do
	APK_FILE="$OVER_APK" expect_fail "one byte over the publisher's limit ($command)" \
		"APK is larger than the publisher's 256 MiB local file limit" publish "$command" "$OVER_DIGEST"
	[ ! -f "$STATE/publisher.log" ] && [ ! -e "$FIXTURE/.leptoskit/dapp-publish" ] ||
		fail "an APK over the limit must not reach the publisher ($command)"
done
[ -z "$(find "$TMP" -maxdepth 1 -name 'verily-dapp.*')" ] || fail "private workspace must be removed after a refusal"
rm -f "$LIMIT_APK" "$OVER_APK"

# ---------------------------------------------------------------------------
# Credentials and workflow contract.
# ---------------------------------------------------------------------------
taplo get -o json <"$ROOT/tool/store/solana/monosecret.toml" >"$TMP/monosecret.json" || fail "monosecret.toml is not valid TOML"
expect_ok "each profile reads only its own vault" jq -e '
	. as $m
	| def secrets($p): $m.profiles[$p] | with_entries(select(.key != "defaults" and .key != "OP_SERVICE_ACCOUNT_TOKEN"));
	($m.providers | map_values(.uri)) == {"verily_1password": "onepassword+token://verily",
		"solana_publisher_1password": "onepassword+token://solana-dapp-publisher"}
	and all(["dapp_apk", "verily_1password"], ["dapp_publish", "solana_publisher_1password"]; . as [$p, $vault]
		| $m.profiles[$p].defaults == {inherit: false}
		and all(secrets($p)[]; .providers == [$vault])
		and $m.profiles[$p].OP_SERVICE_ACCOUNT_TOKEN.providers == ["env"])
	and (secrets("dapp_publish") | keys) == ["DAPP_PUBLISHER_KEYPAIR", "DAPP_STORE_API_KEY"]' "$TMP/monosecret.json"

wf() {
	grep -Fq -- "$1" "$WORKFLOW" || fail "workflow is missing [$1]"
	pass
}
wf "permissions: {}"
wf "group: solana-dapp-store"
wf "cancel-in-progress: false"
wf "run-name: solana-dapp-store \${{ github.event.workflow_run.head_sha || github.sha }}"
wf "name: solana-dapp-apk"
wf "name: solana-dapp-store"
wf "name: Submit release to Solana dApp Store"
wf "- name: Submit to Solana dApp Store"
wf "--rev d96d82f28a328bc8f2689a87f8bd0a57297608d6 --locked"
wf 'test "$("$publisher" --version)" = "solana-kit-publisher 0.1.5"'
grep -Fq 'pina-rs/solana_kit@d96d82f28a328bc8f2689a87f8bd0a57297608d6' "$ROOT/docs/solana-dapp-store.md" ||
	fail "the docs must name the pinned publisher"
pass
wf "bash tool/store/solana/install-taplo.sh"
wf "bash tool/store/solana/route.sh authorize --candidate"
wf '--package "$DAPP_PACKAGE" --certificate "$DAPP_CERTIFICATE_SHA256"'
wf '--mint "$DAPP_APP_MINT" --publisher "$DAPP_PUBLISHER"'
for bad in "pull_request" "contents: write" "set -x" "secrets.DAPP" "continue-on-error" "route.sh ledger"; do
	! grep -Fq -- "$bad" "$WORKFLOW" || fail "workflow must not contain [$bad]"
	pass
done
[ "$(grep -c 'secrets\.OP_SERVICE_ACCOUNT_TOKEN' "$WORKFLOW")" -eq 2 ] || fail "only the two secret steps read the token"
[ "$(grep -c 'persist-credentials: false' "$WORKFLOW")" -eq "$(grep -c 'actions/checkout@' "$WORKFLOW")" ] ||
	fail "checkouts must not persist credentials"
while IFS= read -r action; do
	[[ $action =~ @[0-9a-f]{40}([[:space:]]|$) ]] || fail "unpinned action: $action"
done < <(grep -E '^[[:space:]]+(- )?uses:' "$WORKFLOW")
# The gate runs the base commit's router inside the existing release check.
gate_job="$(awk '/^  release-version-sync:/ { on = 1; print; next } on && /^  [^ #]/ { exit } on { print }' "$CI_WORKFLOW")"
for want in "fetch-depth: 0" "bash tool/store/solana/install-taplo.sh" "bash tests/test_solana_store.sh" \
	'git archive --format=tar "$rules_from" tool/store/solana' 'rules_from="$BASE_SHA"' \
	'bash "$trusted/tool/store/solana/route.sh"' 'pr-gate --base "$BASE_SHA" --head "$HEAD_SHA"'; do
	grep -Fq -- "$want" <<<"$gate_job" || fail "the release check must carry [$want]"
	pass
done
! grep -Fq 'native-change-declared' "$CI_WORKFLOW" || fail "the gate must not need a new required check"
for file in "$ROUTE" "$RELEASE" "$ROOT/tool/store/solana/route.jq" "$ROOT/tool/store/solana/install-taplo.sh" \
	"$WORKFLOW" "$CI_WORKFLOW" "${BASH_SOURCE[0]}"; do
	! grep -Fqi -- "py""thon" "$file" || fail "the dApp Store release must stay in Bash and jq: $file"
	pass
done

printf 'Solana dApp Store tests passed (%s checks, %s of them on real history).\n' "$checks" "$history_checks"
