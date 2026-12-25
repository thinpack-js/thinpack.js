use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

const WORKSPACE_MANIFEST: &str = "Cargo.toml";
const ACTION_MANIFEST: &str = "action.yml";
const NPM_MANIFEST: &str = "npm/thinpack/package.json";
const HOMEBREW_FORMULA: &str = "packaging/homebrew/thinpack.rb";
const ACTION_DOC_FILES: &[&str] = &["README.md", "README.zh-CN.md", "docs/github-actions.md"];

#[derive(Deserialize)]
struct WorkspaceManifest {
    workspace: WorkspaceSection,
}

#[derive(Deserialize)]
struct WorkspaceSection {
    package: WorkspacePackage,
}

#[derive(Deserialize)]
struct WorkspacePackage {
    version: String,
}

#[derive(Deserialize)]
struct NpmPackage {
    version: String,
}

/// Verify that docs and packaging metadata match `[workspace.package].version` in `Cargo.toml`.
pub(crate) fn check(repo_root: &Path) -> Result<()> {
    let expected = workspace_version(repo_root)?;
    let expected_tag = format!("v{expected}");
    let mut errors = Vec::new();

    for relative in ACTION_DOC_FILES {
        check_action_doc(repo_root, relative, &expected_tag, &mut errors)?;
    }
    check_action_manifest(repo_root, &expected_tag, &mut errors)?;
    check_npm_package(repo_root, &expected, &mut errors)?;
    check_homebrew_formula(repo_root, &expected, &expected_tag, &mut errors)?;

    if !errors.is_empty() {
        bail!(
            "release version mismatch against {WORKSPACE_MANIFEST} ({expected}):\n  - {}",
            errors.join("\n  - ")
        );
    }

    Ok(())
}

fn workspace_version(repo_root: &Path) -> Result<String> {
    let path = repo_root.join(WORKSPACE_MANIFEST);
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let manifest: WorkspaceManifest =
        toml::from_str(&text).with_context(|| path.display().to_string())?;
    let version = manifest.workspace.package.version.trim().to_owned();
    if version.is_empty() {
        bail!("{WORKSPACE_MANIFEST}: [workspace.package].version is empty");
    }
    Ok(version)
}

fn check_action_doc(
    repo_root: &Path,
    relative: &str,
    expected_tag: &str,
    errors: &mut Vec<String>,
) -> Result<()> {
    let path = repo_root.join(relative);
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;

    let mut uses_count = 0usize;
    let mut version_count = 0usize;

    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;

        if let Some(after_uses) = line
            .split_once("uses: thinpack-js/thinpack.js@")
            .map(|x| x.1)
        {
            uses_count += 1;
            check_action_uses_line(relative, line_no, after_uses, expected_tag, errors);
        }

        if let Some(raw_version) = line.trim().strip_prefix("version:") {
            let value = raw_version.trim();
            if value.starts_with('v') {
                version_count += 1;
                if value != expected_tag {
                    errors.push(format!(
                        "{relative}:{line_no}: action input `version: {value}` does not match `{expected_tag}`"
                    ));
                }
            }
        }

        if relative == "docs/github-actions.md" {
            check_release_prose(relative, line_no, line, expected_tag, errors);
        }
    }

    if uses_count == 0 {
        errors.push(format!(
            "{relative}: missing `uses: thinpack-js/thinpack.js@<sha> # {expected_tag}` example"
        ));
    }
    if version_count == 0 {
        errors.push(format!(
            "{relative}: missing `version: {expected_tag}` action input example"
        ));
    }
    Ok(())
}

fn check_action_uses_line(
    relative: &str,
    line_no: usize,
    after_at: &str,
    expected_tag: &str,
    errors: &mut Vec<String>,
) {
    let Some((sha_part, comment_part)) = after_at.split_once('#') else {
        errors.push(format!(
            "{relative}:{line_no}: expected `# {expected_tag}` version comment on pinned action line"
        ));
        return;
    };
    let sha = sha_part.trim();
    if sha.len() != 40
        || !sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        errors.push(format!(
            "{relative}:{line_no}: action pin `{sha}` is not a 40-character lowercase commit SHA"
        ));
    }
    let tag = comment_part.split_whitespace().next().unwrap_or("");
    if tag != expected_tag {
        errors.push(format!(
            "{relative}:{line_no}: action pin comment `{tag}` does not match `{expected_tag}`"
        ));
    }
}

fn check_release_prose(
    relative: &str,
    line_no: usize,
    line: &str,
    expected_tag: &str,
    errors: &mut Vec<String>,
) {
    let mut rest = line;
    while let Some((_, after)) = rest.split_once("the v") {
        let end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | ']'))
            .unwrap_or(after.len());
        let candidate = &after[..end];
        let after_candidate = after[end..].trim_start();
        if after_candidate.starts_with("release") {
            let found = format!("v{candidate}");
            if found != expected_tag {
                errors.push(format!(
                    "{relative}:{line_no}: prose mentions `the {found} release`, expected `{expected_tag}`"
                ));
            }
        }
        rest = &after[end..];
    }
}

fn check_action_manifest(
    repo_root: &Path,
    expected_tag: &str,
    errors: &mut Vec<String>,
) -> Result<()> {
    let path = repo_root.join(ACTION_MANIFEST);
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let mut found_example = false;

    for (index, line) in text.lines().enumerate() {
        if let Some((_, after)) = line.split_once("such as v") {
            found_example = true;
            let token = after
                .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | '\'' | '"'))
                .next()
                .unwrap_or("");
            let found = format!("v{token}");
            if found != expected_tag {
                errors.push(format!(
                    "{ACTION_MANIFEST}:{}: version example `{found}` does not match `{expected_tag}`",
                    index + 1
                ));
            }
        }
    }

    if !found_example {
        errors.push(format!(
            "{ACTION_MANIFEST}: missing `such as {expected_tag}` version example in inputs.version.description"
        ));
    }
    Ok(())
}

fn check_npm_package(
    repo_root: &Path,
    expected_version: &str,
    errors: &mut Vec<String>,
) -> Result<()> {
    let path = repo_root.join(NPM_MANIFEST);
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let pkg: NpmPackage =
        serde_json::from_str(&text).with_context(|| path.display().to_string())?;
    if pkg.version != expected_version {
        errors.push(format!(
            "{NPM_MANIFEST}: version `{}` does not match `{expected_version}`",
            pkg.version
        ));
    }
    Ok(())
}

fn check_homebrew_formula(
    repo_root: &Path,
    expected_version: &str,
    expected_tag: &str,
    errors: &mut Vec<String>,
) -> Result<()> {
    let path = repo_root.join(HOMEBREW_FORMULA);
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;

    let mut version_decl_count = 0usize;
    let mut url_count = 0usize;

    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("version \"")
            && let Some(found) = rest.strip_suffix('"')
        {
            version_decl_count += 1;
            if found != expected_version {
                errors.push(format!(
                    "{HOMEBREW_FORMULA}:{line_no}: formula `version \"{found}\"` does not match `{expected_version}`"
                ));
            }
        }

        if let Some(rest) = trimmed.strip_prefix("url \"")
            && let Some(url) = rest.strip_suffix('"')
            && let Some((_, tail)) = url.split_once("/releases/download/")
        {
            url_count += 1;
            let expected_prefix = format!("{expected_tag}/thinpack-{expected_version}-");
            if !tail.starts_with(&expected_prefix) {
                errors.push(format!(
                    "{HOMEBREW_FORMULA}:{line_no}: download URL `{url}` does not match `{expected_prefix}*`"
                ));
            }
        }
    }

    if version_decl_count != 1 {
        errors.push(format!(
            "{HOMEBREW_FORMULA}: expected 1 `version \"...\"` declaration, found {version_decl_count}"
        ));
    }
    if url_count == 0 {
        errors.push(format!(
            "{HOMEBREW_FORMULA}: no release download URLs found"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SHA: &str = "01e4917d152ad14f067b854f49860c4b4e8ca626";

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn write_synced_fixture(root: &Path, version: &str) {
        write(
            root,
            WORKSPACE_MANIFEST,
            &format!("[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"{version}\"\n"),
        );
        let snippet = format!(
            "```yaml\n- uses: thinpack-js/thinpack.js@{SAMPLE_SHA} # v{version}\n  with:\n    version: v{version}\n```\n"
        );
        write(root, "README.md", &snippet);
        write(root, "README.zh-CN.md", &snippet);
        write(
            root,
            "docs/github-actions.md",
            &format!("This example pins the action to the v{version} release.\n\n{snippet}"),
        );
        write(
            root,
            ACTION_MANIFEST,
            &format!(
                "inputs:\n  version:\n    description: Published Thinpack release tag, such as v{version}\n"
            ),
        );
        write(
            root,
            NPM_MANIFEST,
            &format!("{{\n  \"name\": \"thinpack\",\n  \"version\": \"{version}\"\n}}\n"),
        );
        write(
            root,
            HOMEBREW_FORMULA,
            &format!(
                "class Thinpack < Formula\n  version \"{version}\"\n  url \"https://github.com/thinpack-js/thinpack.js/releases/download/v{version}/thinpack-{version}-x86_64-unknown-linux-gnu.tar.gz\"\nend\n"
            ),
        );
    }

    #[test]
    fn workspace_docs_and_packaging_versions_are_in_sync() {
        check(&crate::repo_root()).expect("repository docs and packaging must match Cargo.toml");
    }

    #[test]
    fn synced_fixture_passes() {
        let temp = tempfile::tempdir().unwrap();
        write_synced_fixture(temp.path(), "1.2.3");
        check(temp.path()).unwrap();
    }

    #[test]
    fn detects_stale_versions_across_docs_and_packaging() {
        let temp = tempfile::tempdir().unwrap();
        write_synced_fixture(temp.path(), "0.8.11");

        // Stale README action pin & version.
        write(
            temp.path(),
            "README.md",
            &format!(
                "- uses: thinpack-js/thinpack.js@{SAMPLE_SHA} # v0.8.10\n  with:\n    version: v0.8.10\n"
            ),
        );
        // Stale zh-CN README.
        write(
            temp.path(),
            "README.zh-CN.md",
            "- uses: thinpack-js/thinpack.js@not-a-sha # v0.8.11\n  with:\n    version: v0.8.10\n",
        );
        // Stale docs/github-actions.md prose.
        write(
            temp.path(),
            "docs/github-actions.md",
            &format!(
                "Pins the CLI to the v0.8.10 release.\n- uses: thinpack-js/thinpack.js@{SAMPLE_SHA} # v0.8.11\n  with:\n    version: v0.8.11\n"
            ),
        );
        // Stale action.yml example.
        write(
            temp.path(),
            ACTION_MANIFEST,
            "inputs:\n  version:\n    description: Published Thinpack release tag, such as v0.8.10\n",
        );
        // Stale npm package.json.
        write(
            temp.path(),
            NPM_MANIFEST,
            r#"{ "name": "thinpack", "version": "0.8.10" }"#,
        );
        // Stale Homebrew URL.
        write(
            temp.path(),
            HOMEBREW_FORMULA,
            "class Thinpack < Formula\n  version \"0.8.11\"\n  url \"https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.10/thinpack-0.8.10-x86_64-unknown-linux-gnu.tar.gz\"\nend\n",
        );

        let err = check(temp.path()).expect_err("stale versions must fail");
        let rendered = err.to_string();
        for expected in [
            "README.md:1: action pin comment `v0.8.10`",
            "README.md:3: action input `version: v0.8.10`",
            "README.zh-CN.md:1: action pin `not-a-sha`",
            "README.zh-CN.md:3: action input `version: v0.8.10`",
            "docs/github-actions.md:1: prose mentions `the v0.8.10 release`",
            "action.yml:3: version example `v0.8.10`",
            "npm/thinpack/package.json: version `0.8.10`",
            "packaging/homebrew/thinpack.rb:3: download URL",
        ] {
            assert!(
                rendered.contains(expected),
                "expected `{expected}` in:\n{rendered}"
            );
        }
    }
}
