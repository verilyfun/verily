#!/usr/bin/env bash
# Builds the signed dApp Store APK, verifies it, and submits it with the pinned
# solana-kit-publisher. Secrets arrive from MonoSecret; neither the build's
# nor the publisher's output reaches the log.
#
# usage: release.sh build  --sha <sha> --version <v> --build-number <n>
#        release.sh verify --sha <sha> --version <v> --build-number <n> --apk <path> --apk-sha256 <hex>
#        release.sh submit (same arguments as verify)
set -euo pipefail
shopt -s inherit_errexit
export LC_ALL=C

solana_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Source checks, version parsing and cleanup are the Android release's own.
# shellcheck source=tool/store/android/release.sh
source "$solana_dir/../android/release.sh"

# The pinned solana-kit-publisher 0.1.5 reads a local --apk-file of at most
# 256 MiB (268,435,456 bytes, inclusive) and refuses a larger one. That is the
# CLI's own limit, not a promise about what the dApp Store portal accepts.
MAX_APK_BYTES=$((256 * 1024 * 1024))
APK_STAGE_REL=.leptoskit/dapp-apk
PUBLISH_REL=.leptoskit/dapp-publish
ADDRESS='^[1-9A-HJ-NP-Za-km-z]{32,44}$'

sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}

new_secret_dir() {
	umask 077
	secret_dir="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/verily-dapp.XXXXXXXX")" ||
		die "could not create a private workspace"
}

# The APK is this app, this version, not debuggable, and signed by exactly the
# certificate the listing pins.
check_apk() {
	local apk="$1" sdk tools signature badging digests line
	[ -f "$apk" ] && [ -s "$apk" ] && [ ! -L "$apk" ] || die "signed APK is missing or empty"
	[ "$(wc -c <"$apk")" -le "$MAX_APK_BYTES" ] || die "APK is larger than the publisher's 256 MiB local file limit"
	sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
	tools="$sdk/build-tools/$ANDROID_BUILD_TOOLS_VERSION"
	[ -x "$tools/apksigner" ] && [ -x "$tools/aapt2" ] || die "Android build-tools $ANDROID_BUILD_TOOLS_VERSION are missing"
	signature="$("$tools/apksigner" verify --verbose --print-certs "$apk" 2>/dev/null)" ||
		die "apksigner rejected the APK"
	grep -Eq '^Verified using v(2|3) scheme .*: true$' <<<"$signature" || die "APK has no v2 or v3 signature"
	grep -Fxq 'Number of signers: 1' <<<"$signature" || die "APK must have exactly one signer"
	digests="$(sed -nE 's/^Signer #1 certificate SHA-256 digest: ([0-9a-f]{64})$/\1/p' <<<"$signature")"
	[ "$digests" = "$DAPP_CERTIFICATE_SHA256" ] || die "APK is not signed with the listed dApp Store certificate"
	badging="$("$tools/aapt2" dump badging "$apk" 2>/dev/null)" || die "aapt2 could not read the APK"
	# Compared as text, so nothing in the package or version acts as a pattern.
	[ "$(grep -c '^package: ' <<<"$badging" || true)" -eq 1 ] || die "aapt2 did not report exactly one package"
	line="$(grep '^package: ' <<<"$badging")"
	local badge="^package: name='([^']*)' versionCode='([^']*)' versionName='([^']*)'( |$)"
	[[ $line =~ $badge ]] && [ "${BASH_REMATCH[1]}" = "$PACKAGE_ID" ] &&
		[ "${BASH_REMATCH[2]}" = "$build_number" ] && [ "${BASH_REMATCH[3]}" = "$app_version" ] ||
		die "APK package or version does not match $PACKAGE_ID $app_version ($build_number)"
	if grep -q '^application-debuggable' <<<"$badging"; then die "APK is debuggable"; fi
}

cmd_build_apk() {
	local expected_sha="$1" expected_version="$app_version" expected_build="$build_number"
	verify_source "$expected_sha" workflow_run
	[ "$app_version" = "$expected_version" ] && [ "$configured_build_number" = "$expected_build" ] ||
		die "checked-in version does not match the planned release"
	build_number="$expected_build"
	local name
	for name in DAPP_KEYSTORE_BASE64 DAPP_KEYSTORE_PASSWORD DAPP_KEY_ALIAS DAPP_KEY_PASSWORD; do
		[ -n "${!name:-}" ] || die "missing MonoSecret field $name"
	done
	local keystore_b64="$DAPP_KEYSTORE_BASE64" store_password="$DAPP_KEYSTORE_PASSWORD"
	local key_alias="$DAPP_KEY_ALIAS" key_password="$DAPP_KEY_PASSWORD"
	unset DAPP_KEYSTORE_BASE64 DAPP_KEYSTORE_PASSWORD DAPP_KEY_ALIAS DAPP_KEY_PASSWORD OP_SERVICE_ACCOUNT_TOKEN
	[ "$(printf '%s' "$key_alias" | tr '[:upper:]' '[:lower:]')" != androiddebugkey ] ||
		die "DAPP_KEY_ALIAS names Android's debug key"
	command -v lk >/dev/null 2>&1 || die "lk is not installed"

	new_secret_dir
	local keystore="$secret_dir/dapp.jks"
	printf '%s' "${keystore_b64//[[:space:]]/}" | base64 --decode >"$keystore" 2>/dev/null ||
		die "could not decode DAPP_KEYSTORE_BASE64"
	[ -s "$keystore" ] || die "decoded DAPP_KEYSTORE_BASE64 is empty"

	local collected="$root/.leptoskit/release/android/${app_name}-${app_version}.apk"
	rm -f -- "$collected"
	LEPTOSKIT_ANDROID_KEYSTORE="$keystore" \
		LEPTOSKIT_ANDROID_KEYSTORE_PASSWORD="$store_password" \
		LEPTOSKIT_ANDROID_KEY_ALIAS="$key_alias" \
		LEPTOSKIT_ANDROID_KEY_PASSWORD="$key_password" \
		lk build --release --platform android --build-number "$build_number" >"$secret_dir/build.log" 2>&1 ||
		die "signed APK build failed; raw build output suppressed"

	stage_dir="$root/$APK_STAGE_REL"
	rm -rf -- "$stage_dir"
	mkdir -p "$stage_dir"
	cp -- "$collected" "$stage_dir/verily.apk" 2>/dev/null || die "lk did not produce a signed APK"
	check_apk "$stage_dir/verily.apk"
	local digest
	digest="$(sha256_of "$stage_dir/verily.apk")"
	if [ -n "${GITHUB_OUTPUT:-}" ]; then printf 'apk_sha256=%s\n' "$digest" >>"$GITHUB_OUTPUT"; fi
	build_succeeded=true
	printf 'Built and verified the dApp Store APK: version=%s build=%s sha256=%s\n' "$app_version" "$build_number" "$digest"
}

# The publisher's own record of this submission: strict.json and its
# checkpoint.json, both written by this run, for this release, idempotency
# key and session, at the portal's explicit Submitted stage.
check_submitted() {
	local work="$1" key="$2" file
	local strict="$work/.solana-kit-publisher/strict.json" checkpoint="$work/.solana-kit-publisher/checkpoint.json"
	for file in "$strict" "$checkpoint"; do
		[ -f "$file" ] && [ ! -L "$file" ] && [ -s "$file" ] || return 1
	done
	# shellcheck disable=SC2016 # jq variables
	jq -en --slurpfile strict "$strict" --slurpfile checkpoint "$checkpoint" \
		--slurpfile expected "$work/release.json" --arg key "$key" --arg address "$ADDRESS" '
		($strict | length) == 1 and ($checkpoint | length) == 1 and ($expected | length) == 1
		and ($strict[0] | type == "object"
			and keys == (["expected","mint","minimum_stage","publication_id","release_id","signature","submitted"] | sort)
			and .expected == $expected[0]
			and .minimum_stage == "Submitted" and .submitted == true
			and (.release_id | type == "string" and test("\\S"))
			and (.publication_id | type == "string" and test("\\S"))
			and (.mint | type == "string" and test($address))
			and .signature == null)
		and ($strict[0] as $s | $checkpoint[0] | type == "object"
			and .version == 1 and .idempotency_key == $key
			and .release_id == $s.release_id and .publication_id == $s.publication_id
			and .pending == null and .deleted == false
			and (.ingestion_id | type == "string" and test("\\S"))
			and (.metadata_uri | type == "string" and test("\\S")))
	' >/dev/null 2>&1
}

cmd_submit() {
	local expected_sha="$1" apk="$2" apk_sha256="$3"
	[ -n "${DAPP_STORE_API_KEY:-}" ] || die "missing MonoSecret field DAPP_STORE_API_KEY"
	[ -n "${DAPP_PUBLISHER_KEYPAIR:-}" ] || die "missing MonoSecret field DAPP_PUBLISHER_KEYPAIR"
	[[ ${DAPP_APP_MINT:-} =~ $ADDRESS ]] || die "DAPP_APP_MINT is required"
	[[ ${DAPP_PUBLISHER:-} =~ $ADDRESS ]] || die "DAPP_PUBLISHER is required"
	local publisher_bin="${PUBLISHER_BIN:-}"
	[ -x "$publisher_bin" ] || die "PUBLISHER_BIN must name the installed solana-kit-publisher"

	# No secret stays in the environment the publisher inherits: the API key
	# reaches it on stdin and the keypair as a private file.
	local api_key="$DAPP_STORE_API_KEY" keypair="$secret_dir/publisher-keypair.json" signer
	printf '%s' "$DAPP_PUBLISHER_KEYPAIR" >"$keypair"
	unset DAPP_STORE_API_KEY DAPP_PUBLISHER_KEYPAIR OP_SERVICE_ACCOUNT_TOKEN
	signer="$(jq -r -L "$solana_dir" 'include "route"; keypair_address' "$keypair" 2>/dev/null)" ||
		die "DAPP_PUBLISHER_KEYPAIR is not a Solana CLI keypair"
	[ "$signer" = "$DAPP_PUBLISHER" ] || die "DAPP_PUBLISHER_KEYPAIR is not the listed publisher"

	# The publisher keeps its checkpoints under the working directory. They are
	# what reconciles an interrupted submission, so state left from elsewhere
	# stops this run rather than steering it.
	local work="$root/$PUBLISH_REL" status=0 key="verily-$build_number-$expected_sha"
	[ ! -e "$work" ] && [ ! -L "$work" ] || die "$PUBLISH_REL already holds publisher state; reconcile it before submitting"
	mkdir -p "$work"
	jq -n --arg package "$PACKAGE_ID" --arg version "$app_version" --argjson code "$build_number" \
		--arg apk "$apk_sha256" --arg certificate "$DAPP_CERTIFICATE_SHA256" \
		--arg mint "$DAPP_APP_MINT" --arg publisher "$DAPP_PUBLISHER" \
		'{package: $package, version_name: $version, version_code: $code, apk_sha256: $apk,
		  certificate_sha256: $certificate, app_mint: $mint, publisher: $publisher}' >"$work/release.json"
	# What the publisher prints comes from the portal, so it is never shown:
	# only this script's own messages reach the log.
	(
		cd "$work"
		printf '%s' "$api_key" | "$publisher_bin" \
			--api-key-stdin \
			--apk-file "$apk" \
			--whats-new "verily $app_version" \
			--keypair "$keypair" \
			--expect-release release.json \
			--idempotency-key "$key"
	) >"$secret_dir/publisher.log" 2>&1 || status=$?
	[ "$status" -eq 0 ] ||
		die "publication did not finish (exit $status); reconcile it in the publisher portal before any retry"
	check_submitted "$work" "$key" ||
		die "the publisher did not record this release as submitted; reconcile it before any retry"
	printf 'Submitted verily %s build %s for dApp Store review.\n' "$app_version" "$build_number"
}

dapp_main() {
	local command="${1:-}" expected_sha="" apk="" apk_sha256=""
	[ "$#" -eq 0 ] || shift
	while [ "$#" -gt 0 ]; do
		[ "$#" -ge 2 ] || die "$1 requires a value"
		case "$1" in
		--sha) expected_sha="$2" ;;
		--version) app_version="$2" ;;
		--build-number) build_number="$2" ;;
		--apk) apk="$2" ;;
		--apk-sha256) apk_sha256="$2" ;;
		*) die "unknown argument: $1" ;;
		esac
		shift 2
	done
	case "$command" in build | verify | submit) ;; *) die "usage: release.sh <build|verify|submit> [options]" ;; esac
	require_sha "$expected_sha"
	require_stable_version "$app_version"
	require_build_number "$build_number"
	[[ ${DAPP_CERTIFICATE_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || die "DAPP_CERTIFICATE_SHA256 is required"
	[ "${DAPP_PACKAGE:-}" = "$PACKAGE_ID" ] || die "DAPP_PACKAGE must be the listed package $PACKAGE_ID"
	if [ "$command" = build ]; then
		cmd_build_apk "$expected_sha"
		return
	fi
	[[ $apk_sha256 =~ ^[0-9a-f]{64}$ ]] || die "--apk-sha256 must be 64 lowercase hex digits"
	[ -f "$apk" ] && [ ! -L "$apk" ] || die "APK is missing: $apk"
	apk="$(cd "$(dirname "$apk")" && pwd)/$(basename "$apk")"
	[ "$(sha256_of "$apk")" = "$apk_sha256" ] || die "APK digest does not match the one the build recorded"
	new_secret_dir
	check_apk "$apk"
	[ "$command" = verify ] || cmd_submit "$expected_sha" "$apk" "$apk_sha256"
	build_succeeded=true
}

dapp_main "$@"
