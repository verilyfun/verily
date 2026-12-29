#!/usr/bin/env bash
# shellcheck disable=SC2016 # single-quoted jq programs use jq variables
# Decides whether a release needs a new APK in the Solana dApp Store, whether
# a pull request has to declare one, and whether the submit job may submit.
# Reads commits as git data and never checks them out or runs them: taplo turns
# their TOML into JSON and the rules in route.jq place each change, with
# Cargo's answer, from an isolated copy, for what the APK builds when a
# dependency change needs it (android_graph). Anything it cannot place fails
# closed. See docs/solana-dapp-store.md.
#
# usage: route.sh classify  --base <sha> --head <sha>
#        route.sh pr-gate   --base <sha> --head <sha>
#        route.sh plan      --candidate <sha> [--tag-hint <ref>] [--dry-run]
#        route.sh authorize --candidate <sha> --version <v> --build-number <n> --baseline <sha>
#                           --package <id> --certificate <hex> --mint <address> --publisher <address>
set -euo pipefail
# A failure inside $(...) must stop the script, or an unreadable ledger would
# read as an empty one.
shopt -s inherit_errexit
export LC_ALL=C

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="${VERILY_ROOT:-$(cd "$script_dir/../../.." && pwd)}"
listing="${VERILY_DAPP_LISTING:-$root/tool/store/solana/listing.json}"
taplo="${VERILY_TAPLO:-taplo}"
taplo_version=0.10.0
cargo="${VERILY_CARGO:-cargo}"
android_target=aarch64-linux-android
workflow_file=solana-dapp-store.yml
submit_job='Submit release to Solana dApp Store'
submit_step='Submit to Solana dApp Store'
address_pattern='^[1-9A-HJ-NP-Za-km-z]{32,44}$'
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

die() {
	printf '::error::solana-dapp-store: %s\n' "$*" >&2
	exit 1
}
note() { printf 'solana-dapp-store: %s\n' "$*" >&2; }
emit() {
	printf '%s=%s\n' "$1" "$2"
	if [ -n "${GITHUB_OUTPUT:-}" ]; then printf '%s=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"; fi
}
g() { git -C "$root" --literal-pathspecs "$@"; }
rules() { jq -L "$script_dir" "$@"; }

# jq's own message for an error() in route.jq, without its prefix.
jq_message() { sed -E -n 's/^jq: error \(at [^)]*\): //p' "$1" | head -n 1; }

require_commit() {
	[[ $1 =~ ^[0-9a-f]{40}$ ]] || die "expected a lowercase 40-character commit, got '$1'"
	g cat-file -e "$1^{commit}" 2>/dev/null || die "commit $1 is missing; fetch full history"
}

# A file's content at a commit; empty when the commit doesn't carry it.
show() {
	if [ -n "$(g ls-tree "$1" -- "$2")" ]; then g show "$1:$2"; fi
}

check_taplo() {
	[ "$("$taplo" --version 2>/dev/null || true)" = "taplo $taplo_version" ] ||
		die "taplo $taplo_version is required to read TOML; install it with tool/store/solana/install-taplo.sh"
}

# TOML file -> JSON file. taplo runs in an empty directory so no config applies.
toml_json() {
	local file="$1" label="$2" out="$3"
	(cd "$work/empty" && "$taplo" get -o json) <"$file" >"$out" 2>/dev/null || die "$label is not valid TOML"
}

# What route.jq needs from a commit, as one JSON file (cached per commit):
# every manifest by directory, the lockfile, leptoskit.toml, and the text of
# the two files that pin the APK's build tools. Symlinks read as missing.
snapshot() {
	local commit="$1" dir="$work/snapshots/$1" entry mode path name i=0
	local wanted=() manifests=() args=()
	if [ -f "$dir/side.json" ]; then
		printf '%s\n' "$dir/side.json"
		return
	fi
	mkdir -p "$dir/files"
	: >"$dir/dirs"
	g ls-tree -r -z "$commit" >"$dir/tree" || die "could not list $commit"
	while IFS= read -r -d '' entry; do
		mode="${entry%% *}"
		path="${entry#*$'\t'}"
		case "$mode" in 100644 | 100755) ;; *) continue ;; esac
		case "$path" in
		Cargo.lock | leptoskit.toml | Cargo.toml | */Cargo.toml | tool/store/android/install-tools.sh | .github/workflows/solana-dapp-store.yml)
			wanted+=("$path")
			;;
		esac
	done <"$dir/tree"
	if [ "${#wanted[@]}" -gt 0 ]; then
		g archive --format=tar "$commit" -- "${wanted[@]}" | tar -x -C "$dir/files" || die "could not read the manifests at $commit"
	fi
	for path in "${wanted[@]}"; do
		case "$path" in
		Cargo.lock) toml_json "$dir/files/$path" "Cargo.lock at $commit" "$dir/lock.json" ;;
		leptoskit.toml) toml_json "$dir/files/$path" "leptoskit.toml at $commit" "$dir/leptoskit.json" ;;
		Cargo.toml | */Cargo.toml)
			toml_json "$dir/files/$path" "$path at $commit" "$dir/manifest-$i.json"
			if [ "$path" = Cargo.toml ]; then printf '\0' >>"$dir/dirs"; else printf '%s\0' "${path%/Cargo.toml}" >>"$dir/dirs"; fi
			manifests+=("$dir/manifest-$i.json")
			i=$((i + 1))
			;;
		tool/store/android/install-tools.sh) args+=(--rawfile install "$dir/files/$path") ;;
		.github/workflows/solana-dapp-store.yml) args+=(--rawfile workflow "$dir/files/$path") ;;
		esac
	done
	for name in lock leptoskit; do
		if [ -f "$dir/$name.json" ]; then args+=(--slurpfile "$name" "$dir/$name.json"); else args+=(--argjson "$name" '[null]'); fi
	done
	[[ " ${wanted[*]} " == *" tool/store/android/install-tools.sh "* ]] || args+=(--argjson install null)
	[[ " ${wanted[*]} " == *" .github/workflows/solana-dapp-store.yml "* ]] || args+=(--argjson workflow null)
	jq -n --rawfile dirs "$dir/dirs" "${args[@]}" '
		{lock: $lock[0], leptoskit: $leptoskit[0], install: $install, workflow: $workflow,
		 manifests: ([($dirs | split("\u0000") | .[:-1]), [inputs]] | transpose | map({(.[0]): .[1]}) | add // {})}
	' "${manifests[@]}" >"$dir/side.json" </dev/null || die "could not read the manifests at $commit"
	printf '%s\n' "$dir/side.json"
}

# What Cargo builds the APK's native library from at a commit, as a JSON
# array of Cargo.lock keys (cached per commit): `cargo tree` for
# aarch64-linux-android with normal and build edges, so build scripts,
# proc-macros and their host dependencies count. A lockfile can't say which
# of its packages a target or a feature leaves out; only Cargo can.
#
# Cargo reads the commit's manifests and lockfile in a copy of its tree where
# every other file is empty and no .cargo/ or rust-toolchain file exists. It
# runs with no environment but its tools, certificates and proxy, an empty
# HOME and a fresh CARGO_HOME, so no credentials or configuration reach it,
# and git may not fetch at all. `cargo tree` runs no build script or
# proc-macro. It downloads only locked crates from crates.io, checked against
# their lockfile checksums, because graph_problem refuses any other source
# before Cargo starts.
android_graph() {
	local commit="$1" dir="$work/snapshots/$1" ws real entry mode path parent cargo_bin rustup_home name
	local dirs=() files=() vars=()
	if [ -f "$dir/android.json" ]; then
		printf '%s\n' "$dir/android.json"
		return
	fi
	cargo_bin="$(command -v "$cargo")" ||
		die "cargo is required to tell whether a dependency change reaches the Android app"
	ws="$dir/workspace"
	mkdir -p "$ws" "$work/cargo-home" "$work/cargo-tmp" "$work/home"
	while IFS= read -r -d '' entry; do
		mode="${entry%% *}"
		path="${entry#*$'\t'}"
		case "$mode" in 100644 | 100755) ;; *) continue ;; esac
		case "/$path" in */.cargo | */.cargo/* | */rust-toolchain | */rust-toolchain.toml) continue ;; esac
		files+=("$path")
		case "$path" in */*) dirs+=("$ws/${path%/*}") ;; esac
	done <"$dir/tree"
	[ "${#dirs[@]}" -eq 0 ] || mkdir -p -- "${dirs[@]}"
	for path in "${files[@]}"; do
		case "$path" in
		Cargo.lock | Cargo.toml | */Cargo.toml) cp "$dir/files/$path" "$ws/$path" ;;
		*) : >"$ws/$path" ;;
		esac
	done
	real="$(cd "$ws" && pwd -P)"
	# Cargo looks for configuration and a workspace root above it too.
	parent="$real"
	while [ "$parent" != / ]; do
		parent="$(dirname "$parent")"
		[ ! -e "$parent/.cargo" ] && [ ! -e "$parent/Cargo.toml" ] ||
			die "Cargo would read $parent; set TMPDIR to a directory outside any Cargo project"
	done
	[ -f "$work/cargo-home/config.toml" ] || printf '%s\n' '[net]' 'git-fetch-with-cli = true' 'retry = 2' \
		'[http]' 'timeout = 60' >"$work/cargo-home/config.toml"
	vars=(PATH="$PATH" HOME="$work/home" CARGO_HOME="$work/cargo-home" TMPDIR="$work/cargo-tmp" LC_ALL=C
		GIT_ALLOW_PROTOCOL=none GIT_CONFIG_NOSYSTEM=1 RUSTUP_AUTO_INSTALL=0)
	# A rustup proxy finds its toolchains here, not under the empty HOME.
	rustup_home="${RUSTUP_HOME:-${HOME:-/nonexistent}/.rustup}"
	[ ! -d "$rustup_home" ] || vars+=(RUSTUP_HOME="$rustup_home")
	for name in RUSTUP_TOOLCHAIN SSL_CERT_FILE SSL_CERT_DIR NIX_SSL_CERT_FILE \
		https_proxy HTTPS_PROXY http_proxy HTTP_PROXY no_proxy NO_PROXY; do
		if [ -n "${!name:-}" ]; then vars+=("$name=${!name}"); fi
	done
	(cd "$real" && env -i "${vars[@]}" "$cargo_bin" tree --locked --quiet --color never \
		--target "$android_target" --package verily_kit_android --edges normal,build \
		--prefix none --format '{p}') >"$dir/android.txt" 2>"$dir/android.err" ||
		die "Cargo could not resolve what the Android app builds at $commit; nothing is placed without it"
	rules -nr --slurpfile side "$dir/side.json" --rawfile tree "$dir/android.txt" --arg root "$real" \
		'include "route"; $tree | graph_keys($side[0].lock | lock_index; $root)' >"$dir/android.json" 2>"$dir/graph.err" ||
		die "could not read what Cargo builds for the Android app at $commit: $(jq_message "$dir/graph.err")"
	printf '%s\n' "$dir/android.json"
}

# Cargo may start only once neither commit names a source outside crates.io
# and the repository.
require_crates_io() {
	local commit dir problem
	for commit; do
		dir="$work/snapshots/$commit"
		problem="$(rules -nr --slurpfile side "$dir/side.json" 'include "route"; $side[0] | graph_problem' 2>"$dir/graph.err")" ||
			die "could not check the manifests at $commit: $(jq_message "$dir/graph.err")"
		[ -z "$problem" ] ||
			die "cannot ask Cargo what the Android app builds at $commit without fetching from outside crates.io: $problem"
	done
}

# Prints "<class><TAB><path>" for every path that differs. Cargo is asked only
# when route.jq says the change needs it.
classify() {
	local base="$1" head="$2" before after paths placed before_graph after_graph
	require_commit "$base"
	require_commit "$head"
	before="$(snapshot "$base")"
	after="$(snapshot "$head")"
	paths="$(mktemp "$work/paths.XXXXXXXX")"
	g diff --name-only --no-renames -z "$base" "$head" >"$paths" || die "could not compare $base with $head"
	placed="$(place "$base" "$head" "$paths" --slurpfile base "$before" --slurpfile head "$after" \
		--argjson before_graph null --argjson after_graph null)"
	if [ "$placed" = graph ]; then
		require_crates_io "$base" "$head"
		before_graph="$(android_graph "$base")"
		after_graph="$(android_graph "$head")"
		placed="$(place "$base" "$head" "$paths" --slurpfile base "$before" --slurpfile head "$after" \
			--slurpfile before_graph "$before_graph" --slurpfile after_graph "$after_graph")"
	fi
	[ -z "$placed" ] || printf '%s\n' "$placed"
}
place() {
	local base="$1" head="$2" paths="$3"
	shift 3
	rules -nr --rawfile paths "$paths" "$@" \
		'include "route"; classify($base[0]; $head[0]; $paths;
			if $before_graph == null then null else {base: $before_graph[0], head: $after_graph[0]} end)' 2>"$paths.err" ||
		die "could not place the changes from $base to $head: $(jq_message "$paths.err")"
}

# Unknown beats everything: a release that can't be placed is never published.
route_of() {
	local lines="$1" class
	for class in unknown native guest; do
		if grep -q "^$class"$'\t' <<<"$lines"; then
			echo "$class"
			return
		fi
	done
	echo skip
}

paths_of() { sed -n "s/^$1"$'\t'"//p" <<<"$2" | paste -sd' ' -; }

# The package a changeset must name: the root Cargo package, whose version is
# the app's (tool/store/check_release_version.sh).
root_package() {
	local side name
	side="$(snapshot "$1")"
	name="$(rules -nr --slurpfile side "$side" '$side[0].manifests[""].package.name // empty')"
	[[ $name =~ ^[A-Za-z0-9_-]+$ ]] || die "the root Cargo.toml at $1 names no package"
	printf '%s\n' "$name"
}

# Whether base..head adds a changeset, not one it edits or one that repeats a
# note already present at base, whose frontmatter is complete and gives the
# root package a major bump.
declares_breaking() {
	local base="$1" head="$2" package path blob problem old added
	package="$(root_package "$head")"
	old="$(g ls-tree -r "$base" -- .changeset | awk '{print $3}')" || die "could not list the changesets at $base"
	added="$(mktemp "$work/added.XXXXXXXX")"
	g diff --name-only --no-renames -z --diff-filter=A "$base" "$head" -- .changeset >"$added" ||
		die "could not list the changesets $head adds"
	while IFS= read -r -d '' path; do
		[[ $path =~ ^\.changeset/[^/[:cntrl:]]+\.md$ ]] && [ "$path" != .changeset/README.md ] || continue
		blob="$(g rev-parse --verify -q "$head:$path")" || continue
		if grep -Fxq -- "$blob" <<<"$old"; then
			note "$path repeats a changeset from before $base"
			continue
		fi
		problem="$(g cat-file blob "$blob" | rules -Rsr --arg package "$package" 'include "route"; changeset_problem($package)')" ||
			die "could not read $path"
		if [ -z "$problem" ]; then return 0; fi
		note "$path does not declare a breaking change: $problem"
	done <"$added"
	return 1
}

cmd_pr_gate() {
	local base="$1" head="$2" merge_base lines unknown
	require_commit "$base"
	require_commit "$head"
	merge_base="$(g merge-base "$base" "$head")" || die "no common ancestor of $base and $head"
	lines="$(classify "$merge_base" "$head")"
	[ -z "$lines" ] || printf '%s\n' "$lines"
	unknown="$(paths_of unknown "$lines")"
	[ -z "$unknown" ] ||
		die "cannot tell whether these reach the Android app: $unknown. The base decides, so add a rule for them to tool/store/solana/route.jq in a pull request of its own first"
	if [ "$(route_of "$lines")" != native ]; then
		echo 'No native Android changes.'
		return
	fi
	declares_breaking "$merge_base" "$head" ||
		die "native Android changes need a new changeset under .changeset/ that gives $(root_package "$head") a major bump (see docs/solana-dapp-store.md)"
	echo 'A new breaking changeset declares the native Android changes.'
}

# Whether a version breaks compatibility with the shipped one under Cargo's
# SemVer rule, which this repository's versions follow: the leftmost non-zero
# component changes.
breaks_from() {
	local old="$1" new="$2" old_major old_minor old_patch new_major new_minor new_patch
	IFS=. read -r old_major old_minor old_patch <<<"$old"
	IFS=. read -r new_major new_minor new_patch <<<"$new"
	if [ "$old_major" -gt 0 ]; then
		[ "$new_major" -gt "$old_major" ]
	elif [ "$old_minor" -gt 0 ]; then
		[ "$new_major" -gt 0 ] || [ "$new_minor" -gt "$old_minor" ]
	else
		[ "$new_major" -gt 0 ] || [ "$new_minor" -gt 0 ] || [ "$new_patch" -gt "$old_patch" ]
	fi
}

# Native changes reach a release only with the intent that declared them:
# each commit on main since the shipped APK that changes the app must add its
# own breaking changeset, exactly as the pull request gate asked, and the
# release version must make that break.
require_declared() {
	local shipped="$1" version="$2" commits commit parent lines native=0 metadata shipped_version
	commits="$(g rev-list --first-parent --reverse "$shipped_source..$candidate_source")" ||
		die "could not list the commits since $shipped"
	while read -r commit; do
		[ -n "$commit" ] || continue
		parent="$(g rev-parse --verify -q "$commit^1")" || die "$commit has no parent"
		lines="$(classify "$parent" "$commit")"
		case "$(route_of "$lines")" in native | unknown) ;; *) continue ;; esac
		native=$((native + 1))
		declares_breaking "$parent" "$commit" ||
			die "$commit changes the native Android app without adding a changeset that gives $(root_package "$commit") a major bump; nothing is submitted for it"
	done <<<"$commits"
	[ "$native" -gt 0 ] || die "no commit since $shipped carries the native changes, so none declares them"
	metadata="$(metadata_at "$shipped")"
	read -r shipped_version _ <<<"$metadata"
	breaks_from "$shipped_version" "$version" ||
		die "version $version keeps compatibility with the shipped $shipped_version, so the declared breaking change was not released"
}

load_listing() {
	[ -f "$listing" ] || die "listing configuration is missing"
	jq -es '
		length == 1 and (.[0] | type == "object" and
		keys == ["app_mint","certificate_sha256","enabled","ledger_from_run","package","publisher","reconciled","shipped_sha"]
		and (.enabled | type) == "boolean"
		and ([.app_mint, .certificate_sha256, .publisher, .shipped_sha] | all(type == "string"))
		and (.package | type == "string" and test("^[a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)+$"))
		and (.ledger_from_run | type == "number" and . == floor and . >= 1)
		and (.reconciled | type == "array" and (unique | length) == length and all(
			type == "object" and keys == ["run_attempt","run_id","sha"]
			and (.sha | type == "string" and test("^[0-9a-f]{40}$"))
			and (.run_id | type == "number" and . == floor and . >= 1)
			and (.run_attempt | type == "number" and . == floor and . >= 1))))
	' "$listing" >/dev/null || die "listing configuration is malformed"
}
field() { jq -r ".$1" "$listing"; }

require_enabled_listing() {
	require_commit "$(field shipped_sha)"
	[[ $(field certificate_sha256) =~ ^[0-9a-f]{64}$ ]] || die "certificate_sha256 must be 64 lowercase hex digits"
	local name
	for name in app_mint publisher; do
		[[ $(field "$name") =~ $address_pattern ]] || die "$name must be a base58 address"
	done
}

# The commit on main whose code a release ships: the release itself, or the one
# a graduated release was cut from, which never lands on main. Like every script
# here, trusted main's own copy decides.
source_of() {
	local source
	source="$(cd "$root" && bash tool/release_source.sh "$1")" || return 1
	[[ $source =~ ^[0-9a-f]{40}$ ]] || die "tool/release_source.sh named no commit for $1"
	printf '%s\n' "$source"
}

# Whether a release is the second one or came before it. Two graduated releases
# are no ancestors of each other, so the commits they ship decide.
behind() {
	local older newer
	g cat-file -e "$1^{commit}" 2>/dev/null || return 1
	if g merge-base --is-ancestor "$1" "$2"; then return 0; fi
	older="$(source_of "$1" 2>/dev/null)" && newer="$(source_of "$2")" || return 1
	[ "$older" != "$newer" ] && g merge-base --is-ancestor "$older" "$newer"
}

# Every submit step that ever started, as "<run> <attempt> <conclusion> <sha>".
# Run history is the ledger, so a failed or half-finished attempt counts. A
# step that hasn't started, such as the submit step after the check that is
# reading this, has no started_at and a pending, queued or null status.
attempts() {
	local repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}" runs list id latest status conclusion sha jobs found attempt result
	runs="$(gh api --paginate --slurp "repos/$repo/actions/workflows/$workflow_file/runs?per_page=100")" ||
		die "could not list earlier publication runs"
	list="$(rules -sr --argjson floor "$(field ledger_from_run)" --arg candidate "$1" \
		'include "route"; run_list($floor; $candidate)' 2>"$work/runs.err" <<<"$runs")" ||
		die "invalid publication run history: $(jq_message "$work/runs.err")"
	while read -r id latest status conclusion sha; do
		[ -n "$id" ] || continue
		jobs="$(gh api --paginate --slurp "repos/$repo/actions/runs/$id/jobs?filter=all&per_page=100")" ||
			die "could not list jobs of publication run $id"
		found="$(rules -sr --argjson attempts "$latest" --arg status "$status" --arg conclusion "$conclusion" \
			--arg job "$submit_job" --arg step "$submit_step" \
			'include "route"; submissions($attempts; $status; $conclusion; $job; $step)' 2>"$work/jobs.err" <<<"$jobs")" ||
			die "invalid job list for publication run $id: $(jq_message "$work/jobs.err")"
		while read -r attempt result; do
			[ -z "$attempt" ] || printf '%s %s %s %s\n' "$id" "$attempt" "$result" "$sha"
		done <<<"$found"
	done <<<"$list"
}

# proceed=false when this commit was already submitted. A success always
# stops another submission: of this commit, by skipping it, and of any other
# commit not yet recorded as shipped, by failing. An attempt that started and
# didn't succeed may have reached the store, so it fails the release until the
# listing reconciles that run attempt. Nothing retries on its own.
ledger() {
	local candidate="$1" shipped history run attempt conclusion sha done_already=false used=" " entry
	shipped="$(field shipped_sha)"
	history="$(attempts "$candidate")"
	while read -r run attempt conclusion sha; do
		[ -n "$run" ] || continue
		if behind "$sha" "$shipped"; then continue; fi
		if [ "$conclusion" = success ]; then
			if [ "$sha" = "$candidate" ]; then
				done_already=true
				continue
			fi
			die "run $run attempt $attempt submitted $sha, which is not recorded as shipped. Once the store approves it, set shipped_sha to it"
		fi
		if jq -e --arg sha "$sha" --argjson run "$run" --argjson attempt "$attempt" \
			'any(.reconciled[]; . == {sha: $sha, run_id: $run, run_attempt: $attempt})' "$listing" >/dev/null; then
			used+="$sha:$run:$attempt "
			continue
		fi
		die "run $run attempt $attempt started submitting $sha and ended $conclusion; it is never retried on its own. Check the publisher portal and the recorded signature, then finish it or reconcile exactly that run attempt (see docs/solana-dapp-store.md)"
	done <<<"$history"
	# A reconciliation that names no failed attempt is stale or a mistake.
	while read -r entry; do
		[ -n "$entry" ] || continue
		sha="${entry%%:*}"
		if behind "$sha" "$shipped"; then continue; fi
		[[ $used == *" $entry "* ]] ||
			die "reconciled $entry names no failed submission attempt in the run history"
	done < <(jq -r '.reconciled[] | "\(.sha):\(.run_id):\(.run_attempt)"' "$listing")
	if [ "$done_already" = true ]; then
		note "$candidate was already submitted; not submitting it twice"
		echo false
	else
		echo true
	fi
}

metadata_at() {
	local dir file
	dir="$(mktemp -d "$work/metadata.XXXXXXXX")"
	for file in Cargo.toml Cargo.lock leptoskit.toml build.json; do
		show "$1" "$file" >"$dir/$file"
	done
	bash "$root/tool/store/check_release_version.sh" --root "$dir" --format values ||
		die "release version metadata at $1 is inconsistent"
}

stop() {
	note "$2"
	emit publish false
	emit route "$1"
}

# Facts about a release that plan and authorize both check, set as globals:
# release_version first, then release_route.
version="" build="" route="" lines="" candidate_source="" shipped_source=""
release_version() {
	local candidate="$1" shipped="$2" metadata
	candidate_source="$(source_of "$candidate")" || die "$candidate is not on origin/main, and no release cut of it"
	shipped_source="$(source_of "$shipped")" || die "shipped_sha is not on origin/main, and no release cut of it"
	metadata="$(metadata_at "$candidate")"
	read -r version build <<<"$metadata"
}

release_route() {
	local candidate="$1" shipped="$2" side package metadata shipped_build
	if behind "$candidate" "$shipped"; then
		route=shipped
		return
	fi
	g merge-base --is-ancestor "$shipped_source" "$candidate_source" ||
		die "$candidate doesn't contain the code of shipped_sha"
	side="$(snapshot "$candidate")"
	package="$(rules -nr --slurpfile side "$side" '$side[0].leptoskit.native.package_id // empty')"
	[ "$package" = "$(field package)" ] || die "leptoskit.toml at $candidate builds ${package:-no package}, not the listed $(field package)"
	lines="$(classify "$shipped" "$candidate")"
	[ -z "$lines" ] || printf '%s\n' "$lines" >&2
	route="$(route_of "$lines")"
	[ "$route" != unknown ] ||
		die "cannot place: $(paths_of unknown "$lines"). Nothing is published until route.jq covers them"
	[ "$route" = native ] || return 0
	require_declared "$shipped" "$version"
	metadata="$(metadata_at "$shipped")"
	read -r _ shipped_build <<<"$metadata"
	[ "$build" -gt "$shipped_build" ] || die "build $build does not exceed the shipped build $shipped_build"
}

require_published() {
	local candidate="$1" tag="v$2" release
	[ "$(g rev-parse -q --verify "refs/tags/$tag^{commit}" || true)" = "$candidate" ] ||
		die "tag $tag does not point to $candidate"
	release="$(gh api "repos/${GITHUB_REPOSITORY:?}/releases/tags/$tag")" ||
		die "could not query the published release $tag"
	jq -e --arg tag "$tag" '.tag_name == $tag and .draft == false and .prerelease == false
		and (.published_at | type == "string" and length > 0)' <<<"$release" >/dev/null ||
		die "release $tag must be published, non-draft and non-prerelease"
}

cmd_plan() {
	local candidate="$1" tag_hint="$2" dry_run="$3" shipped proceed
	load_listing
	require_commit "$candidate"
	if [ "$(field enabled)" != true ]; then
		stop disabled "publishing is disabled until the first listing is configured"
		return
	fi
	check_taplo
	require_enabled_listing
	shipped="$(field shipped_sha)"
	release_version "$candidate" "$shipped"
	if [ -n "$tag_hint" ] && [ "${tag_hint#refs/tags/}" != "v$version" ]; then
		stop skip "the release run is not for v$version"
		return
	fi
	release_route "$candidate" "$shipped"
	case "$route" in
	shipped)
		stop skip "$candidate is already shipped, or a newer one is"
		return
		;;
	guest)
		# Not delivered: LeptosKit's strict CodePush tracks exclude every store.
		printf '::warning::%s\n' "Interface changes since the shipped APK have not reached dApp Store users. CodePush strict tracks exclude stores, so they wait for the next native release." >&2
		stop guest "nothing submitted: no native change since the shipped APK"
		return
		;;
	skip)
		stop skip "nothing submitted: nothing in the Android app changed since the shipped APK"
		return
		;;
	esac

	if [ "$dry_run" != true ]; then
		require_published "$candidate" "$version"
		proceed="$(ledger "$candidate")"
		if [ "$proceed" != true ]; then
			stop duplicate "already submitted"
			return
		fi
		bash "$root/tool/store/check_signing_readiness.sh" "$candidate_source" >&2 ||
			die "signing readiness did not succeed for $candidate"
		emit publish true
	else
		note "dry run: nothing is signed or submitted"
		emit publish false
	fi
	emit route native
	emit sha "$candidate"
	emit version "$version"
	emit build_number "$build"
	emit baseline "$shipped"
	emit package "$(field package)"
	emit certificate_sha256 "$(field certificate_sha256)"
	emit app_mint "$(field app_mint)"
	emit publisher "$(field publisher)"
}

# Asked by the submit job just before it submits, with what the plan decided.
# Trusted main's listing and rules decide again: the listing, its package,
# baseline, signing certificate, mint and publisher must still be the planned
# ones, the release must still be a declared native one, and the ledger must
# still allow it.
cmd_authorize() {
	local candidate="$1" want_version="$2" want_build="$3" baseline="$4" package="$5" certificate="$6" mint="$7" publisher="$8"
	local shipped name want have proceed
	load_listing
	require_commit "$candidate"
	if [ "$(field enabled)" != true ]; then
		note "publishing is disabled"
		emit proceed false
		return
	fi
	check_taplo
	require_enabled_listing
	shipped="$(field shipped_sha)"
	if behind "$candidate" "$shipped"; then
		note "$candidate is already shipped, or a newer one is"
		emit proceed false
		return
	fi
	for name in baseline package certificate mint publisher; do
		case "$name" in
		baseline) want="$baseline" have="$shipped" ;;
		package) want="$package" have="$(field package)" ;;
		certificate) want="$certificate" have="$(field certificate_sha256)" ;;
		mint) want="$mint" have="$(field app_mint)" ;;
		publisher) want="$publisher" have="$(field publisher)" ;;
		esac
		[ "$want" = "$have" ] || die "the listing's $name changed since the plan; run the release again"
	done
	release_version "$candidate" "$shipped"
	release_route "$candidate" "$shipped"
	[ "$route" = native ] || die "$candidate no longer needs a native release ($route)"
	[ "$version" = "$want_version" ] && [ "$build" = "$want_build" ] ||
		die "$candidate is version $version build $build, not the planned $want_version build $want_build"
	require_published "$candidate" "$version"
	proceed="$(ledger "$candidate")"
	emit proceed "$proceed"
}

main() {
	local command="${1:-}" base="" head="" candidate="" tag_hint="" dry_run=false
	local version_arg="" build_arg="" baseline="" package="" certificate="" mint="" publisher=""
	[ "$#" -eq 0 ] || shift
	while [ "$#" -gt 0 ]; do
		case "$1" in
		--dry-run)
			dry_run=true
			shift
			continue
			;;
		--base | --head | --candidate | --tag-hint | --version | --build-number | --baseline | --package | \
			--certificate | --mint | --publisher) [ "$#" -ge 2 ] || die "$1 requires a value" ;;
		*) die "unknown argument: $1" ;;
		esac
		case "$1" in
		--base) base="$2" ;;
		--head) head="$2" ;;
		--candidate) candidate="$2" ;;
		--tag-hint) tag_hint="$2" ;;
		--version) version_arg="$2" ;;
		--build-number) build_arg="$2" ;;
		--baseline) baseline="$2" ;;
		--package) package="$2" ;;
		--certificate) certificate="$2" ;;
		--mint) mint="$2" ;;
		--publisher) publisher="$2" ;;
		esac
		shift 2
	done
	mkdir -p "$work/empty"
	case "$command" in
	classify)
		check_taplo
		local placed
		placed="$(classify "$base" "$head")"
		[ -z "$placed" ] || printf '%s\n' "$placed"
		printf 'route=%s\n' "$(route_of "$placed")"
		;;
	pr-gate)
		check_taplo
		cmd_pr_gate "$base" "$head"
		;;
	plan) cmd_plan "$candidate" "$tag_hint" "$dry_run" ;;
	authorize)
		cmd_authorize "$candidate" "$version_arg" "$build_arg" "$baseline" "$package" "$certificate" "$mint" "$publisher"
		;;
	*) die "usage: route.sh <classify|pr-gate|plan|authorize> [options]" ;;
	esac
}

main "$@"
