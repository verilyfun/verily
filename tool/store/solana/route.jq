# Rules for tool/store/solana/route.sh, which loads this file with
# `jq -L tool/store/solana 'include "route"; ...'`. Everything here reads JSON
# that taplo made from TOML at two commits, raw file text, what `cargo tree`
# printed and GitHub's run history. Nothing from the repository runs. See
# docs/solana-dapp-store.md.

# The packages the APK's native library and its interface bundle are built from.
def native_root: "verily_kit_android";
def guest_root: "verily_app";

def rank: {"unrelated": 0, "guest": 1, "native": 2, "unknown": 3}[.];
def worst: if length == 0 then "unrelated" else max_by(rank) end;

# fnmatch-style globs, where `*` also crosses `/`.
def glob_regex: "^" + (gsub("(?<c>[.+^$(){}|\\[\\]\\\\])"; "\\\(.c)") | gsub("\\*"; ".*") | gsub("\\?"; ".")) + "$";
def matches($globs): . as $path | any($globs[]; . as $glob | $path | test($glob | glob_regex));

def not_shipped: ["android/app/src/androidTest/*", "android/app/src/debug/*"];
# Everything else inside a crate the native library links is native.
def not_linked: ["tests/*", "benches/*", "examples/*", "apple/*", "apple-tests/*", "Package.swift"];
# For paths outside those crates. First match wins.
def rules: [
	# How Cargo builds the library, the launcher icon source and the bundled fonts.
	["native", ["rust-toolchain.toml", ".cargo/*", "android/*", "brand/verily-app-icon*", "assets/fonts/*"]],
	["unrelated", [".changeset/*", ".github/*", "docs/*", "templates/*", "tests/*", "*/tests/*",
		"tool/*", "brand/*", "docker/*", "build.json", "devenv.*", "dprint.json",
		"mdt.toml", "monochange.toml", ".monochange/*", "monosecret.toml", "rustfmt.toml",
		"Dockerfile", "docker-compose.yaml", ".gitignore", ".editorconfig", ".gitleaks.toml", ".dockerignore",
		".leptoskitignore", ".env.example", "ios/*", "macos/*", "linux/*", "windows/*",
		"web/*", "verily_site/*", "programs/*", "src/*", "verily_backend/*",
		"verily_rewards/*", "verily_verification/*", "assets/favicon.svg"]],
	["guest", ["verily_app/*", "verily_api/*", "verily_shared/*", "verily_ink/*", "assets/app.css"]]
];
def leptoskit_tables: {
	"app": "native", "native": "native", "codepush": "native", "theme": "native", "build": "native",
	"l10n": "guest", "plugins": "guest",
	"serve": "unrelated", "db": "unrelated", "auth": "unrelated", "mcp": "unrelated",
	"cloud": "unrelated", "lint": "unrelated"
};
def crate_tables: ["package", "lib", "bin", "example", "test", "bench", "dependencies",
	"dev-dependencies", "build-dependencies", "target", "features", "lints", "badges"];
def descriptive: ["authors", "categories", "description", "documentation", "homepage", "keywords",
	"license", "license-file", "publish", "readme", "repository", "rust-version"];

# The tool pins the dApp Store APK is built with. Other edits to these files
# (comments, logging, other jobs, the Play release's own pins) are not the app.
def install_tools: "tool/store/android/install-tools.sh";
def store_workflow: ".github/workflows/solana-dapp-store.yml";
def native_pin_names: "^(LEPTOSKIT|ANDROID|GRADLE|BUNDLETOOL|NDK|JAVA|RUST|RUSTUP|CARGO)_";
def guest_pin_names: "^(BINARYEN|WASM)_";

def table:
	if . == null then {} elif type == "object" then . else error("a manifest entry that should be a table is not one") end;
def changed($before; $after):
	($before | table) as $b | ($after | table) as $a | [$b + $a | keys[] | select($b[.] != $a[.])];

# Every release bumps these, and a release bump is metadata.
def without_versions:
	(if (.package | type) == "object" then .package |= del(.version) else . end)
	| if (.workspace | type) == "object" and (.workspace.package | type) == "object"
	  then .workspace.package |= del(.version) else . end;

# Cargo.lock --------------------------------------------------------------

def lock_index:
	[(.package // [])[] | . + {key: "\(.name) \(.version) \(.source // "")"}] as $packages
	| {byname: (reduce $packages[] as $p ({}; .[$p.name] += [$p])),
	   bykey: (reduce $packages[] as $p ({}; .[$p.key] = $p))};

# Cargo writes "name", "name version" or "name version (source)".
def resolve($index):
	. as $spec
	| (capture("^(?<name>[^ ]+)(?: (?<version>[^ ]+))?(?: \\((?<source>.*)\\))?$")
	   // error("Cargo.lock does not resolve '\($spec)' to one package")) as $s
	| [($index.byname[$s.name] // [])[]
	   | select(($s.version == null or .version == $s.version) and ($s.source == null or (.source // "") == $s.source))]
	| if length == 1 then .[0].key else error("Cargo.lock does not resolve '\($spec)' to one package") end;

def closure($index; $root):
	{seen: {}, queue: [$root | resolve($index)]}
	| until(.queue | length == 0;
		.queue[0] as $key
		| .queue |= .[1:]
		| if .seen[$key] then .
		  else .seen[$key] = true | .queue += [($index.bykey[$key].dependencies // [])[] | resolve($index)]
		  end)
	| .seen | keys;

# A workspace package has no source and carries the release version.
def ident($index): $index.bykey[.] as $p | if ($p.source // "") != "" then . else "\($p.name) * " end;
def fingerprint($index; $keys):
	[$keys[] | $index.bykey[.] as $p
	 | [ident($index), ($p.checksum // null),
	    ([($p.dependencies // [])[] | resolve($index) | ident($index)] | unique)]]
	| unique;
# The same, counting only dependencies inside $keys.
def fingerprint_within($index; $keys):
	(reduce $keys[] as $k ({}; .[$k] = true)) as $in
	| [$keys[] | $index.bykey[.] as $p
	   | [ident($index), ($p.checksum // null),
	      ([($p.dependencies // [])[] | resolve($index) | select($in[.]) | ident($index)] | unique)]]
	| unique;
def names_of($index; $keys): reduce ($keys[] | $index.bykey[.].name) as $n ({}; .[$n] = true);

# The lockfile closures at both commits. A closure crosses every target and
# feature, so it holds more than the APK builds.
def lock_closures($base; $head):
	if $base.lock == null or $head.lock == null then error("Cargo.lock is missing") else . end
	| ($base.lock == $head.lock) as $same
	| ($base.lock | lock_index) as $bi
	| (if $same then $bi else $head.lock | lock_index end) as $hi
	| [closure($bi; native_root), closure($bi; guest_root)] as [$bn, $bg]
	| (if $same then [$bn, $bg] else [closure($hi; native_root), closure($hi; guest_root)] end) as [$hn, $hg]
	| {same: $same, base: $bi, head: $hi, native: [$bn, $hn], guest: [$bg, $hg],
	   native_changed: (($same | not) and fingerprint($bi; $bn) != fingerprint($hi; $hn))};

# The packages changed [workspace.dependencies] entries name.
def workspace_dependency_changes($base; $head):
	($base.manifests[""] | table | .workspace | table | .dependencies | table) as $bd
	| ($head.manifests[""] | table | .workspace | table | .dependencies | table) as $ad
	| [changed($bd; $ad)[] as $dep | $bd[$dep], $ad[$dep] | if type == "object" then (.package // $dep) else $dep end]
	| unique;

# The Android graph ---------------------------------------------------------

# Whether placing these changes needs what Cargo builds for the APK: a
# Cargo.lock change inside the library's lockfile closure, or a
# [workspace.dependencies] entry naming a package in it.
def needs_graph($c; $base; $head; $list):
	(any($list[]; . == "Cargo.lock") and $c.native_changed)
	or (any($list[]; . == "Cargo.toml") and $base.manifests[""] != null and $head.manifests[""] != null
	    and ((names_of($c.base; $c.native[0]) + names_of($c.head; $c.native[1])) as $native
	         | any(workspace_dependency_changes($base; $head)[]; $native[.])));

def crates_io: "registry+https://github.com/rust-lang/crates.io-index";
def dependency_tables: .dependencies, .["dev-dependencies"], .dev_dependencies, .["build-dependencies"], .build_dependencies;

# Why Cargo can't resolve a commit's workspace from crates.io and the
# repository alone, or nothing when it can. Cargo would fetch a git
# repository, another registry or the target of a patch before it checks the
# lockfile, so none may be named, and a member can't name a workspace root
# elsewhere. Nested workspaces (such as programs/) are not this one.
def graph_problem:
	. as $side
	| ([$side.manifests | to_entries[] | select(.key != "" and (.value.workspace != null)) | .key]) as $nested
	| [($side.lock.package // [])[] | select((.source // crates_io) != crates_io)
	   | "Cargo.lock locks \(.name | @json) from \(.source | @json)"]
	  + [$side.manifests | to_entries[]
	     | .key as $dir
	     | select(any($nested[]; $dir == . or ($dir | startswith(. + "/"))) | not)
	     | (if $dir == "" then "Cargo.toml" else "\($dir)/Cargo.toml" end) as $file
	     | .value
	     | (if (.package | table | .workspace) != null then "\($file) names its workspace root" else empty end),
	       ((.patch | table | keys - ["crates-io"])[] | "\($file) patches \(@json)"),
	       ((dependency_tables, ((.target | table)[] | table | dependency_tables),
	         (.workspace | table | .dependencies), ((.patch | table)[]), .replace)
	        | table | to_entries[] | select(.value | type == "object" and (has("git") or has("registry") or has("registry-index")))
	        | "\($file) fetches \(.key | @json) from a git repository or another registry")]
	| first(.[]) // empty;

# The packages `cargo tree` printed, as lockfile keys. A package from the
# repository carries its directory, which must be inside $root, the
# extracted workspace; anything else is from crates.io.
def graph_keys($index; $root):
	[split("\n")[] | select(length > 0)
	 | (capture("^(?<name>[A-Za-z0-9_-]+) v(?<version>[0-9A-Za-z.+-]+)(?<notes>(?: \\([^()]+\\))*)$")
	    // error("cargo printed a line that is not a package")) as $line
	 | [$line.notes | scan("\\(([^()]+)\\)") | .[0] | select(IN("*", "proc-macro") | not)] as $from
	 | (if $from == [] then crates_io
	    elif ($from | length) == 1 and ($from[0] | . == $root or startswith($root + "/")) then ""
	    else error("cargo printed a package from neither crates.io nor the repository") end) as $source
	 | "\($line.name) \($line.version) \($source)"
	 | if $index.bykey[.] == null then error("cargo printed a package Cargo.lock doesn't lock") else . end]
	| unique
	| if any(.[]; . == (native_root | resolve($index))) then . else error("cargo did not print \(native_root)") end;

# Pins ------------------------------------------------------------------

def lines_of: split("\n") | map(sub("\r$"; ""));

# Shell assignments of pinned tools, with the lines of any array they open.
def shell_pins:
	"^\\s*(export\\s+|readonly\\s+|local\\s+|declare\\s+(-[A-Za-z]+\\s+)*)?(?<name>[A-Z][A-Z0-9_]*)=" as $assign
	| reduce lines_of[] as $line ({native: [], guest: [], open: null};
		if .open != null then
			.[.open] += [$line] | (if $line | test("^\\s*\\)") then .open = null else . end)
		elif $line | test($assign) then
			($line | capture($assign).name) as $name
			| (if $name | test(native_pin_names) then "native" elif $name | test(guest_pin_names) then "guest" else null end) as $class
			| if $class == null then .
			  else .[$class] += [$line] | (if $line | test("=\\([^)]*$") then .open = $class else . end)
			  end
		else . end)
	| del(.open);

# The lines of the dApp Store workflow that choose the APK build's runner,
# toolchain and environment: the build-apk job's, and workflow-wide env.
def workflow_pins:
	"^\\s*(- )?(runs-on|toolchain|targets|components|java-version|distribution):|^\\s*(- )?uses: (dtolnay/rust-toolchain|actions/setup-java|android-actions/setup-android|nttld/setup-ndk)@|^\\s*(RUSTFLAGS|RUSTDOCFLAGS|RUSTC_[A-Z0-9_]*|RUSTUP_[A-Z0-9_]*|CARGO_[A-Z0-9_]*|ANDROID_[A-Z0-9_]*|NDK_[A-Z0-9_]*|LEPTOSKIT_[A-Z0-9_]*|JAVA_[A-Z0-9_]*|GRADLE_[A-Z0-9_]*):" as $pin
	| reduce lines_of[] as $line ({section: null, native: [], guest: []};
		if $line | test("^[^\\s#]") then .section = (if $line | test("^env:") then "env" else null end)
		elif ($line | test("^  [^\\s#]")) and .section != "env" then
			.section = (if $line | test("^  build-apk:\\s*(#.*)?$") then "build" else null end)
		else . end
		| if (.section == "env" and ($line | test("^\\s+[^\\s#]"))) or (.section == "build" and ($line | test($pin)))
		  then .native += [$line] else . end)
	| del(.section);

# A file that is missing at either commit can't have built the shipped APK
# with these pins, or can't build one at all, so only an edit counts.
def pin_class($before; $after; f):
	if $before == null or $after == null then "unrelated"
	else ($before | f) as $b | ($after | f) as $a
	| if $b.native != $a.native then "native" elif $b.guest != $a.guest then "guest" else "unrelated" end
	end;

# Classification ----------------------------------------------------------

# $graphs is null or {base, head}: the lockfile keys Cargo builds the APK's
# library from at each commit (graph_keys). Without them, a change that
# needs_graph prints only "graph", and route.sh asks Cargo and places it again.
def classify($base; $head; $paths; $graphs):
	lock_closures($base; $head) as $c
	| ($paths | split("\u0000") | map(select(length > 0))) as $list
	| if any($list[]; test("[\\x01-\\x1f\\x7f]")) then error("a changed path carries control characters")
	  elif $graphs == null and needs_graph($c; $base; $head; $list) then "graph" else
	  $c.same as $same | $c.base as $bi | $c.head as $hi
	| {native: $c.native, guest: $c.guest} as $closures
	| (names_of($bi; $closures.native[0]) + names_of($hi; $closures.native[1])) as $native
	| (names_of($bi; $closures.guest[0]) + names_of($hi; $closures.guest[1])) as $guest
	| (if ($c.native_changed | not) then false
	   elif $graphs == null then error("the Android dependency graph is needed but was not read")
	   else fingerprint_within($bi; $graphs.base) != fingerprint_within($hi; $graphs.head) end) as $lock_native
	| (if $lock_native then "native"
	   elif ($same | not) and fingerprint($bi; $closures.guest[0]) != fingerprint($hi; $closures.guest[1]) then "guest"
	   else "unrelated" end) as $lock_class
	# What the APK builds, where Cargo was asked; otherwise every package in
	# the library's lockfile closure.
	| (if $graphs == null then $native else names_of($bi; $graphs.base) + names_of($hi; $graphs.head) end) as $android
	| (reduce ($base, $head) as $side ({};
		reduce ($side.manifests | to_entries[]) as $m (.;
			($m.value.package | if type == "object" then .name else null end) as $name
			| if ($name | type) == "string" then .[$m.key] += [$name] else . end))
	   | map_values(unique)) as $crates
	| ($crates | keys | sort_by(-length)) as $directories
	| def of($names): if any($names[]; $native[. // ""]) then "native" elif any($names[]; $guest[. // ""]) then "guest" else "unrelated" end;
	  def root_manifest:
		$base.manifests[""] as $b | $head.manifests[""] as $a
		| if $b == null or $a == null then "unknown"
		  else ($b | without_versions) as $b | ($a | without_versions) as $a
		  | [changed($b; $a)[] as $t
		     | if $t | IN(crate_tables[]) then of([$b, $a | .package | if type == "object" then .name else null end])
		       elif $t | IN("profile", "patch", "replace") then "native"
		       elif $t == "workspace" then
		         ($b.workspace | table) as $bw | ($a.workspace | table) as $aw
		         | changed($bw; $aw)[] as $k
		         | if $k | IN("members", "default-members", "exclude", "lints") then "unrelated"
		           elif $k == "package" then changed($bw.package; $aw.package)[] | if IN(descriptive[]) then "unrelated" else "native" end
		           elif $k == "dependencies" then
		             workspace_dependency_changes($base; $head)[]
		             | if $android[.] then "native" elif $guest[.] then "guest" else "unrelated" end
		           elif $k | IN("resolver", "metadata") then "native"
		           else "unknown" end
		       else "unknown" end]
		  | worst end;
	  def leptoskit:
		$base.leptoskit as $b | $head.leptoskit as $a
		| if $b == null or $a == null then "unknown"
		  else def strip: if (.app | type) == "object" then .app |= del(.version) else . end;
		  [changed($b | strip; $a | strip)[] | leptoskit_tables[.] // "unknown"] | worst end;
	  def crate_of($path): first($directories[] | select(. as $dir | $dir == "" or ($path | startswith($dir + "/")))) // null;
	  def place:
		. as $path
		| if $path == "Cargo.lock" then $lock_class
		  elif $path == "Cargo.toml" then root_manifest
		  elif $path == "leptoskit.toml" then leptoskit
		  elif $path == install_tools then pin_class($base.install; $head.install; shell_pins)
		  elif $path == store_workflow then pin_class($base.workflow; $head.workflow; workflow_pins)
		  elif ($path | endswith("/Cargo.toml"))
		       and (($path | rtrimstr("/Cargo.toml")) as $dir
		            | $base.manifests[$dir] != null and $head.manifests[$dir] != null
		              and ($base.manifests[$dir] | without_versions) == ($head.manifests[$dir] | without_versions))
		  then "unrelated"
		  elif $path | matches(not_shipped) then "unrelated"
		  else crate_of($path) as $dir
		  | (if $dir == null then [] else $crates[$dir] end) as $names
		  | if any($names[]; $native[.]) then
		      ($path | if $dir == "" then . else .[($dir | length) + 1:] end) as $inside
		      | if ($inside | matches(not_linked)) or (($inside | contains("/") | not) and ($inside | endswith(".md")))
		        then "unrelated" else "native" end
		    elif $path | endswith(".md") then "unrelated"
		    else first((rules[] | . as [$class, $globs] | select($path | matches($globs)) | $class),
		               # A workspace crate the native library doesn't link.
		               (if $dir != null and $dir != "" then (if any($names[]; $guest[.]) then "guest" else "unrelated" end)
		                else "unknown" end))
		    end
		  end;
	  $list[] | "\(place)\t\(.)"
	end;

# Changesets ----------------------------------------------------------------

# Why a changeset does not give $package a major bump, or empty when it does.
def changeset_problem($package):
	"^(?:\"(?<quoted>[^\"\\\\]+)\"|(?<bare>[A-Za-z0-9_.@/-]+)):(?: (?<value>[A-Za-z0-9_.-]+))?$" as $entry
	| "^  (?<field>bump|type|version): (?<value>[A-Za-z0-9_.+-]+)$" as $field
	| split("\n") as $lines
	| (first(range(1; $lines | length) | select($lines[.] == "---")) // null) as $end
	| if $lines[0] != "---" or $end == null then "it has no complete frontmatter"
	  elif ([$lines[$end + 1:][] | select(test("\\S"))] | length) == 0 then "it has no summary"
	  else reduce $lines[1:$end][] as $line ({targets: {}, current: null, problem: null};
		if .problem != null then .
		else ([$line | capture($entry)] | .[0]) as $e
		| ([$line | capture($field)] | .[0]) as $f
		| if $e != null then
		    ($e.quoted // $e.bare) as $key
		    | if .targets[$key] != null then .problem = "it names \($key) twice"
		      else .current = $key | .targets[$key] = {value: $e.value, fields: {}} end
		  elif $f != null and .current != null and .targets[.current].value == null
		       and .targets[.current].fields[$f.field] == null then
		    .targets[.current].fields[$f.field] = $f.value
		  else .problem = "its frontmatter is not a changeset's" end
		end)
	  | if .problem != null then .problem
	    elif (.targets | length) == 0 or any(.targets[]; .value == null and (.fields | length) == 0) then
	      "its frontmatter is not a changeset's"
	    elif ((.targets[$package] // {}) | .value // .fields.bump) != "major" then
	      "it does not give \($package) a major bump"
	    else empty end
	  end;

# Run history -----------------------------------------------------------------

# jq -s must see exactly one response, even when gh writes nothing.
def pages($items):
	if length != 1 then error("expected one paginated response") else .[0] end
	| if type != "array" or length == 0
	   or any(.[]; type != "object" or (.[$items] | type) != "array" or (.total_count | type) != "number")
	   or (map(.total_count) | unique | length) != 1
	then error("the list is not GitHub's")
	else . end;

# "<run id> <latest attempt> <status> <conclusion> <commit>" for every run of
# the workflow.
# History from $floor on must be whole: a deleted run leaves a gap in the run
# numbers, and a half-read list a short count. A stale list may have neither,
# so it must also include this active attempt and its release commit.
def run_list($floor; $candidate):
	pages("workflow_runs")
	| .[0].total_count as $total
	| [.[].workflow_runs[]] as $runs
	| [$runs[] | select((.id | tostring) == $ENV.GITHUB_RUN_ID)] as $current
	| if ($runs | length) != $total then error("GitHub listed \($runs | length) of \($total) runs")
	  elif any($runs[]; (.id | type) != "number" or (.run_number | type) != "number"
	           or (.run_attempt | type) != "number" or .run_attempt < 1 or (.status | type) != "string"
	           or ((.display_title | type) != "string" or (.display_title | test("^solana-dapp-store [0-9a-f]{40}$") | not)))
	  then error("a run has no readable number, attempt or commit")
	  elif ($current | length) != 1 or ($current[0] |
	           (.run_number | tostring) != $ENV.GITHUB_RUN_NUMBER or (.run_attempt | tostring) != $ENV.GITHUB_RUN_ATTEMPT
	           or .display_title != "solana-dapp-store \($candidate)" or .status != "in_progress" or .conclusion != null)
	  then error("GitHub does not show the current run and attempt for \($candidate)")
	  elif $current[0].run_number < $floor then error("ledger_from_run is above the current run number")
	  else ($runs | map(.run_number)) as $numbers
	  | if ($numbers | unique | length) != ($numbers | length) then error("two runs share a number")
	    else ([range($floor; ($numbers | max // 0) + 1)] - $numbers) as $gaps
	    | if ($gaps | length) > 0 then error("runs \($gaps | map(tostring) | join(", ")) are missing from the history")
	      else $runs[] | "\(.id) \(.run_attempt) \(.status) \(.conclusion // "none") \(.display_title[18:])" end
	    end
	  end;

# "<attempt> <conclusion>" for every submit step that started in a run.
# Only the latest attempt can be waiting to start or have the run's reported
# startup failure. Earlier attempts must all have jobs.
def submissions($attempts; $status; $conclusion; $job_name; $step):
	pages("jobs")
	| .[0].total_count as $total
	| [.[].jobs[]] as $jobs
	| if ($jobs | length) != $total then error("GitHub listed \($jobs | length) of \($total) jobs")
	  elif any($jobs[]; (.run_attempt | type) != "number" or (.name | type) != "string" or (.steps | type) != "array")
	  then error("a job has no readable attempt, name or steps")
	  else (if $status == "in_progress" or ($status == "completed" and $conclusion != "startup_failure")
	        then $attempts else $attempts - 1 end) as $required
	  | ([range(1; $required + 1)] - [$jobs[].run_attempt]) as $lost
	  | if ($lost | length) > 0 then error("attempts \($lost | map(tostring) | join(", ")) have no jobs left")
	    elif any($jobs[]; .name == $job_name and .conclusion == "success" and all(.steps[]; .name != $step))
	    then error("a finished submit job no longer lists its submit step")
	    else $jobs[] | .run_attempt as $attempt | .steps[] | select(.name == $step)
	    | select(.status == "in_progress" or .status == "completed" or .started_at != null)
	    | select(.conclusion != "skipped")
	    | "\($attempt) \(.conclusion // "unfinished")"
	    end
	  end;

# Solana addresses -------------------------------------------------------------

def base58:
	. as $bytes
	| "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz" as $alphabet
	| (reduce $bytes[] as $byte ([];
		(reduce range(0; length) as $i ({digits: ., carry: $byte};
			(.digits[$i] * 256 + .carry) as $x | .digits[$i] = $x % 58 | .carry = (($x - $x % 58) / 58)))
		| .digits + [.carry | while(. > 0; (. - . % 58) / 58) | . % 58])) as $digits
	| (first(range(0; $bytes | length) | select($bytes[.] != 0)) // ($bytes | length)) as $zeros
	| ([range($zeros) | "1"] + ($digits | reverse | map($alphabet[.:. + 1]))) | join("");

# The public key of a Solana CLI keypair file: its last 32 bytes.
def keypair_address:
	if type == "array" and length == 64 and all(.[]; type == "number" and . == floor and . >= 0 and . <= 255)
	then .[32:] | base58 else error("not a Solana CLI keypair") end;
