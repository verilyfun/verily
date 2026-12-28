//! Documentation integrity tests.
//!
//! These tests run against the repository's Markdown documentation, `mdt`
//! templates, `devenv.nix`, `tool/local_ci.sh`, and build manifests so that
//! docs, commands, ports, pins, and relative links never drift silently.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_markdown_files(root: &Path) -> Vec<PathBuf> {
	let mut out = Vec::new();
	walk_markdown(root, root, &mut out);
	out.sort();
	out
}

fn walk_markdown(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
	let entries = fs::read_dir(dir).unwrap_or_else(|err| {
		panic!("failed to read directory {}: {err}", dir.display());
	});
	for entry in entries {
		let entry = entry.expect("failed to read directory entry");
		let path = entry.path();
		let file_type = entry.file_type().expect("failed to inspect file type");
		if file_type.is_symlink() {
			continue;
		}
		if file_type.is_dir() {
			let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};
			if matches!(
				name,
				".git"
					| ".devenv"
					| ".direnv"
					| ".leptoskit"
					| ".mdt"
					| ".gradle"
					| "target"
					| "dist"
					| "build"
					| "Pods"
					| "node_modules"
			) {
				continue;
			}
			walk_markdown(root, &path, out);
		} else if path.extension().and_then(|e| e.to_str()) == Some("md") {
			let rel = path.strip_prefix(root).unwrap_or(&path);
			out.push(rel.to_path_buf());
		}
	}
}

/// Strips fenced code blocks (triple backticks or tildes) line by line while
/// preserving line count so diagnostics report exact 1-based line numbers.
fn strip_fenced_code_blocks(markdown: &str) -> Vec<Option<&str>> {
	let mut fence: Option<(char, usize)> = None;
	let mut lines = Vec::new();

	for line in markdown.lines() {
		let trimmed = line.trim_start();
		if let Some((fence_char, fence_len)) = fence {
			let count = trimmed.chars().take_while(|&c| c == fence_char).count();
			if count >= fence_len && trimmed[count..].trim().is_empty() {
				fence = None;
			}
			lines.push(None);
			continue;
		}

		let first = trimmed.chars().next();
		if let Some(ch @ ('`' | '~')) = first {
			let count = trimmed.chars().take_while(|&c| c == ch).count();
			if count >= 3 {
				fence = Some((ch, count));
				lines.push(None);
				continue;
			}
		}

		lines.push(Some(line));
	}

	lines
}

/// Removes inline backtick spans from a single Markdown line so code literals
/// such as `[foo](bar)` inside backticks are not parsed as links.
fn strip_inline_code(line: &str) -> String {
	let bytes = line.as_bytes();
	let mut out = String::with_capacity(line.len());
	let mut i = 0;

	while i < bytes.len() {
		if bytes[i] == b'`' {
			let start = i;
			while i < bytes.len() && bytes[i] == b'`' {
				i += 1;
			}
			let tick_len = i - start;
			let mut closed = false;
			while i < bytes.len() {
				if bytes[i] == b'`' {
					let close_start = i;
					while i < bytes.len() && bytes[i] == b'`' {
						i += 1;
					}
					if i - close_start == tick_len {
						closed = true;
						break;
					}
				} else {
					i += 1;
				}
			}
			if !closed {
				out.push_str(&line[start..]);
				break;
			}
		} else {
			let ch = line[i..].chars().next().expect("valid UTF-8 char");
			out.push(ch);
			i += ch.len_utf8();
		}
	}

	out
}

/// Extracts inline Markdown link targets (`[label](target)`) from a line whose
/// inline code spans have already been stripped.
fn extract_markdown_links(line: &str) -> Vec<String> {
	let mut targets = Vec::new();
	let bytes = line.as_bytes();
	let mut i = 0;

	while i < bytes.len() {
		if bytes[i] == b'[' {
			let mut depth = 1usize;
			let mut j = i + 1;
			while j < bytes.len() && depth > 0 {
				match bytes[j] {
					b'\\' => j += 2,
					b'[' => {
						depth += 1;
						j += 1;
					}
					b']' => {
						depth -= 1;
						j += 1;
					}
					_ => j += 1,
				}
			}
			if depth == 0 && j < bytes.len() && bytes[j] == b'(' {
				let target_start = j + 1;
				let mut paren_depth = 1usize;
				let mut k = target_start;
				while k < bytes.len() && paren_depth > 0 {
					match bytes[k] {
						b'\\' => k += 2,
						b'(' => {
							paren_depth += 1;
							k += 1;
						}
						b')' => {
							paren_depth -= 1;
							if paren_depth == 0 {
								break;
							}
							k += 1;
						}
						_ => k += 1,
					}
				}
				if paren_depth == 0 {
					let raw = line[target_start..k].trim();
					let cleaned = raw
						.split_whitespace()
						.next()
						.unwrap_or("")
						.trim_start_matches('<')
						.trim_end_matches('>');
					if !cleaned.is_empty() {
						targets.push(cleaned.to_owned());
					}
					i = k + 1;
					continue;
				}
			}
		}
		i += 1;
	}

	targets
}

/// Computes GitHub-style heading anchor slugs for a Markdown document,
/// including `-1`, `-2` deduplication suffixes for repeated headings.
fn collect_heading_slugs(markdown: &str) -> BTreeSet<String> {
	let mut slugs = BTreeSet::new();
	let mut counts: BTreeMap<String, usize> = BTreeMap::new();

	for line in strip_fenced_code_blocks(markdown).into_iter().flatten() {
		let trimmed = line.trim_start();
		let hashes = trimmed.chars().take_while(|&c| c == '#').count();
		if (1..=6).contains(&hashes) {
			let rest = &trimmed[hashes..];
			if !rest.starts_with(' ') && !rest.starts_with('\t') {
				continue;
			}
			let heading = rest.trim().trim_end_matches('#').trim();
			let base = github_slug(heading);
			if base.is_empty() {
				continue;
			}
			let seen = counts.entry(base.clone()).or_insert(0);
			let slug = if *seen == 0 {
				base
			} else {
				format!("{base}-{seen}")
			};
			*seen += 1;
			slugs.insert(slug);
		}
	}

	slugs
}

fn github_slug(heading: &str) -> String {
	// Strip simple inline Markdown formatting (`code`, **bold**, [link](url)).
	let mut plain = String::with_capacity(heading.len());
	let chars: Vec<char> = heading.chars().collect();
	let mut i = 0;
	while i < chars.len() {
		match chars[i] {
			'`' | '*' | '_' => i += 1,
			'[' => {
				let mut j = i + 1;
				while j < chars.len() && chars[j] != ']' {
					j += 1;
				}
				if j + 1 < chars.len() && chars[j + 1] == '(' {
					for &c in &chars[i + 1..j] {
						if !matches!(c, '`' | '*' | '_') {
							plain.push(c);
						}
					}
					let mut k = j + 2;
					while k < chars.len() && chars[k] != ')' {
						k += 1;
					}
					i = k + 1;
				} else {
					plain.push('[');
					i += 1;
				}
			}
			c => {
				plain.push(c);
				i += 1;
			}
		}
	}

	let mut slug = String::new();
	for ch in plain.to_lowercase().chars() {
		if ch.is_alphanumeric() || ch == '-' || ch == '_' {
			slug.push(ch);
		} else if ch.is_whitespace() {
			slug.push('-');
		}
	}
	slug
}

fn parse_devenv_scripts(devenv_nix: &str) -> BTreeSet<String> {
	let mut scripts = BTreeSet::new();
	let Some(start) = devenv_nix.find("scripts = {") else {
		panic!("devenv.nix is missing `scripts = {{`");
	};
	for line in devenv_nix[start..].lines().skip(1) {
		let trimmed = line.trim();
		if let Some(rest) = trimmed.strip_prefix('"')
			&& let Some((name, after)) = rest.split_once('"')
			&& after.trim_start().starts_with("= {")
		{
			scripts.insert(name.to_owned());
		}
	}
	scripts
}

fn parse_local_ci_lanes(local_ci_sh: &str) -> BTreeSet<String> {
	let mut lanes = BTreeSet::new();
	let mut in_array = false;
	for line in local_ci_sh.lines() {
		let trimmed = line.trim();
		if trimmed.starts_with("DEFAULT_LANES=(") || trimmed.starts_with("OPT_IN_LANES=(") {
			in_array = true;
			continue;
		}
		if in_array {
			if trimmed == ")" {
				in_array = false;
				continue;
			}
			if let Some(rest) = trimmed.strip_prefix('"')
				&& let Some((lane, _)) = rest.split_once('"')
			{
				lanes.insert(lane.to_owned());
			}
		}
	}
	lanes
}

fn extract_toml_string(toml: &str, section: &str, key: &str) -> Option<String> {
	let mut in_section = false;
	let header = format!("[{section}]");
	for line in toml.lines() {
		let trimmed = line.trim();
		if trimmed.starts_with('[') {
			in_section = trimmed == header;
			continue;
		}
		if !in_section {
			continue;
		}
		if let Some(rest) = trimmed.strip_prefix(key) {
			let rest = rest.trim_start();
			if let Some(val) = rest.strip_prefix('=') {
				let val = val.trim();
				if let Some(unquoted) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
					return Some(unquoted.to_owned());
				}
				return Some(val.to_owned());
			}
		}
	}
	None
}

fn extract_nix_binding(nix: &str, name: &str) -> Option<String> {
	let prefix = format!("{name} = \"");
	for line in nix.lines() {
		let trimmed = line.trim();
		if let Some(rest) = trimmed.strip_prefix(&prefix)
			&& let Some((val, _)) = rest.split_once("\";")
		{
			return Some(val.to_owned());
		}
	}
	None
}

fn extract_nix_int(nix: &str, name: &str) -> Option<String> {
	let prefix = format!("{name} = ");
	for line in nix.lines() {
		let trimmed = line.trim();
		if let Some(rest) = trimmed.strip_prefix(&prefix)
			&& let Some((val, _)) = rest.split_once(';')
			&& val.chars().all(|c| c.is_ascii_digit())
		{
			return Some(val.to_owned());
		}
	}
	None
}

#[test]
fn markdown_relative_links_and_anchors_exist() {
	let root = repo_root();
	let files = collect_markdown_files(&root);
	assert!(!files.is_empty(), "expected Markdown files in repository");

	let mut slug_cache: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
	let mut errors = Vec::new();

	for rel in &files {
		let full = root.join(rel);
		let content = fs::read_to_string(&full)
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));

		for (idx, line_opt) in strip_fenced_code_blocks(&content).into_iter().enumerate() {
			let Some(line) = line_opt else {
				continue;
			};
			let stripped = strip_inline_code(line);
			for target in extract_markdown_links(&stripped) {
				if target.starts_with("http://")
					|| target.starts_with("https://")
					|| target.starts_with("mailto:")
				{
					continue;
				}
				let (path_part, anchor_part) = match target.split_once('#') {
					Some((p, a)) => (p, Some(a)),
					None => (target.as_str(), None),
				};

				let resolved = if path_part.is_empty() {
					full.clone()
				} else {
					full.parent().unwrap_or(&root).join(path_part)
				};

				if !resolved.exists() {
					errors.push(format!(
						"{}:{}: broken link target `{target}` (resolved to {})",
						rel.display(),
						idx + 1,
						resolved.display()
					));
					continue;
				}

				if let Some(anchor) = anchor_part
					&& resolved.is_file()
					&& resolved.extension().and_then(|e| e.to_str()) == Some("md")
				{
					let canonical = resolved.canonicalize().unwrap_or(resolved);
					let slugs = slug_cache.entry(canonical.clone()).or_insert_with(|| {
						let target_md = fs::read_to_string(&canonical).unwrap_or_default();
						collect_heading_slugs(&target_md)
					});
					if !slugs.contains(anchor) {
						errors.push(format!(
							"{}:{}: broken heading anchor `{target}` (missing `#{anchor}` in {})",
							rel.display(),
							idx + 1,
							canonical.display()
						));
					}
				}
			}
		}
	}

	assert!(
		errors.is_empty(),
		"Broken Markdown links or anchors:\n{}",
		errors.join("\n")
	);
}

#[test]
fn no_stale_verily_kit_paths_in_docs() {
	let root = repo_root();
	let mut errors = Vec::new();

	for rel in collect_markdown_files(&root) {
		let content = fs::read_to_string(root.join(&rel))
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));
		for (idx, line) in content.lines().enumerate() {
			if line.contains("verily_kit/") {
				errors.push(format!(
					"{}:{}: stale `verily_kit/` subfolder path: {line}",
					rel.display(),
					idx + 1
				));
			}
		}
	}

	assert!(
		errors.is_empty(),
		"Stale repository paths found in docs:\n{}",
		errors.join("\n")
	);
}

/// Names that only the retired Flutter app and Serverpod backend used.
const RETIRED_NAMES: [&str; 8] = [
	"dart",
	"flutter",
	"melos",
	"pubspec",
	"serverpod",
	"verily_client",
	"verily_flutter",
	"verily_server",
];

/// The retired names in `text`, as whole words. `flutter_rust_bridge` counts,
/// because `_` ends a word here, and `dartboard` doesn't.
fn retired_names(text: &str) -> Vec<&'static str> {
	let text = text.to_ascii_lowercase();
	RETIRED_NAMES
		.into_iter()
		.filter(|name| {
			text.match_indices(name).any(|(start, _)| {
				let before = text[..start].chars().next_back();
				let after = text[start + name.len()..].chars().next();
				[before, after]
					.into_iter()
					.flatten()
					.all(|c| !c.is_ascii_alphanumeric())
			})
		})
		.collect()
}

#[test]
fn retired_names_are_found_as_whole_words() {
	assert_eq!(retired_names("lib/src/motion.dart"), ["dart"]);
	assert_eq!(retired_names("uses flutter_rust_bridge"), ["flutter"]);
	assert_eq!(retired_names("verily_server/lib/pubspec.yaml").len(), 2);
	assert_eq!(retired_names("a dartboard, darting, flutters").len(), 0);
}

/// Verily is Rust on `LeptosKit`. Only the history of the port, the list of old
/// commits that hold a test key, and this test may still name what it replaced.
#[test]
fn nothing_from_the_retired_stack_is_tracked() {
	let root = repo_root();
	let listed = Command::new("git")
		.args(["ls-files", "-z"])
		.current_dir(&root)
		.output()
		.expect("failed to run git ls-files");
	assert!(listed.status.success(), "git ls-files failed");
	let listed = String::from_utf8(listed.stdout).expect("tracked paths must be UTF-8");
	let files: Vec<&str> = listed.split('\0').filter(|path| !path.is_empty()).collect();
	assert!(files.contains(&"Cargo.toml"), "expected the tracked files");

	let mut errors = Vec::new();
	for file in files {
		for name in retired_names(file) {
			errors.push(format!("{file}: the path names `{name}`"));
		}
		if matches!(
			file,
			".gitleaks.toml" | "docs/leptoskit-port.md" | "tests/docs.rs"
		) {
			continue;
		}
		// A file deleted but not yet committed is still listed, and images and
		// fonts are not text.
		let Some(content) = fs::read(root.join(file))
			.ok()
			.and_then(|bytes| String::from_utf8(bytes).ok())
		else {
			continue;
		};
		for (idx, line) in content.lines().enumerate() {
			for name in retired_names(line) {
				errors.push(format!("{file}:{}: names `{name}`", idx + 1));
			}
		}
	}

	assert!(
		errors.is_empty(),
		"The retired stack is still named here:\n{}",
		errors.join("\n")
	);
}

#[test]
fn documented_devenv_scripts_exist_in_devenv_nix() {
	let root = repo_root();
	let devenv_nix =
		fs::read_to_string(root.join("devenv.nix")).expect("failed to read devenv.nix");
	let scripts = parse_devenv_scripts(&devenv_nix);
	assert!(
		!scripts.is_empty(),
		"expected devenv.nix to define at least one script"
	);

	let mut errors = Vec::new();
	for rel in collect_markdown_files(&root) {
		let content = fs::read_to_string(root.join(&rel))
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));
		for (idx, line) in content.lines().enumerate() {
			let mut search = line;
			while let Some(pos) = search.find("devenv shell ") {
				let after = &search[pos + "devenv shell ".len()..];
				let token = after
					.split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | ')' | ','))
					.next()
					.unwrap_or("");
				if !token.is_empty()
					&& !token.starts_with('-')
					&& !token.contains('<')
					&& !token.contains('>')
					&& !scripts.contains(token)
				{
					errors.push(format!(
						"{}:{}: undocumented or missing devenv script `{token}`",
						rel.display(),
						idx + 1
					));
				}
				search = after;
			}
		}
	}

	assert!(
		errors.is_empty(),
		"Docs reference devenv scripts missing from devenv.nix:\n{}",
		errors.join("\n")
	);
}

#[test]
fn documented_local_ci_lanes_match_script() {
	let root = repo_root();
	let local_ci_sh =
		fs::read_to_string(root.join("tool/local_ci.sh")).expect("failed to read tool/local_ci.sh");
	let lanes = parse_local_ci_lanes(&local_ci_sh);
	assert!(
		!lanes.is_empty(),
		"expected tool/local_ci.sh to define lanes"
	);

	let local_ci_doc =
		fs::read_to_string(root.join("docs/local-ci.md")).expect("failed to read docs/local-ci.md");
	for lane in &lanes {
		let needle = format!("`{lane}`");
		assert!(
			local_ci_doc.contains(&needle),
			"docs/local-ci.md must document local CI lane `{lane}`"
		);
	}

	for rel in collect_markdown_files(&root) {
		let content = fs::read_to_string(root.join(&rel))
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));
		for (idx, line) in content.lines().enumerate() {
			let mut search = line;
			while let Some(pos) = search.find("--lane=") {
				let after = &search[pos + "--lane=".len()..];
				let token = after
					.split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | ')' | ','))
					.next()
					.unwrap_or("");
				if !token.is_empty() && !token.contains('<') && !lanes.contains(token) {
					panic!(
						"{}:{}: `--lane={token}` is not registered in tool/local_ci.sh",
						rel.display(),
						idx + 1
					);
				}
				search = after;
			}
		}
	}
}

#[test]
fn mdt_templates_and_consumers_are_balanced_and_used() {
	let root = repo_root();
	let files = collect_markdown_files(&root);

	let mut providers = BTreeSet::new();
	let mut consumed = BTreeSet::new();
	let mut errors = Vec::new();

	for rel in &files {
		let is_template = rel.to_string_lossy().ends_with(".t.md");
		if !is_template {
			continue;
		}
		let content = fs::read_to_string(root.join(rel))
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));
		let mut open: Option<String> = None;
		for (idx, line) in content.lines().enumerate() {
			let trimmed = line.trim();
			if let Some(name) = trimmed
				.strip_prefix("<!-- {@")
				.and_then(|s| s.strip_suffix("} -->"))
			{
				if let Some(prev) = &open {
					errors.push(format!(
						"{}:{}: nested provider `{name}` while `{prev}` is still open",
						rel.display(),
						idx + 1
					));
				}
				providers.insert(name.to_owned());
				open = Some(name.to_owned());
			} else if let Some(name) = trimmed
				.strip_prefix("<!-- {/")
				.and_then(|s| s.strip_suffix("} -->"))
			{
				if open.as_deref() != Some(name) {
					errors.push(format!(
						"{}:{}: closing `{{/{name}}}` does not match open provider `{open:?}`",
						rel.display(),
						idx + 1
					));
				}
				open = None;
			}
		}
		if let Some(prev) = open {
			errors.push(format!("{}: unclosed provider `{prev}`", rel.display()));
		}
	}

	assert!(
		!providers.is_empty(),
		"expected at least one mdt template provider under templates/*.t.md"
	);

	for rel in &files {
		if rel.to_string_lossy().ends_with(".t.md") {
			continue;
		}
		let content = fs::read_to_string(root.join(rel))
			.unwrap_or_else(|err| panic!("failed to read {}: {err}", rel.display()));
		let mut open: Option<(String, usize, bool)> = None;

		for (idx, line) in content.lines().enumerate() {
			let trimmed = line.trim();
			if let Some(name) = trimmed
				.strip_prefix("<!-- {=")
				.and_then(|s| s.strip_suffix("} -->"))
			{
				if let Some((prev, _, _)) = &open {
					errors.push(format!(
						"{}:{}: nested consumer `{name}` while `{prev}` is still open",
						rel.display(),
						idx + 1
					));
				}
				if !providers.contains(name) {
					errors.push(format!(
						"{}:{}: consumer `{{={name}}}` has no matching provider in templates/",
						rel.display(),
						idx + 1
					));
				}
				consumed.insert(name.to_owned());
				open = Some((name.to_owned(), idx + 1, false));
			} else if let Some(name) = trimmed
				.strip_prefix("<!-- {/")
				.and_then(|s| s.strip_suffix("} -->"))
			{
				match open.take() {
					Some((prev, open_line, has_content)) if prev == name => {
						if !has_content {
							errors.push(format!(
								"{}:{open_line}: consumer `{{={name}}}` is empty; run `mdt update`",
								rel.display()
							));
						}
					}
					other => {
						errors.push(format!(
							"{}:{}: closing `{{/{name}}}` does not match `{other:?}`",
							rel.display(),
							idx + 1
						));
					}
				}
			} else if let Some((_, _, has_content)) = &mut open
				&& !trimmed.is_empty()
			{
				*has_content = true;
			}
		}

		if let Some((prev, open_line, _)) = open {
			errors.push(format!(
				"{}:{open_line}: unclosed consumer `{{={prev}}}`",
				rel.display()
			));
		}
	}

	for provider in &providers {
		if !consumed.contains(provider) {
			errors.push(format!(
				"mdt provider `{{@{provider}}}` is defined in templates/ but never consumed"
			));
		}
	}

	assert!(
		errors.is_empty(),
		"mdt template/consumer validation failed:\n{}",
		errors.join("\n")
	);
}

#[test]
fn manifest_ports_bundle_id_and_leptoskit_pin_stay_in_sync() {
	let root = repo_root();
	let leptoskit_toml =
		fs::read_to_string(root.join("leptoskit.toml")).expect("failed to read leptoskit.toml");
	let devenv_nix =
		fs::read_to_string(root.join("devenv.nix")).expect("failed to read devenv.nix");
	let cargo_toml =
		fs::read_to_string(root.join("Cargo.toml")).expect("failed to read Cargo.toml");
	let dockerfile =
		fs::read_to_string(root.join("Dockerfile")).expect("failed to read Dockerfile");
	let release_yml = fs::read_to_string(root.join(".github/workflows/release.yml"))
		.expect("failed to read .github/workflows/release.yml");
	let deploy_yml = fs::read_to_string(root.join(".github/workflows/deploy.yml"))
		.expect("failed to read .github/workflows/deploy.yml");

	let kit_port = extract_toml_string(&leptoskit_toml, "serve", "port")
		.expect("serve.port in leptoskit.toml");
	let nix_kit_port = extract_nix_binding(&devenv_nix, "kitPort").expect("kitPort in devenv.nix");
	assert_eq!(
		kit_port, nix_kit_port,
		"leptoskit.toml serve.port and devenv.nix kitPort diverged"
	);

	let bundle_id = extract_toml_string(&leptoskit_toml, "native", "package_id")
		.expect("native.package_id in leptoskit.toml");
	let nix_app_id = extract_nix_binding(&devenv_nix, "appId").expect("appId in devenv.nix");
	assert_eq!(
		bundle_id, nix_app_id,
		"leptoskit.toml native.package_id and devenv.nix appId diverged"
	);

	let site_port = extract_nix_binding(&devenv_nix, "sitePort").expect("sitePort in devenv.nix");
	let postgres_port =
		extract_nix_int(&devenv_nix, "postgresPort").expect("postgresPort in devenv.nix");

	for doc in ["README.md", "AGENTS.md"] {
		let text = fs::read_to_string(root.join(doc)).expect("failed to read doc");
		assert!(
			text.contains(&kit_port),
			"{doc} must mention LeptosKit server port {kit_port}"
		);
		assert!(
			text.contains(&site_port),
			"{doc} must mention landing page port {site_port}"
		);
		assert!(
			text.contains(&postgres_port),
			"{doc} must mention Postgres port {postgres_port}"
		);
		assert!(
			text.contains(&bundle_id),
			"{doc} must mention bundle id {bundle_id}"
		);
	}

	let version = extract_nix_binding(&devenv_nix, "leptoskitVersion")
		.expect("leptoskitVersion in devenv.nix");
	assert!(
		dockerfile
			.lines()
			.any(|line| line == format!("ARG LEPTOSKIT_VERSION={version}"))
			&& dockerfile.contains(
				r#"cargo install leptoskit_cli --version "${LEPTOSKIT_VERSION}" --locked"#
			),
		"Dockerfile must install leptoskit_cli {version}"
	);
	assert!(
		release_yml.contains(&format!(
			"cargo install leptoskit_cli --version {version} --locked"
		)),
		"release.yml must install leptoskit_cli {version}"
	);
	assert!(
		deploy_yml.contains(&format!(
			"cargo install leptoskit_cli --version {version} --locked"
		)),
		"deploy.yml must install leptoskit_cli {version}"
	);
	assert!(
		devenv_nix.contains(r#"leptoskitCliRoot = ".devlogs/lk-${leptoskitVersion}";"#)
			&& devenv_nix.contains("\"cli:install\"")
			&& devenv_nix.contains(
				"mbx install --version ${leptoskitVersion} --locked --root ${leptoskitCliRoot} leptoskit_cli"
			),
		"devenv.nix must install the project-local CLI by version"
	);

	let mut pins = BTreeSet::new();
	for line in cargo_toml.lines() {
		let Some((name, spec)) = line.split_once(" = ") else {
			continue;
		};
		if is_leptoskit(name) && !spec.contains("workspace = true") {
			let pin = if name == SKRIBBLE {
				"version = \"=".to_owned()
			} else {
				format!("version = \"={version}\"")
			};
			assert!(
				spec.contains(&pin) && !spec.contains("git =") && !spec.contains("path ="),
				"{name} must use one crates.io version: {pin}"
			);
			pins.insert(name);
		}
	}
	for required in ["leptoskit", "leptoskit_bridge", "solana_kit_leptoskit"] {
		assert!(pins.contains(required), "missing {required} workspace pin");
	}
}

#[test]
fn deploy_workflow_runs_on_main_with_release_evidence_and_trusted_validation() {
	let root = repo_root();
	let deploy_yml = fs::read_to_string(root.join(".github/workflows/deploy.yml"))
		.expect("failed to read .github/workflows/deploy.yml");
	let check_release = fs::read_to_string(root.join("tool/check_release.sh"))
		.expect("failed to read tool/check_release.sh");
	let deploy_doc = fs::read_to_string(root.join("docs/deploying.md"))
		.expect("failed to read docs/deploying.md");

	assert!(
		deploy_yml.contains("workflow_run:")
			&& deploy_yml.contains("workflows: [\"release\"]")
			&& deploy_yml.contains("types: [completed]"),
		"deploy.yml must follow the release workflow's completed tag-push run"
	);
	assert!(
		deploy_yml.contains("release:") && deploy_yml.contains("types: [published]"),
		"deploy.yml must dispatch on published GitHub releases"
	);
	assert!(
		deploy_yml.contains("workflow_dispatch:")
			&& deploy_yml.contains("release_tag:")
			&& deploy_yml.contains("release_sha:")
			&& !deploy_yml.contains("pull_request"),
		"deploy.yml must offer a stable tag-and-SHA main-only dispatch path and no pull_request path"
	);
	assert!(
		!deploy_yml.contains("github.ref_name") && !deploy_yml.contains("${{ github.ref }}"),
		"deploy.yml must not interpolate untrusted tag input into shell commands"
	);
	assert!(
		!deploy_yml.to_ascii_lowercase().contains("python")
			&& !check_release.to_ascii_lowercase().contains("python"),
		"release validation must not rely on Python tooling"
	);
	assert!(
		check_release.starts_with("#!/usr/bin/env bash\n"),
		"tool/check_release.sh must be a bash script"
	);
	assert!(
		deploy_yml
			.matches("github.ref == 'refs/heads/main'")
			.count()
			>= 2,
		"both deploy jobs must run only on main"
	);
	assert!(
		deploy_yml.contains("permissions: {}")
			&& deploy_yml.contains("group: ${{")
			&& deploy_yml.contains("'deploy-production'")
			&& deploy_yml.contains("cancel-in-progress: false"),
		"deploy.yml must default-deny permissions and serialize deployment runs"
	);
	assert!(
		!deploy_yml.contains("actions/cache")
			&& !deploy_yml.contains("upload-artifact")
			&& !deploy_yml.contains("download-artifact"),
		"deploy.yml must not use untrusted artifacts or caches"
	);

	let (dispatcher, rest) = deploy_yml
		.split_once("\n  preflight:\n")
		.expect("deploy.yml must have a preflight job");
	let (preflight, deploy) = format!("\n  preflight:\n{rest}")
		.split_once("\n  deploy:\n")
		.map(|(pre, post)| (pre.to_owned(), post.to_owned()))
		.expect("deploy.yml must have a deploy job");
	assert!(
		dispatcher.contains("if: github.event_name == 'release'")
			&& dispatcher.contains("permissions:\n      actions: write")
			&& !dispatcher.contains("actions/checkout")
			&& !dispatcher.contains("secrets.")
			&& !dispatcher.contains("environment: production")
			&& dispatcher.contains("gh workflow run deploy.yml")
			&& dispatcher.contains("git ls-remote"),
		"the release.published dispatcher must be minimal, no-checkout, and hold only actions: write"
	);
	assert!(
		!preflight.contains("secrets.") && !preflight.contains("environment: production"),
		"the preflight job must not receive production secrets or the environment"
	);
	assert!(
		preflight.contains("tool/check_release.sh"),
		"preflight must use the shared release validation script"
	);
	for guard in [
		"GITHUB_EVENT_NAME",
		"workflow_run",
		"workflow_dispatch",
		"RUN_CONCLUSION",
		"RUN_EVENT",
		"RUN_PATH",
		"RUN_HEAD_REPOSITORY",
		"RUN_HEAD_FORK",
		"DISPATCH_SHA",
		"stable_regex=",
		"show-ref --verify",
		"merge-base --is-ancestor",
		"origin/main",
		"sort -V",
		"git show \"$commit:leptoskit.toml\"",
		"releases/tags/",
		"releases/latest",
		"published_at",
		"prerelease == false",
		"actions/workflows/ci.yml/runs",
		"head_sha",
		"--expect-head",
		"--dedupe",
		"actions/workflows/deploy.yml/runs",
		"display_title",
		"deploy=false",
		"GITHUB_OUTPUT",
		".leptoskitignore",
		"[cloud]",
		"[cloud.environments.production]",
	] {
		assert!(
			check_release.contains(guard),
			"tool/check_release.sh is missing guard `{guard}`"
		);
	}

	assert!(
		deploy.contains("environment: production"),
		"deploy.yml must scope credentials to the production environment"
	);
	let main_checkout = deploy
		.find("ref: main")
		.expect("deploy.yml must check out trusted main first");
	let script_copy = deploy
		.find("Keep trusted main validation script for final recheck")
		.expect("deploy.yml must preserve the trusted main validation script");
	let first_validate = deploy
		.find("Validate release provenance before checking out released source")
		.expect("deploy.yml must validate provenance before checking out released source");
	let release_checkout = deploy
		.find("Check out validated release commit")
		.expect("deploy.yml must check out the validated release commit");
	let final_recheck = deploy
		.find("Revalidate current refs and skip duplicate deployment")
		.expect("deploy.yml must recheck current refs and deduplicate before deploying");
	let secret_at = deploy
		.find("secrets.LEPTOSKIT_CLOUD_TOKEN")
		.expect("deploy.yml must use the production Cloud token");
	assert!(
		main_checkout < script_copy
			&& script_copy < first_validate
			&& first_validate < release_checkout
			&& release_checkout < final_recheck
			&& final_recheck < secret_at,
		"deploy.yml must run trusted main validation before release checkout and secrets only after final recheck"
	);
	assert!(
		deploy.contains("bash \"$RUNNER_TEMP/check_release.sh\" --expect-head --dedupe")
			&& deploy.contains("if: steps.recheck.outputs.deploy == 'true'")
			&& deploy
				.matches("git fetch --force --prune --prune-tags --tags")
				.count()
				>= 2,
		"deploy.yml must recheck current refs and skip duplicate deployments before deploying"
	);
	assert!(
		deploy.contains("lk cloud deploy --project verily --environment production"),
		"deploy.yml must deploy the verily project to production with the pinned CLI"
	);

	for expected in [
		"[cloud]",
		".leptoskitignore",
		"LEPTOSKIT_CLOUD_TOKEN",
		"lk cloud deploy --project verily --environment production",
		"vX.Y.Z",
		"workflow_run",
		"release.published",
		"published",
		"tool/check_release.sh",
		"--expect-head",
		"--dedupe",
		"release_sha",
	] {
		assert!(
			deploy_doc.contains(expected),
			"docs/deploying.md must document `{expected}`"
		);
	}
}

#[test]
fn cloud_pack_config_keeps_dockerfile_inputs_and_excludes_secret_named_files() {
	let root = repo_root();
	let leptoskit_toml =
		fs::read_to_string(root.join("leptoskit.toml")).expect("failed to read leptoskit.toml");
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud", "project").as_deref(),
		Some("verily"),
		"leptoskit.toml must link the verily Cloud project"
	);
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud.database", "size").as_deref(),
		Some("shared")
	);
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud.environments.production", "size").as_deref(),
		Some("l")
	);
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud.environments.production", "min").as_deref(),
		Some("1")
	);
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud.environments.production", "max").as_deref(),
		Some("1")
	);
	assert_eq!(
		extract_toml_string(&leptoskit_toml, "cloud.environments.production", "sleep").as_deref(),
		Some("never")
	);

	let ignore =
		fs::read_to_string(root.join(".leptoskitignore")).expect("failed to read .leptoskitignore");
	let ignored: BTreeSet<&str> = ignore
		.lines()
		.map(str::trim)
		.filter(|line| !line.is_empty() && !line.starts_with('#'))
		.collect();
	for required in [
		".env.example",
		"verily_verification/tests/key_attestation/vectors/",
		"programs/",
	] {
		assert!(
			ignored.contains(required),
			".leptoskitignore must name `{required}`"
		);
	}

	let ignored_by_entry = |path: &str| {
		ignored.iter().any(|entry| {
			let prefix = entry.trim_end_matches('/');
			path == *entry || path.starts_with(&format!("{prefix}/"))
		})
	};

	let listed = Command::new("git")
		.args(["ls-files", "-z"])
		.current_dir(&root)
		.output()
		.expect("failed to run git ls-files");
	assert!(listed.status.success(), "git ls-files failed");
	let tracked = String::from_utf8(listed.stdout).expect("tracked paths must be UTF-8");
	for path in tracked.split('\0').filter(|path| !path.is_empty()) {
		let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
		let lower = name.to_ascii_lowercase();
		let extension = lower.rsplit_once('.').map(|(_, ext)| ext);
		let looks_secret = lower == ".env"
			|| lower.starts_with(".env.")
			|| extension.is_some_and(|ext| ["pem", "p8", "p12", "jks", "keystore"].contains(&ext))
			|| (lower.starts_with("credentials") && extension == Some("toml"));
		if looks_secret {
			assert!(
				ignored_by_entry(path),
				"tracked secret-named file `{path}` must be in .leptoskitignore"
			);
		}
	}
	for required in [
		"Dockerfile",
		".dockerignore",
		"rust-toolchain.toml",
		"Cargo.toml",
		"Cargo.lock",
		"leptoskit.toml",
		"monosecret.toml",
		"src/main.rs",
		"tool/install_mediapipe.sh",
		"verily_app/Cargo.toml",
		"verily_backend/Cargo.toml",
	] {
		assert!(
			root.join(required).is_file(),
			"expected Dockerfile build input `{required}`"
		);
		assert!(
			!ignored_by_entry(required),
			".leptoskitignore must not exclude Dockerfile build input `{required}`"
		);
	}
}

/// Skribble releases this crate itself, so its version isn't LeptosKit's.
const SKRIBBLE: &str = "leptoskit_skribble";

fn is_leptoskit(name: &str) -> bool {
	name == "leptoskit" || name.starts_with("leptoskit_") || name == "solana_kit_leptoskit"
}

#[test]
fn locked_leptoskit_crates_share_one_registry_release() {
	let root = repo_root();
	let nix = fs::read_to_string(root.join("devenv.nix")).unwrap();
	let version = extract_nix_binding(&nix, "leptoskitVersion").unwrap();
	let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap();
	let mut crates = BTreeSet::new();
	for package in lock.split("[[package]]").skip(1) {
		let package = format!("[package]{package}");
		let name = extract_toml_string(&package, "package", "name").unwrap();
		if is_leptoskit(&name) {
			if name != SKRIBBLE {
				assert_eq!(
					extract_toml_string(&package, "package", "version").as_ref(),
					Some(&version),
					"{name}"
				);
			}
			assert_eq!(
				extract_toml_string(&package, "package", "source").as_deref(),
				Some("registry+https://github.com/rust-lang/crates.io-index"),
				"{name} must come from crates.io"
			);
			assert!(crates.insert(name.clone()), "duplicate {name}");
		}
	}
	for required in [
		"leptoskit",
		"leptoskit_bridge",
		"leptoskit_native",
		"solana_kit_leptoskit",
	] {
		assert!(
			crates.contains(required),
			"missing {required} in Cargo.lock"
		);
	}
}
