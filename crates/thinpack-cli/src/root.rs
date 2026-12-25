// Workspace discovery follows Deno's `deno_config` workspace implementation
// (denoland/deno, MIT):
// - `libs/config/workspace/discovery.rs`: `discover_workspace_config_files`,
//   `handle_workspace_with_members`, and `resolve_workspace_for_config_folder`.
// - `libs/package_json/lib.rs`: `PackageJson::load_from_value` for the
//   `workspaces` array and `{ "packages": [...] }` object forms.
// - `libs/config/glob/mod.rs`: `PathOrPattern::from_relative`, `GlobPattern`,
//   `is_glob_pattern`, and `match_options` for member glob matching.
// - `cli/util/pnpm_workspace.rs`: `parse_pnpm_workspace` and
//   `collect_string_seq` for the pnpm `packages` list semantics.

use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use globset::{GlobBuilder, GlobSetBuilder};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use thinpack_resolve::{FileSystem as _, HostFs, normalize};

/// Resolve the payload's project root, honoring an explicit `--root` or
/// discovering the entry's package or workspace root.
pub(crate) fn project_root(entry: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(root) = explicit {
        return explicit_root(entry, root);
    }
    detected_root(entry)
}

fn explicit_root(entry: &Path, root: &Path) -> Result<PathBuf> {
    let root = normalize(&std::path::absolute(root)?);
    let metadata = fs::metadata(&root)
        .with_context(|| format!("--root {}: cannot read directory", root.display()))?;
    if !metadata.is_dir() {
        bail!("--root {} is not a directory", root.display());
    }
    let contained = entry.starts_with(&root)
        || HostFs
            .realpath(entry)
            .ok()
            .zip(HostFs.realpath(&root).ok())
            .is_some_and(|(canonical_entry, canonical_root)| {
                canonical_entry.starts_with(&canonical_root)
            });
    if !contained {
        bail!(
            "entry {} is outside --root {}; the project root must contain the entry",
            entry.display(),
            root.display()
        );
    }
    Ok(root)
}

fn detected_root(entry: &Path) -> Result<PathBuf> {
    let directory = entry
        .parent()
        .ok_or_else(|| anyhow!("entry has no parent directory"))?;
    let mut node_modules_root = None;
    let mut package_root = None;
    for ancestor in directory.ancestors() {
        let has_package_json = ancestor.join("package.json").is_file();
        let has_thinpack_json = ancestor.join("thinpack.json").is_file();
        if has_package_json || has_thinpack_json {
            if !thinpack_resolve::is_under_node_modules(ancestor) {
                package_root = Some(ancestor.to_path_buf());
                break;
            }
            if has_package_json {
                // Keep the nearest package manifest under node_modules as a fallback
                // for packing an installed package bin without an outer project manifest.
                node_modules_root.get_or_insert_with(|| ancestor.to_path_buf());
            }
        }
    }
    let Some(package_root) = package_root else {
        if let Some(root) = node_modules_root {
            return Ok(root);
        }
        return Ok(workspace_root(directory)?.unwrap_or_else(|| directory.to_path_buf()));
    };
    Ok(workspace_root(&package_root)?.unwrap_or(package_root))
}

/// Find the nearest ancestor workspace whose declared members include
/// `package_root`. A workspace declaration that does not include the package is
/// a boundary: detection does not climb past it into an unrelated parent,
/// matching Deno's `handle_workspace_with_members` fallback to the start folder.
fn workspace_root(package_root: &Path) -> Result<Option<PathBuf>> {
    if thinpack_resolve::is_under_node_modules(package_root) {
        return Ok(None);
    }
    for ancestor in package_root.ancestors().skip(1) {
        let mut declared = false;
        let manifest = ancestor.join("package.json");
        if manifest.is_file()
            && let Some(patterns) = read_workspaces(&manifest)?
        {
            declared = true;
            if workspace_matches(ancestor, package_root, &patterns)? {
                return Ok(Some(ancestor.to_path_buf()));
            }
        }
        let pnpm = ancestor.join("pnpm-workspace.yaml");
        if pnpm.is_file() {
            let patterns = read_pnpm_workspaces(&pnpm)?;
            declared = true;
            if workspace_matches(ancestor, package_root, &patterns)? {
                return Ok(Some(ancestor.to_path_buf()));
            }
        }
        if declared {
            break;
        }
    }
    Ok(None)
}

macro_rules! ignore_json_scalars {
    ($value:expr) => {
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
    };
}

struct WorkspaceManifest {
    workspaces: Option<Vec<String>>,
}

impl<'de> Deserialize<'de> for WorkspaceManifest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ManifestVisitor;
        impl<'de> Visitor<'de> for ManifestVisitor {
            type Value = WorkspaceManifest;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("package manifest JSON")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut workspaces = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "workspaces" {
                        workspaces = map.next_value::<WorkspacesField>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(WorkspaceManifest { workspaces })
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(WorkspaceManifest { workspaces: None })
            }

            ignore_json_scalars!(WorkspaceManifest { workspaces: None });
        }
        deserializer.deserialize_any(ManifestVisitor)
    }
}

struct WorkspacesField(Option<Vec<String>>);

impl<'de> Deserialize<'de> for WorkspacesField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FieldVisitor;
        impl<'de> Visitor<'de> for FieldVisitor {
            type Value = WorkspacesField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("workspaces array or object")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                Ok(WorkspacesField(Some(read_pattern_seq(seq)?)))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut packages = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "packages" {
                        packages = map.next_value::<PatternListField>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(WorkspacesField(packages))
            }

            ignore_json_scalars!(WorkspacesField(None));
        }
        deserializer.deserialize_any(FieldVisitor)
    }
}

struct PatternListField(Option<Vec<String>>);

impl<'de> Deserialize<'de> for PatternListField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ListVisitor;
        impl<'de> Visitor<'de> for ListVisitor {
            type Value = PatternListField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("workspace packages array")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                Ok(PatternListField(Some(read_pattern_seq(seq)?)))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(PatternListField(None))
            }

            ignore_json_scalars!(PatternListField(None));
        }
        deserializer.deserialize_any(ListVisitor)
    }
}

struct PatternEntry(Option<String>);

impl<'de> Deserialize<'de> for PatternEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EntryVisitor;
        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = PatternEntry;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("workspace pattern string or number")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(Some(value.to_owned())))
            }
            fn visit_string<E: de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(Some(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(Some(value.to_string())))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(Some(value.to_string())))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(Some(value.to_string())))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(None))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(PatternEntry(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(PatternEntry(None))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(PatternEntry(None))
            }
        }
        deserializer.deserialize_any(EntryVisitor)
    }
}

fn read_pattern_seq<'de, A: SeqAccess<'de>>(
    mut seq: A,
) -> std::result::Result<Vec<String>, A::Error> {
    let mut patterns = Vec::with_capacity(seq.size_hint().unwrap_or(0));
    while let Some(entry) = seq.next_element::<PatternEntry>()? {
        if let Some(pattern) = entry.0 {
            patterns.push(pattern);
        }
    }
    Ok(patterns)
}

/// Extract workspace member patterns from `package.json`, following Deno's
/// `PackageJson::load_from_value`: `workspaces` may be an array of globs or an
/// object with a `packages` array, and unknown shapes are ignored.
fn read_workspaces(manifest: &Path) -> Result<Option<Vec<String>>> {
    let bytes = fs::read(manifest)
        .with_context(|| format!("{}: cannot read package manifest", manifest.display()))?;
    let parsed: WorkspaceManifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid package manifest", manifest.display()))?;
    Ok(parsed.workspaces)
}

fn read_pnpm_workspaces(path: &Path) -> Result<Vec<String>> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("{}: cannot read pnpm workspace file", path.display()))?;
    parse_pnpm_packages(&contents).with_context(|| format!("{}: invalid YAML", path.display()))
}

/// Parse the pnpm `packages` list, mirroring Deno's `parse_pnpm_workspace` and
/// `collect_string_seq` (which read a block or flow sequence of scalars and
/// return no members for a file without a `packages` list).
fn parse_pnpm_packages(contents: &str) -> Result<Vec<String>> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut offset = 0;
    while offset < contents.len() {
        let line_start = offset;
        let (raw_line, next_offset) = next_line(contents, offset);
        offset = next_offset;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(after_key) = line.strip_prefix("packages:") else {
            continue;
        };
        if !after_key.is_empty() && !after_key.starts_with([' ', '\t']) {
            continue;
        }
        let value = after_key.trim_start_matches([' ', '\t']);
        if value.starts_with('[') {
            let value_start = line_start + (line.len() - value.len());
            return parse_flow_sequence(&contents[value_start..]);
        }
        return match strip_inline_comment(value).trim_end_matches([' ', '\t']) {
            "" => parse_block_sequence(&contents[offset..]),
            "null" | "~" => Ok(Vec::new()),
            _ => bail!("`packages` must be a list"),
        };
    }
    Ok(Vec::new())
}

fn next_line(input: &str, start: usize) -> (&str, usize) {
    input[start..].find('\n').map_or_else(
        || (&input[start..], input.len()),
        |len| (&input[start..start + len], start + len + 1),
    )
}

fn strip_inline_comment(input: &str) -> &str {
    let bytes = input.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'#' && (index == 0 || matches!(bytes[index - 1], b' ' | b'\t')) {
            return &input[..index];
        }
    }
    input
}

fn parse_block_sequence(rest: &str) -> Result<Vec<String>> {
    let mut patterns = Vec::new();
    let mut offset = 0;
    while offset < rest.len() {
        let (raw_line, next_offset) = next_line(rest, offset);
        offset = next_offset;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let item = trimmed
            .strip_prefix('-')
            .filter(|after| after.is_empty() || after.starts_with([' ', '\t']));
        let Some(after_dash) = item else {
            if line.starts_with([' ', '\t']) {
                if patterns.is_empty() {
                    bail!("`packages` must be a list");
                }
                bail!("workspace package entries must be strings");
            }
            break;
        };
        patterns.push(parse_block_scalar(
            after_dash.trim_start_matches([' ', '\t']),
        )?);
    }
    Ok(patterns)
}

fn parse_block_scalar(input: &str) -> Result<String> {
    let Some((value, tail)) = parse_maybe_quoted(input)? else {
        return parse_plain_scalar(strip_inline_comment(input).trim_end_matches([' ', '\t']));
    };
    let trimmed = tail.trim_start_matches([' ', '\t']);
    if trimmed.is_empty() || (trimmed.starts_with('#') && trimmed.len() < tail.len()) {
        Ok(value)
    } else {
        bail!("unexpected trailing characters in `packages` entry")
    }
}

fn parse_flow_sequence(input: &str) -> Result<Vec<String>> {
    let mut rest = &input[1..];
    let mut patterns = Vec::new();
    loop {
        rest = skip_flow_ws_and_comments(rest);
        if let Some(after_close) = rest.strip_prefix(']') {
            let (raw_tail, _) = next_line(after_close, 0);
            let tail = raw_tail
                .strip_suffix('\r')
                .unwrap_or(raw_tail)
                .trim_start_matches([' ', '\t']);
            if !tail.is_empty() && !tail.starts_with('#') {
                bail!("unexpected content after `]` in `packages`");
            }
            return Ok(patterns);
        }
        if rest.is_empty() {
            bail!("unclosed flow sequence in `packages`");
        }
        let (entry, remaining) = if let Some(parsed) = parse_maybe_quoted(rest)? {
            parsed
        } else {
            let end = find_flow_scalar_end(rest);
            let value = parse_plain_scalar(rest[..end].trim_end_matches([' ', '\t']))?;
            (value, &rest[end..])
        };
        patterns.push(entry);
        rest = skip_flow_ws_and_comments(remaining);
        if let Some(after_comma) = rest.strip_prefix(',') {
            rest = after_comma;
        } else if !rest.starts_with(']') {
            if rest.is_empty() {
                bail!("unclosed flow sequence in `packages`");
            }
            bail!("expected `,` or `]` in `packages` list");
        }
    }
}

fn skip_flow_ws_and_comments(mut input: &str) -> &str {
    loop {
        let trimmed = input.trim_start_matches([' ', '\t', '\r', '\n']);
        if let Some(after_hash) = trimmed.strip_prefix('#') {
            input = after_hash
                .find('\n')
                .map_or("", |newline| &after_hash[newline + 1..]);
            continue;
        }
        return trimmed;
    }
}

fn find_flow_scalar_end(input: &str) -> usize {
    let bytes = input.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if matches!(byte, b',' | b']' | b'\r' | b'\n')
            || (byte == b'#' && index > 0 && matches!(bytes[index - 1], b' ' | b'\t'))
        {
            return index;
        }
    }
    input.len()
}

fn parse_maybe_quoted(input: &str) -> Result<Option<(String, &str)>> {
    if let Some(rest) = input.strip_prefix('\'') {
        let mut chars = rest.char_indices();
        let mut value = String::new();
        while let Some((index, ch)) = chars.next() {
            if ch == '\'' {
                if chars.as_str().starts_with('\'') {
                    chars.next();
                    value.push('\'');
                } else {
                    return Ok(Some((value, &rest[index + 1..])));
                }
            } else {
                value.push(ch);
            }
        }
        bail!("unterminated single-quoted string in `packages`");
    }
    if let Some(rest) = input.strip_prefix('"') {
        let mut chars = rest.char_indices();
        let mut value = String::new();
        while let Some((index, ch)) = chars.next() {
            match ch {
                '"' => return Ok(Some((value, &rest[index + 1..]))),
                '\\' => match chars.next() {
                    Some((_, '\\')) => value.push('\\'),
                    Some((_, '"')) => value.push('"'),
                    Some((_, 'n')) => value.push('\n'),
                    Some((_, 'r')) => value.push('\r'),
                    Some((_, 't')) => value.push('\t'),
                    Some((_, esc)) => bail!("unsupported escape sequence `\\{esc}` in `packages`"),
                    None => bail!("unterminated escape sequence in `packages`"),
                },
                _ => value.push(ch),
            }
        }
        bail!("unterminated double-quoted string in `packages`");
    }
    Ok(None)
}

fn parse_plain_scalar(scalar: &str) -> Result<String> {
    if scalar.is_empty()
        || scalar.starts_with(['[', '{'])
        || scalar.contains(": ")
        || scalar.ends_with(':')
    {
        bail!("workspace package entries must be strings");
    }
    Ok(scalar.to_owned())
}

struct LiteralRule {
    order: usize,
    negated: bool,
    path: PathBuf,
}

struct GlobRule {
    order: usize,
    negated: bool,
}

struct CompiledGlobs {
    set: globset::GlobSet,
    rules: Vec<GlobRule>,
}

/// Workspace member matching mirrors Deno's `PathOrPattern::from_relative` and
/// `GlobPattern` from `libs/config/glob/mod.rs`. Literal members resolve to a
/// normalized path; glob members compile together into a `globset::GlobSet`
/// matched against workspace-relative paths with `[` and `]` treated literally.
struct WorkspaceMatchers {
    literals: Vec<LiteralRule>,
    globs: Option<CompiledGlobs>,
}

impl WorkspaceMatchers {
    fn compile(root: &Path, patterns: &[String]) -> Result<Self> {
        let mut literals = Vec::new();
        let mut glob_builder = GlobSetBuilder::new();
        let mut glob_rules = Vec::new();

        for (order, raw_member) in patterns.iter().enumerate() {
            if raw_member.trim().is_empty() {
                continue;
            }
            let (negated, raw_pattern) = raw_member
                .strip_prefix('!')
                .map_or((false, raw_member.as_str()), |rest| (true, rest));
            let normalized = raw_pattern.replace('\\', "/");
            if is_glob_pattern(&normalized) {
                let mut trimmed = normalized.as_str();
                while let Some(rest) = trimmed.strip_prefix("./") {
                    trimmed = rest;
                }
                let trimmed = trimmed.trim_end_matches('/');
                let member_pattern = if trimmed.is_empty() {
                    "package.json".to_owned()
                } else {
                    format!("{trimmed}/package.json")
                };
                let text = escape_brackets(&member_pattern);
                let glob = GlobBuilder::new(&text)
                    .case_insensitive(true)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .with_context(|| format!("invalid workspace member pattern `{raw_member}`"))?;
                glob_builder.add(glob);
                glob_rules.push(GlobRule { order, negated });
            } else {
                let trimmed = normalized.trim_end_matches('/');
                let path = if trimmed.is_empty() {
                    normalize(&root.join("package.json"))
                } else {
                    normalize(&root.join(trimmed).join("package.json"))
                };
                literals.push(LiteralRule {
                    order,
                    negated,
                    path,
                });
            }
        }

        let globs = if glob_rules.is_empty() {
            None
        } else {
            let set = glob_builder
                .build()
                .context("failed to build workspace member glob set")?;
            Some(CompiledGlobs {
                set,
                rules: glob_rules,
            })
        };
        Ok(Self { literals, globs })
    }

    fn matches(
        &self,
        member_manifest: &Path,
        relative_manifest: &str,
        has_leading_dot: bool,
    ) -> bool {
        // Deno's `PathOrPatternSet::matches_path_detail` checks members in reverse
        // order, so the last matching include or negation wins.
        let mut best: Option<(usize, bool)> = None;
        for rule in &self.literals {
            if member_manifest.starts_with(&rule.path)
                && best.is_none_or(|(prev, _)| rule.order > prev)
            {
                best = Some((rule.order, rule.negated));
            }
        }
        if let Some(globs) = &self.globs {
            let mut matched = globs.set.matches(relative_manifest);
            if has_leading_dot && !matched.is_empty() {
                // Enforce `require_literal_leading_dot`: for each dot-prefixed
                // segment in `relative`, reject any glob that still matches
                // when that leading `.` is replaced with `\0`.
                let mut disallowed = Vec::new();
                let segments: Vec<&str> = relative_manifest.split('/').collect();
                for (dot_index, segment) in segments[..segments.len() - 1].iter().enumerate() {
                    if !segment.starts_with('.') {
                        continue;
                    }
                    let mut probe = String::with_capacity(relative_manifest.len());
                    for (index, part) in segments.iter().enumerate() {
                        if index > 0 {
                            probe.push('/');
                        }
                        if index == dot_index {
                            probe.push('\0');
                            probe.push_str(&part[1..]);
                        } else {
                            probe.push_str(part);
                        }
                    }
                    globs.set.matches_into(&probe, &mut disallowed);
                    if !disallowed.is_empty() {
                        matched.retain(|index| !disallowed.contains(index));
                        if matched.is_empty() {
                            break;
                        }
                    }
                }
            }
            for index in matched {
                let rule = &globs.rules[index];
                if best.is_none_or(|(prev, _)| rule.order > prev) {
                    best = Some((rule.order, rule.negated));
                }
            }
        }
        best.is_some_and(|(_, negated)| !negated)
    }
}

fn workspace_matches(root: &Path, package_root: &Path, patterns: &[String]) -> Result<bool> {
    let Ok(relative) = package_root.strip_prefix(root) else {
        return Ok(false);
    };
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| component.as_os_str() == "node_modules")
    {
        return Ok(false);
    }
    let has_leading_dot = relative
        .components()
        .any(|component| component.as_os_str().to_string_lossy().starts_with('.'));
    let relative_manifest = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .chain(std::iter::once(Cow::Borrowed("package.json")))
        .collect::<Vec<_>>()
        .join("/");
    let member_manifest = package_root.join("package.json");
    let matchers = WorkspaceMatchers::compile(root, patterns)?;
    Ok(matchers.matches(&member_manifest, &relative_manifest, has_leading_dot))
}

/// Only `*`, `?`, and `{` trigger glob matching; URLs are never treated as path globs.
fn is_glob_pattern(pattern: &str) -> bool {
    !has_url_prefix(pattern) && pattern.chars().any(|ch| matches!(ch, '*' | '?' | '{'))
}

fn has_url_prefix(pattern: &str) -> bool {
    ["http://", "https://", "file://", "npm:", "jsr:"]
        .iter()
        .any(|prefix| pattern.starts_with(prefix))
}

/// Deno escapes brackets because wrappers such as `pages/[id].ts` should stay
/// literal rather than becoming a character class.
fn escape_brackets(pattern: &str) -> Cow<'_, str> {
    if !pattern.contains(['[', ']']) {
        return Cow::Borrowed(pattern);
    }
    let mut escaped = String::with_capacity(pattern.len() + 4);
    for ch in pattern.chars() {
        match ch {
            '[' => escaped.push_str("[[]"),
            ']' => escaped.push_str("[]]"),
            _ => escaped.push(ch),
        }
    }
    Cow::Owned(escaped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn project_root_prefers_an_outer_manifest_and_falls_back_to_a_node_modules_package() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let package = root.join("node_modules/tool");
        let entry = package.join("bin/tool.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), entry.parent().unwrap());
        write(&package.join("package.json"), "{}");
        assert_eq!(project_root(&entry, None).unwrap(), package);
        write(&root.join("package.json"), "{}");
        assert_eq!(project_root(&entry, None).unwrap(), root);
    }

    #[test]
    fn project_root_uses_a_package_json_workspace_root() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("package.json"),
            r#"{ "private": true, "workspaces": ["packages/*", "!packages/ignored"] }"#,
        );
        let package = root.join("packages/app");
        write(&package.join("package.json"), r#"{ "name": "app" }"#);
        let entry = package.join("src/main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), root);
    }

    #[test]
    fn project_root_uses_workspaces_packages_object() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("package.json"),
            r#"{ "private": true, "workspaces": { "packages": ["apps/**"] } }"#,
        );
        let package = root.join("apps/web");
        write(&package.join("package.json"), r#"{ "name": "web" }"#);
        let entry = package.join("main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), root);
    }

    #[test]
    fn project_root_uses_pnpm_workspace_yaml() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/*' # packages\n  - \"tools/*\"\n",
        );
        write(&root.join("package.json"), r#"{ "private": true }"#);
        let package = root.join("packages/app");
        write(&package.join("package.json"), r#"{ "name": "app" }"#);
        let entry = package.join("main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), root);
    }

    #[test]
    fn project_root_uses_pnpm_workspace_yaml_without_package_manifests() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        );
        let package = root.join("packages/app");
        let entry = package.join("main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), root);
    }

    #[test]
    fn project_root_does_not_escape_past_a_workspace_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("package.json"),
            r#"{ "private": true, "workspaces": ["packages/*"] }"#,
        );
        let outside_workspace = root.join("scripts/tool");
        write(
            &outside_workspace.join("package.json"),
            r#"{ "name": "tool" }"#,
        );
        let entry = outside_workspace.join("main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, None).unwrap(), outside_workspace);
    }

    #[test]
    fn explicit_root_is_not_widened_to_a_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            &root.join("package.json"),
            r#"{ "private": true, "workspaces": ["packages/*"] }"#,
        );
        let package = root.join("packages/app");
        write(&package.join("package.json"), r#"{ "name": "app" }"#);
        let entry = package.join("main.js");
        write(&entry, "module.exports = 1;\n");

        assert_eq!(project_root(&entry, Some(&package)).unwrap(), package);
    }

    #[test]
    fn explicit_root_must_be_a_directory_containing_the_entry() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("project/main.js");
        write(&entry, "module.exports = 1;\n");
        let file = root.join("file");
        write(&file, "not a directory");

        let err = project_root(&entry, Some(&root.join("missing"))).unwrap_err();
        assert!(err.to_string().contains("cannot read directory"), "{err}");
        let err = project_root(&entry, Some(&file)).unwrap_err();
        assert!(err.to_string().contains("is not a directory"), "{err}");
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let err = project_root(&entry, Some(&other)).unwrap_err();
        assert!(err.to_string().contains("outside --root"), "{err}");
    }

    #[test]
    fn parses_pnpm_inline_and_flow_workspace_lists() {
        let patterns = parse_pnpm_packages("packages: ['packages/*', \"apps/*\"]\n").unwrap();
        assert_eq!(patterns, ["packages/*", "apps/*"]);
        let patterns =
            parse_pnpm_packages("packages:\n  - packages/*\n  - '!packages/ignored'\n").unwrap();
        assert_eq!(patterns, ["packages/*", "!packages/ignored"]);
        assert_eq!(
            parse_pnpm_packages("catalog:\n  react: 19\n").unwrap(),
            Vec::<String>::new()
        );
        assert!(parse_pnpm_packages("packages: [\n").is_err());
        assert_eq!(
            parse_pnpm_packages(
                "\u{feff}packages: ['packages/a''b', \"tools/\\\"x\\\"\\\\y\",]\r\n"
            )
            .unwrap(),
            ["packages/a'b", "tools/\"x\"\\y"]
        );
        assert_eq!(
            parse_pnpm_packages("packages: [] # empty\n").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_pnpm_packages("packages:\n").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_pnpm_packages("packages: null\n").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_pnpm_packages("packages: ~\n").unwrap(),
            Vec::<String>::new()
        );
        assert!(parse_pnpm_packages("packages: foo\n").is_err());
        assert!(parse_pnpm_packages("packages:\n  foo: bar\n").is_err());
        assert!(parse_pnpm_packages("packages:\n  - name: foo\n").is_err());
        assert!(parse_pnpm_packages("packages: [{ a: 1 }]\n").is_err());
        assert!(parse_pnpm_packages("packages: [[a]]\n").is_err());
    }

    #[test]
    fn workspace_members_follow_deno_negation_order() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let skipped = root.join("packages/skipped");
        let patterns = vec!["packages/*".to_owned(), "!packages/skipped".to_owned()];
        assert!(!workspace_matches(root, &skipped, &patterns).unwrap());

        let patterns = vec![
            "packages/*".to_owned(),
            "!packages/skipped".to_owned(),
            "packages/skipped".to_owned(),
        ];
        assert!(workspace_matches(root, &skipped, &patterns).unwrap());

        let patterns = vec!["**/*".to_owned()];
        assert!(workspace_matches(root, &root.join("packages/app"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join(".hidden/app"), &patterns).unwrap());

        let patterns = vec!["packages/{app,lib}".to_owned(), "pages/[id]/*".to_owned()];
        assert!(workspace_matches(root, &root.join("packages/app"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("packages/lib"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join("packages/other"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("pages/[id]/demo"), &patterns).unwrap());

        // Windows separators, repeated leading `./`, and trailing slashes.
        let patterns = vec![
            r".\packages\*".to_owned(),
            r"!.\packages\ignored\*".to_owned(),
            r"tools\*\".to_owned(),
            "././apps/*//".to_owned(),
            r"single\pkg\".to_owned(),
        ];
        assert!(workspace_matches(root, &root.join("packages/app"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join("packages/ignored/sub"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("tools/cli"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("apps/web"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("single/pkg"), &patterns).unwrap());

        // Exact `require_literal_leading_dot` across nested dots and brace alternatives.
        let patterns = vec![".internal/**".to_owned()];
        assert!(workspace_matches(root, &root.join(".internal/app"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join(".internal/.secret"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join(".internal/.secret/app"), &patterns).unwrap());

        let patterns = vec!["{.hidden,packages}/*".to_owned()];
        assert!(workspace_matches(root, &root.join(".hidden/app"), &patterns).unwrap());
        assert!(workspace_matches(root, &root.join("packages/app"), &patterns).unwrap());
        assert!(!workspace_matches(root, &root.join(".hidden/.secret"), &patterns).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn explicit_root_accepts_symlinked_root_aliases() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real_parent = dir.path().join("private/var");
        let real_proj = real_parent.join("app");
        let real_entry = real_proj.join("src/main.js");
        let outside = dir.path().join("outside/main.js");
        write(&real_entry, "module.exports = 1;\n");
        write(&outside, "module.exports = 2;\n");

        let link_parent = dir.path().join("var");
        symlink(&real_parent, &link_parent).unwrap();
        let link_proj = link_parent.join("app");
        let link_entry = link_proj.join("src/main.js");

        assert_eq!(
            project_root(&link_entry, Some(&real_proj)).unwrap(),
            normalize(&real_proj)
        );
        assert_eq!(
            project_root(&real_entry, Some(&link_proj)).unwrap(),
            normalize(&link_proj)
        );
        assert!(project_root(&outside, Some(&link_proj)).is_err());
    }
}
