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
				r#"echo "${LEPTOSKIT_SHA256}  /tmp/leptoskit.tar.gz" | sha256sum --check --strict"#
			),
		"Dockerfile must install the checked LeptosKit CLI {version}"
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
		"release_source.sh",
		"sort -rV",
		"commits/$source_commit/statuses",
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
		deploy.contains(
			"install -m 0755 tool/check_release.sh tool/release_source.sh \"$RUNNER_TEMP/\""
		),
		"the final recheck must use main's copy of both release scripts"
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
	assert!(
		deploy.contains(&format!("- name: {DEPLOY_STEP}\n"))
			&& check_release.contains(&format!(".name == \"{DEPLOY_STEP}\"")),
		"tool/check_release.sh must look for the deploy step by the name deploy.yml gives it"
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

const DEPLOY_STEP: &str = "Deploy to LeptosKit Cloud";
const REPOSITORY: &str = "verilyfun/verily";
const RELEASE_TAG: &str = "v1.0.0";

/// Serves canned GitHub API responses to `tool/check_release.sh`. Anything it
/// has no response for fails, and jobs are only served for every attempt.
const FAKE_GH: &str = r#"#!/usr/bin/env bash
set -euo pipefail
path=""
all_attempts=false
for arg in "$@"; do
	case "$arg" in
		repos/*) path="$arg" ;;
		filter=all) all_attempts=true ;;
	esac
done
case "$path" in
	*/releases/tags/* | */releases/latest) file=release ;;
	*/workflows/ci.yml/runs) file=ci ;;
	*/workflows/release.yml/runs) file=release_runs ;;
	*/statuses) file="statuses_$(basename "${path%/statuses}")" ;;
	*/workflows/deploy.yml/runs) file=deploy_runs ;;
	*/actions/runs/*/jobs)
		[ "$all_attempts" = true ]
		path="${path%/jobs}"
		file="jobs_${path##*/}"
		;;
	*) exit 1 ;;
esac
cat "$FAKE_GH_DIR/$file.json"
"#;

const STAGING_RAN: &str = r#"[{"context":"staging","state":"success"}]"#;

/// A throwaway repository holding one stable release on `main`, plus a commit
/// that never reached `main`.
struct ReleaseFixture {
	dir: PathBuf,
	commit: String,
	off_main: String,
}

impl Drop for ReleaseFixture {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.dir);
	}
}

/// Drops the Git and GitHub variables a hook or workflow run would pass on, so
/// the fixture never reads or writes the surrounding repository.
fn isolated_command(program: &str, dir: &Path) -> Command {
	let mut command = Command::new(program);
	command.current_dir(dir);
	for (key, _) in std::env::vars_os() {
		if key
			.to_str()
			.is_some_and(|key| key.starts_with("GIT_") || key.starts_with("GITHUB_"))
		{
			command.env_remove(key);
		}
	}
	command
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.env("GIT_AUTHOR_NAME", "Fixture")
		.env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
		.env("GIT_COMMITTER_NAME", "Fixture")
		.env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
	command
}

impl ReleaseFixture {
	fn new(name: &str) -> Self {
		let dir = std::env::temp_dir().join(format!("verily-{name}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(dir.join("bin")).expect("failed to create fixture directory");

		let mut fixture = Self {
			dir,
			commit: String::new(),
			off_main: String::new(),
		};
		fixture.write(
			"repo/leptoskit.toml",
			"[app]\nversion = \"1.0.0\"\n[cloud]\nproject = \"verily\"\n\
			 [cloud.environments.production]\nmin = 1\n",
		);
		fixture.write(
			"repo/.leptoskitignore",
			".env.example\nverily_verification/tests/key_attestation/vectors/\n",
		);
		fixture.write("repo/build.json", "{\"build\": 1}\n");
		fixture.git(&["init", "--quiet", "--initial-branch=main"]);
		fixture.git(&["add", "."]);
		fixture.git(&["commit", "--quiet", "-m", "release"]);
		fixture.commit = fixture.git(&["rev-parse", "HEAD"]);
		fixture.git(&["tag", RELEASE_TAG]);
		fixture.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
		fixture.off_main =
			fixture.git(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "unmerged"]);

		let commit = fixture.commit.clone();
		fixture.write(
			"release.json",
			&format!(
				r#"{{"tag_name":"{RELEASE_TAG}","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z"}}"#
			),
		);
		fixture.write(
			"ci.json",
			&format!(
				r#"{{"workflow_runs":[{{"head_sha":"{commit}","head_branch":"main","event":"push","status":"completed","conclusion":"success","created_at":"2026-01-01T00:00:00Z"}}]}}"#
			),
		);
		fixture.write(
			"release_runs.json",
			&format!(
				r#"{{"workflow_runs":[{{"head_sha":"{commit}","head_branch":"{RELEASE_TAG}","event":"push","path":".github/workflows/release.yml","status":"completed","conclusion":"success"}}]}}"#
			),
		);

		fixture.write(&format!("statuses_{commit}.json"), STAGING_RAN);

		let gh = fixture.dir.join("bin/gh");
		fixture.write("bin/gh", FAKE_GH);
		let status = Command::new("chmod")
			.arg("+x")
			.arg(&gh)
			.status()
			.expect("failed to run chmod");
		assert!(status.success(), "chmod failed");
		fixture
	}

	fn write(&self, path: &str, contents: &str) {
		let path = self.dir.join(path);
		fs::create_dir_all(path.parent().expect("fixture paths have a parent"))
			.expect("failed to create fixture directory");
		fs::write(path, contents).expect("failed to write fixture file");
	}

	fn git(&self, args: &[&str]) -> String {
		let output = isolated_command("git", &self.dir.join("repo"))
			.args(args)
			.output()
			.expect("failed to run git");
		assert!(
			output.status.success(),
			"git {args:?} failed: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8_lossy(&output.stdout).trim().to_owned()
	}

	/// Runs `--dedupe` as run 2 of the deploy workflow and returns whether it
	/// would deploy.
	fn deploys(&self, event: &str) -> bool {
		let output = self.check(event, RELEASE_TAG, &self.commit);
		assert!(
			output.status.success(),
			"tool/check_release.sh failed: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		let written = fs::read_to_string(self.dir.join("github_output"))
			.expect("failed to read GITHUB_OUTPUT");
		match written.lines().find(|line| line.starts_with("deploy=")) {
			Some("deploy=true") => true,
			Some("deploy=false") => false,
			other => panic!("unexpected deploy output {other:?}"),
		}
	}

	/// Why the release is refused, or `None` when it may deploy.
	fn refusal(&self, event: &str, tag: &str, commit: &str) -> Option<String> {
		let output = self.check(event, tag, commit);
		(!output.status.success())
			.then(|| String::from_utf8_lossy(&output.stderr).trim().to_owned())
	}

	fn check(&self, event: &str, tag: &str, commit: &str) -> std::process::Output {
		let output_file = self.dir.join("github_output");
		let _ = fs::remove_file(&output_file);
		let path = std::env::var("PATH").unwrap_or_default();
		isolated_command("bash", &self.dir.join("repo"))
			.arg(repo_root().join("tool/check_release.sh"))
			.arg("--dedupe")
			.env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
			.env("FAKE_GH_DIR", &self.dir)
			.env("GITHUB_EVENT_NAME", event)
			.env("GITHUB_REF", "refs/heads/main")
			.env("GITHUB_REF_TYPE", "branch")
			.env("GITHUB_REPOSITORY", REPOSITORY)
			.env("GITHUB_RUN_ID", "2")
			.env("GITHUB_OUTPUT", &output_file)
			.env("RUN_STATUS", "completed")
			.env("RUN_CONCLUSION", "success")
			.env("RUN_EVENT", "push")
			.env("RUN_PATH", ".github/workflows/release.yml")
			.env("RUN_HEAD_REPOSITORY", REPOSITORY)
			.env("RUN_HEAD_FORK", "false")
			.env("RUN_HEAD_SHA", commit)
			.env("RUN_HEAD_BRANCH", tag)
			.env("DISPATCH_TAG", tag)
			.env("DISPATCH_SHA", commit)
			.output()
			.expect("failed to run tool/check_release.sh")
	}
}

/// One run of the deploy workflow as the runs API lists it.
struct PriorRun<'a> {
	id: u32,
	event: &'a str,
	branch: &'a str,
	head_sha: &'a str,
	title: String,
}

fn runs_json(run: &PriorRun<'_>) -> String {
	let PriorRun {
		id,
		event,
		branch,
		head_sha,
		title,
	} = run;
	// Every run claims success: the run's own result must not matter.
	format!(
		r#"{{"workflow_runs":[{{"id":{id},"event":"{event}","head_branch":"{branch}","head_sha":"{head_sha}","display_title":"{title}","path":".github/workflows/deploy.yml","head_repository":{{"full_name":"{REPOSITORY}"}},"status":"completed","conclusion":"success"}}]}}"#
	)
}

/// The jobs of a run: one `(job, step conclusion)` per attempt.
fn jobs_json(attempts: &[(&str, Option<&str>)]) -> String {
	let jobs: Vec<String> = attempts
		.iter()
		.map(|(job, step)| {
			let steps = step.map_or_else(String::new, |conclusion| {
				format!(r#"{{"name":"{DEPLOY_STEP}","conclusion":"{conclusion}"}}"#)
			});
			format!(r#"{{"name":"{job}","conclusion":"success","steps":[{steps}]}}"#)
		})
		.collect();
	format!(r#"{{"jobs":[{}]}}"#, jobs.join(","))
}

#[test]
fn staging_deploys_only_the_checked_tip_of_main() {
	let root = repo_root();
	let staging_yml = fs::read_to_string(root.join(".github/workflows/deploy-staging.yml"))
		.expect("failed to read .github/workflows/deploy-staging.yml");
	let leptoskit_toml =
		fs::read_to_string(root.join("leptoskit.toml")).expect("failed to read leptoskit.toml");
	let deploy_doc = fs::read_to_string(root.join("docs/deploying.md"))
		.expect("failed to read docs/deploying.md");

	for guard in [
		"workflows: [\"ci\"]",
		"github.ref == 'refs/heads/main'",
		"github.event.workflow_run.conclusion == 'success'",
		"github.event.workflow_run.event == 'push'",
		"github.event.workflow_run.head_branch == 'main'",
		"github.event.workflow_run.head_repository.full_name == github.repository",
	] {
		assert!(
			staging_yml.contains(guard),
			"deploy-staging.yml must keep its guard {guard}"
		);
	}
	assert!(
		staging_yml.contains("actions/workflows/ci.yml/runs")
			&& staging_yml.contains(
				r#"-f branch=main -f event=push -f status=success -f head_sha="$tip" --jq .total_count"#
			)
			&& staging_yml.contains(r#"if [ "$passed" -gt 0 ]; then"#)
			&& staging_yml.contains("ref: ${{ steps.head.outputs.commit }}"),
		"staging must deploy only a commit whose own checks passed"
	);
	assert!(
		staging_yml.contains("environment: staging\n")
			&& staging_yml
				.contains("leptoskit cloud deploy --project verily --environment staging\n")
			&& !staging_yml.contains("--environment production"),
		"the staging workflow must name staging alone, since its token could deploy production"
	);
	assert_eq!(
		staging_yml.matches("secrets.").count(),
		1,
		"only the deploy step may read the cloud token"
	);
	assert!(
		staging_yml.contains("tool/install_leptoskit_cli.sh"),
		"staging must deploy with the CLI the Dockerfile pins"
	);
	assert!(
		leptoskit_toml.contains("[cloud.environments.staging]"),
		"leptoskit.toml must size the staging environment"
	);
	assert!(
		deploy_doc.contains("deploy-staging.yml"),
		"docs/deploying.md must describe the staging workflow"
	);
	// `lk cloud` takes production when no environment is named.
	let mut in_block = false;
	for line in deploy_doc.lines() {
		if line.trim_start().starts_with("```") {
			in_block = !in_block;
			continue;
		}
		let commands: Vec<&str> = if in_block {
			vec![line]
		} else {
			line.split('`').skip(1).step_by(2).collect()
		};
		for command in commands {
			let acts_on_one = [
				"lk cloud secret",
				"lk cloud var",
				"lk cloud domain",
				"lk cloud rollback",
				"lk cloud db",
				"lk cloud status",
				"lk cloud logs",
				"lk cloud deployments",
				"lk cloud estimate",
			]
			.iter()
			.any(|name| command.contains(name));
			assert!(
				!acts_on_one || command.contains("--environment"),
				"docs/deploying.md must name the environment in: {command}"
			);
		}
	}
}

#[test]
fn deploy_dedupe_counts_only_a_successful_deploy_step_from_main() {
	let fixture = ReleaseFixture::new("dedupe");
	let commit = fixture.commit.as_str();
	let title = format!("deploy {RELEASE_TAG}@{commit}");
	let succeeded = jobs_json(&[("deploy", Some("success"))]);
	let prior = |event| PriorRun {
		id: 1,
		event,
		branch: "main",
		head_sha: commit,
		title: title.clone(),
	};

	fixture.write("deploy_runs.json", r#"{"workflow_runs":[]}"#);
	for event in ["workflow_run", "workflow_dispatch"] {
		assert!(fixture.deploys(event), "a first release must deploy");
	}

	// A replay skips, whichever signal deployed first.
	fixture.write("jobs_1.json", &succeeded);
	for (first, second) in [
		("workflow_run", "workflow_dispatch"),
		("workflow_dispatch", "workflow_run"),
	] {
		fixture.write("deploy_runs.json", &runs_json(&prior(first)));
		assert!(!fixture.deploys(second), "{second} must not replay {first}");
	}

	// A re-run of the run that deployed skips, whatever its later attempts did.
	fixture.write(
		"deploy_runs.json",
		&runs_json(&PriorRun {
			id: 2,
			..prior("workflow_run")
		}),
	);
	fixture.write(
		"jobs_2.json",
		&jobs_json(&[("deploy", Some("success")), ("deploy", Some("failure"))]),
	);
	assert!(
		!fixture.deploys("workflow_run"),
		"an earlier attempt of the same run already deployed"
	);

	// A matching, green run is not a deployment without its deploy step.
	fixture.write("deploy_runs.json", &runs_json(&prior("workflow_dispatch")));
	for (case, jobs) in [
		("skipped step", jobs_json(&[("deploy", Some("skipped"))])),
		("failed step", jobs_json(&[("deploy", Some("failure"))])),
		("skipped job", jobs_json(&[("deploy", None)])),
		("another job", jobs_json(&[("preflight", Some("success"))])),
	] {
		fixture.write("jobs_1.json", &jobs);
		assert!(fixture.deploys("workflow_run"), "{case} must not suppress");
	}

	// Neither is a successful step from anything but main's workflow.
	fixture.write("jobs_1.json", &succeeded);
	let other_commit = format!("deploy {RELEASE_TAG}@{}", fixture.off_main);
	for (case, run) in [
		(
			"off-main branch",
			PriorRun {
				branch: "feat/x",
				..prior("workflow_dispatch")
			},
		),
		(
			"off-main ref named main",
			PriorRun {
				head_sha: &fixture.off_main,
				..prior("workflow_dispatch")
			},
		),
		("pull request", prior("pull_request")),
		(
			"another commit",
			PriorRun {
				title: other_commit,
				..prior("workflow_run")
			},
		),
		(
			"another tag",
			PriorRun {
				title: format!("deploy v0.9.0@{commit}"),
				..prior("workflow_run")
			},
		),
	] {
		fixture.write("deploy_runs.json", &runs_json(&run));
		assert!(fixture.deploys("workflow_run"), "{case} must not suppress");
	}
}

/// The answers GitHub gives about a release `tag` at `commit`.
fn write_release(fixture: &ReleaseFixture, tag: &str, commit: &str, release_event: &str) {
	fixture.write(
		"release.json",
		&format!(
			r#"{{"tag_name":"{tag}","draft":false,"prerelease":false,"published_at":"2026-01-02T00:00:00Z"}}"#
		),
	);
	fixture.write(
		"release_runs.json",
		&format!(
			r#"{{"workflow_runs":[{{"head_sha":"{commit}","head_branch":"{tag}","event":"{release_event}","path":".github/workflows/release.yml","status":"completed","conclusion":"success"}}]}}"#
		),
	);
}

#[test]
fn only_code_that_staging_ran_is_released() {
	let fixture = ReleaseFixture::new("staging");
	fixture.write("deploy_runs.json", r#"{"workflow_runs":[]}"#);
	let statuses = format!("statuses_{}.json", fixture.commit);

	assert!(fixture.deploys("workflow_run"));
	for (case, answer) in [
		("never deployed", "[]"),
		(
			"another check passed",
			r#"[{"context":"lint","state":"success"}]"#,
		),
		(
			"the newest answer counts",
			r#"[{"context":"staging","state":"failure"},{"context":"staging","state":"success"}]"#,
		),
	] {
		fixture.write(&statuses, answer);
		let refusal = fixture
			.refusal("workflow_run", RELEASE_TAG, &fixture.commit)
			.unwrap_or_else(|| panic!("{case}: released without staging"));
		assert!(refusal.contains("staging never ran"), "{case}: {refusal}");
	}
}

#[test]
fn a_release_cut_ships_the_commit_it_froze() {
	let fixture = ReleaseFixture::new("cut");
	fixture.write("deploy_runs.json", r#"{"workflow_runs":[]}"#);
	let manifest = |version: &str| format!("[package]\nversion = \"{version}\"\n");
	let lock =
		|version: &str| format!("[[package]]\nname = \"verily_kit\"\nversion = \"{version}\"\n");
	let settings = fs::read_to_string(fixture.dir.join("repo/leptoskit.toml"))
		.expect("failed to read the fixture settings");

	// The commit to release, and one that landed after it.
	fixture.write("repo/Cargo.toml", &manifest("1.0.0"));
	fixture.write("repo/Cargo.lock", &lock("1.0.0"));
	fixture.git(&["add", "."]);
	fixture.git(&["commit", "--quiet", "-m", "feat: ready"]);
	let base = fixture.git(&["rev-parse", "HEAD"]);
	fixture.write("repo/later.txt", "later\n");
	fixture.git(&["add", "."]);
	fixture.git(&["commit", "--quiet", "-m", "feat: later"]);
	fixture.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);

	let cut = |code: Option<&str>, build: u32, tag: &str| {
		let version = &tag[1..];
		fixture.git(&["checkout", "--quiet", "--detach", &base]);
		fixture.write("repo/Cargo.toml", &manifest(version));
		fixture.write("repo/Cargo.lock", &lock(version));
		fixture.write(
			"repo/leptoskit.toml",
			&settings.replace("version = \"1.0.0\"", &format!("version = \"{version}\"")),
		);
		fixture.write("repo/build.json", &format!("{{\"build\": {build}}}\n"));
		fixture.write(
			"repo/.monochange/releases/abc/release.json",
			&format!(r#"{{"version":"{version}","cut_base_commit":"{base}"}}"#),
		);
		if let Some(code) = code {
			fixture.write("repo/code.txt", code);
		}
		fixture.git(&["add", "."]);
		fixture.git(&["commit", "--quiet", "-m", "release"]);
		fixture.git(&["tag", tag]);
		fixture.git(&["rev-parse", "HEAD"])
	};
	let ci = |commit: &str| {
		format!(
			r#"{{"workflow_runs":[{{"head_sha":"{commit}","head_branch":"main","event":"push","status":"completed","conclusion":"success","created_at":"2026-01-02T00:00:00Z"}}]}}"#
		)
	};

	let release = cut(None, 2, "v1.0.1");
	write_release(&fixture, "v1.0.1", &release, "workflow_dispatch");
	let refusal = |event| fixture.refusal(event, "v1.0.1", &release);

	// The checks and staging answer for the frozen commit, not for the cut.
	fixture.write("ci.json", &ci(&release));
	fixture.write(&format!("statuses_{base}.json"), STAGING_RAN);
	assert!(
		refusal("workflow_dispatch").is_some_and(|why| why.contains("no push run on main")),
		"checks of the cut itself say nothing about main"
	);
	fixture.write("ci.json", &ci(&base));
	fixture.write(&format!("statuses_{base}.json"), "[]");
	assert!(
		refusal("workflow_dispatch").is_some_and(|why| why.contains("staging never ran")),
		"a cut of a commit that staging never ran must not deploy"
	);
	fixture.write(&format!("statuses_{base}.json"), STAGING_RAN);
	assert_eq!(refusal("workflow_dispatch"), None);

	// A run on a branch of that name would look like the tag's.
	fixture.git(&["update-ref", "refs/remotes/origin/v1.0.1", &release]);
	assert!(
		refusal("workflow_dispatch").is_some_and(|why| why.contains("a branch is named v1.0.1")),
		"a branch must not stand in for the tag"
	);
	fixture.git(&["update-ref", "-d", "refs/remotes/origin/v1.0.1"]);

	// A stray tag blocks nothing, a newer release does.
	fixture.git(&["tag", "v9.0.0", &fixture.off_main]);
	fixture.git(&["tag", "v9.0.1", &base]);
	assert_eq!(refusal("workflow_dispatch"), None);
	cut(None, 3, "v1.0.2");
	assert!(
		refusal("workflow_dispatch").is_some_and(|why| why.contains("newer stable release v1.0.2")),
		"a newer release cut must stop an older one"
	);

	// A cut that brings code of its own is no release.
	let other = cut(Some("not on main\n"), 4, "v1.0.3");
	write_release(&fixture, "v1.0.3", &other, "workflow_dispatch");
	assert!(
		fixture
			.refusal("workflow_dispatch", "v1.0.3", &other)
			.is_some_and(|why| why.contains("it changes code.txt")),
		"code that isn't on main must not deploy"
	);
}

/// The git commands of a workflow or script that name a remote branch the short
/// way. What `die`, `fail` and `echo` print doesn't count.
fn short_remote_refs(text: &str) -> Vec<&str> {
	text.lines()
		.filter(|line| !line.trim_start().starts_with('#'))
		.filter(|line| {
			let command = ["die \"", "fail \"", "echo \""]
				.iter()
				.filter_map(|message| line.find(message))
				.min()
				.map_or(*line, |end| &line[..end]);
			command.contains("git ")
				&& command
					.match_indices("origin/")
					.any(|(at, _)| !command[..at].ends_with("refs/remotes/"))
		})
		.collect()
}

#[test]
fn a_tag_cannot_stand_in_for_main() {
	assert_eq!(
		short_remote_refs(
			"# git show origin/main:a\ngit show refs/remotes/origin/main:a || die \"not on origin/main\"\n"
		),
		Vec::<&str>::new()
	);
	assert_eq!(
		short_remote_refs("git show \"origin/$BRANCH:a\" || fail \"no a\"\n").len(),
		1
	);

	let root = repo_root();
	let tracked = Command::new("git")
		.args(["ls-files", "--", ".github", "tool"])
		.current_dir(&root)
		.output()
		.expect("failed to list the workflows and tools");
	assert!(tracked.status.success(), "git ls-files failed");
	let mut read = 0;
	for path in String::from_utf8_lossy(&tracked.stdout).lines() {
		let Ok(text) = fs::read_to_string(root.join(path)) else {
			continue;
		};
		read += 1;
		assert_eq!(
			short_remote_refs(&text),
			Vec::<&str>::new(),
			"{path}: git takes a tag named origin/main before the branch, so write refs/remotes/origin/main"
		);
	}
	assert!(read > 10, "the workflows and tools were not read");
}

#[test]
fn a_check_of_a_release_counts_only_when_it_names_a_commit() {
	let root = repo_root();
	for (path, uses) in [
		(".github/workflows/android-store.yml", 2),
		(".github/workflows/ios-store.yml", 2),
		(".github/workflows/release.yml", 1),
		("tool/store/android/release.sh", 1),
	] {
		let text = fs::read_to_string(root.join(path)).expect("failed to read a store workflow");
		let count = |what: &str| text.matches(what).count();
		assert_eq!(
			(
				count("bash -c \"$release_source\""),
				count("$source_sha =~ ^[0-9a-f]{40}$")
			),
			(uses, uses),
			"{path}: an empty tool/release_source.sh succeeds, so each answer must be one commit"
		);
	}
}

#[test]
fn graduating_releases_only_what_main_and_staging_have_seen() {
	let root = repo_root();
	let read = |path: &str| {
		fs::read_to_string(root.join(path)).unwrap_or_else(|_| panic!("failed to read {path}"))
	};
	let graduate = read(".github/workflows/graduate.yml");
	let staging = read(".github/workflows/deploy-staging.yml");
	let monochange = read("monochange.toml");

	for guard in [
		"github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'",
		"git merge-base --is-ancestor \"$commit\" refs/remotes/origin/main",
		"select(.context == \"staging\")",
		"git show refs/remotes/origin/main:tool/release_source.sh",
		"needs: check",
		"step publish-release --from-ref HEAD --draft",
		"cancel-in-progress: false\n      queue: max\n",
		"[ \"$run\" != \"$before\" ]",
		"select(.head_branch == env.TAG)",
	] {
		assert!(
			graduate.contains(guard),
			"graduate.yml must keep its guard {guard}"
		);
	}
	assert!(
		read(".github/workflows/deploy.yml").contains("cancel-in-progress: false\n  queue: max\n"),
		"a run that deploys nothing must not cancel a release that waits"
	);
	for written in ["**/.monochange/**", "CHANGELOG.md"] {
		assert!(
			read("dprint.json").contains(&format!("\"{written}\"")),
			"monochange writes {written} its own way, and main must stay green after a release"
		);
	}
	assert!(
		!graduate.contains("secrets.") && !graduate.contains("environment:"),
		"graduating must not reach the cloud: publishing the release deploys it"
	);
	assert!(
		staging.contains("needs: staging\n")
			&& staging.contains("-f state=success -f context=staging"),
		"deploy-staging.yml must mark the commits that staging ran"
	);
	assert_eq!(
		extract_toml_string(&monochange, "source.pull_requests", "strategy").as_deref(),
		Some("cut"),
		"a release must freeze its commit while main moves on"
	);
	assert_eq!(
		extract_toml_string(&monochange, "source.pull_requests.cut", "trigger").as_deref(),
		Some("manual"),
		"only a person starts a release"
	);
}

/// Why a changeset can't be a line of the app's next release.
fn changeset_problem(app: &str, text: &str) -> Option<&'static str> {
	const BUMPS: [&str; 3] = ["patch", "minor", "major"];
	// The kinds of change that monochange knows without being told.
	const TYPES: [&str; 8] = [
		"breaking", "change", "docs", "feat", "fix", "refactor", "security", "test",
	];
	let Some((front, body)) = text
		.strip_prefix("---\n")
		.and_then(|rest| rest.split_once("\n---\n"))
	else {
		return Some("it has no complete frontmatter");
	};
	if body.trim().is_empty() {
		return Some("it says nothing");
	}
	let mut lines = front.lines();
	let Some((package, value)) = lines.next().and_then(|line| line.split_once(':')) else {
		return Some("it names no package");
	};
	if package.trim_matches('"') != app {
		return Some("it is for another package");
	}
	let mut fields = BTreeSet::new();
	for line in lines {
		let Some((field, value)) = line
			.strip_prefix("  ")
			.and_then(|field| field.split_once(": "))
		else {
			return Some("it is for more than the app");
		};
		let known = match field {
			"bump" => BUMPS.contains(&value),
			"type" => TYPES.contains(&value),
			"version" => {
				value.split('.').count() == 3
					&& value.split('.').all(|part| part.parse::<u32>().is_ok())
			}
			_ => false,
		};
		if !known || !fields.insert(field) {
			return Some("it has a field that monochange can't use");
		}
	}
	let value = value.trim();
	let known = if value.is_empty() {
		!fields.is_empty()
	} else {
		fields.is_empty() && (BUMPS.contains(&value) || TYPES.contains(&value))
	};
	(!known).then_some("monochange doesn't know its bump")
}

/// monochange refuses a changeset for a package it doesn't know, and any other
/// Markdown file beside it, a README too. Then no release can be made until
/// `main` has a fix that staging ran.
#[test]
fn every_changeset_is_for_the_app() {
	let root = repo_root();
	let read = |path: &Path| {
		fs::read_to_string(path).unwrap_or_else(|_| panic!("failed to read {}", path.display()))
	};
	let app = extract_toml_string(&read(&root.join("Cargo.toml")), "package", "name")
		.expect("the root Cargo.toml must name the app's package");
	assert!(
		read(&root.join("monochange.toml")).contains(&format!("\n[package.{app}]\n")),
		"monochange.toml must release {app}"
	);
	assert!(
		read(&root.join("tool/write_release_notes.sh"))
			.contains(&format!("'---\\n{app}: %s\\n---")),
		"the notes from titles must be for {app}"
	);

	for good in [
		"---\napp: major\n---\n\n# Change\n",
		"---\napp: feat\n---\n\n# Change\n",
		"---\n\"app\":\n  bump: patch\n  type: feat\n---\nChange\n",
		"---\napp:\n  bump: major\n  version: 1.0.0\n---\n\n# Change\n",
	] {
		assert_eq!(changeset_problem("app", good), None, "{good}");
	}
	for bad in [
		"# How to write one\n",
		"---\napp: major\n\n# Change\n",
		"---\napp: major\n---\n\n",
		"---\napp: nonsense\n---\n\n# Change\n",
		"---\napp:\n---\n\n# Change\n",
		"---\napp: none\n---\n\n# Change\n",
		"---\napp:\n  bump: nonsense\n---\n\n# Change\n",
		"---\napp:\n  bump: patch\n  bump: major\n---\n\n# Change\n",
		"---\napp: major\n  bump: major\n---\n\n# Change\n",
		"---\nother: major\n---\n\n# Change\n",
		"---\napp: major\nother: major\n---\n\n# Change\n",
	] {
		assert!(changeset_problem("app", bad).is_some(), "accepted: {bad}");
	}

	let Ok(changesets) = fs::read_dir(root.join(".changeset")) else {
		return;
	};
	for changeset in changesets {
		let path = changeset.expect("readable .changeset").path();
		if path.extension().is_some_and(|kind| kind == "md") {
			let problem = changeset_problem(&app, &read(&path));
			assert_eq!(problem, None, "{} can't be released", path.display());
		}
	}
}
