use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, bail};

const DOCS: &[&str] = &["README.md", "README.zh-CN.md", "docs/github-actions.md"];

fn read_text(root: &Path, rel: &str) -> Result<String> {
    let path = root.join(rel);
    fs::read_to_string(&path).with_context(|| path.display().to_string())
}

/// Verify that docs and packaging metadata match `[workspace.package].version` in `Cargo.toml`.
pub(crate) fn check(repo_root: &Path) -> Result<()> {
    let manifest: toml::Value =
        toml::from_str(&read_text(repo_root, "Cargo.toml")?).context("Cargo.toml")?;
    let ver = manifest
        .get("workspace")
        .and_then(|w| w.get("package")?.get("version")?.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Cargo.toml: missing or empty [workspace.package].version")?;
    let tag = format!("v{ver}");
    let mut errs = Vec::new();

    for rel in DOCS {
        check_action_doc(&read_text(repo_root, rel)?, rel, ver, &tag, &mut errs);
    }

    let mut found_example = false;
    for (i, line) in read_text(repo_root, "action.yml")?.lines().enumerate() {
        if let Some((_, after)) = line.split_once("such as v") {
            found_example = true;
            let tok = after
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | '\'' | '"'))
                .next()
                .unwrap_or("");
            if tok != ver {
                errs.push(format!("action.yml:{}: example `v{tok}` != `{tag}`", i + 1));
            }
        }
    }
    if !found_example {
        errs.push(format!("action.yml: missing `such as {tag}` example"));
    }

    let npm = "npm/thinpack/package.json";
    let pkg: serde_json::Value = serde_json::from_str(&read_text(repo_root, npm)?).context(npm)?;
    let npm_ver = pkg["version"].as_str().unwrap_or("");
    if npm_ver != ver {
        errs.push(format!("{npm}: version `{npm_ver}` != `{ver}`"));
    }

    let rb = read_text(repo_root, "packaging/homebrew/thinpack.rb")?;
    check_homebrew(&rb, ver, &tag, &mut errs);

    if !errs.is_empty() {
        bail!(
            "release version mismatch against Cargo.toml ({ver}):\n  - {}",
            errs.join("\n  - ")
        );
    }
    Ok(())
}

fn check_action_doc(text: &str, rel: &str, ver: &str, tag: &str, errs: &mut Vec<String>) {
    let (mut uses, mut versions) = (0usize, 0usize);
    for (i, line) in text.lines().enumerate() {
        let ln = i + 1;
        if let Some((_, after)) = line.split_once("uses: thinpack-js/thinpack.js@") {
            uses += 1;
            if let Some((sha, comment)) = after.split_once('#') {
                let sha = sha.trim();
                let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
                if sha.len() != 40 || !sha.bytes().all(hex) {
                    errs.push(format!("{rel}:{ln}: pin `{sha}` is not a 40-char SHA"));
                }
                let found = comment.split_whitespace().next().unwrap_or("");
                if found != tag {
                    errs.push(format!("{rel}:{ln}: pin comment `{found}` != `{tag}`"));
                }
            } else {
                errs.push(format!("{rel}:{ln}: missing `# {tag}` comment on pin"));
            }
        }
        if let Some(val) = line.trim().strip_prefix("version:").map(str::trim)
            && val.starts_with('v')
        {
            versions += 1;
            if val != tag {
                errs.push(format!("{rel}:{ln}: input `version: {val}` != `{tag}`"));
            }
        }
        if rel == "docs/github-actions.md" {
            let mut rest = line;
            while let Some((_, after)) = rest.split_once("the v") {
                let end = after
                    .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']'))
                    .unwrap_or(after.len());
                let found = &after[..end];
                if after[end..].trim_start().starts_with("release") && found != ver {
                    errs.push(format!("{rel}:{ln}: `the v{found} release` != `{tag}`"));
                }
                rest = &after[end..];
            }
        }
    }
    if uses == 0 {
        errs.push(format!("{rel}: missing pinned `uses: ... # {tag}` example"));
    }
    if versions == 0 {
        errs.push(format!("{rel}: missing `version: {tag}` input example"));
    }
}

fn check_homebrew(text: &str, ver: &str, tag: &str, errs: &mut Vec<String>) {
    let rel = "packaging/homebrew/thinpack.rb";
    let prefix = format!("{tag}/thinpack-{ver}-");
    let (mut versions, mut urls) = (0usize, 0usize);
    for (i, line) in text.lines().enumerate() {
        let (ln, trimmed) = (i + 1, line.trim());
        let quoted = |p| trimmed.strip_prefix(p)?.strip_suffix('"');
        if let Some(found) = quoted("version \"") {
            versions += 1;
            if found != ver {
                errs.push(format!("{rel}:{ln}: version `{found}` != `{ver}`"));
            }
        }
        if let Some(url) = quoted("url \"")
            && let Some((_, tail)) = url.split_once("/releases/download/")
        {
            urls += 1;
            if !tail.starts_with(&prefix) {
                errs.push(format!("{rel}:{ln}: download URL `{url}` != `{prefix}*`"));
            }
        }
    }
    if versions != 1 {
        errs.push(format!("{rel}: expected 1 `version`, found {versions}"));
    }
    if urls == 0 {
        errs.push(format!("{rel}: no release download URLs found"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "01e4917d152ad14f067b854f49860c4b4e8ca626";

    fn write_fixture(root: &Path, cargo_v: &str, v: &str, sha: &str, eol: &str) {
        let pin =
            format!("- uses: thinpack-js/thinpack.js@{sha} # v{v}\n  with:\n    version: v{v}\n");
        let files = [
            (
                "Cargo.toml",
                format!("[workspace]\n[workspace.package]\nversion = \"{cargo_v}\"\n"),
            ),
            ("README.md", pin.clone()),
            ("README.zh-CN.md", pin.clone()),
            (
                "docs/github-actions.md",
                format!("Pins to the v{v} release.\n{pin}"),
            ),
            (
                "action.yml",
                format!("inputs:\n  version:\n    description: such as v{v}\n"),
            ),
            (
                "npm/thinpack/package.json",
                format!("{{\"version\": \"{v}\"}}\n"),
            ),
            (
                "packaging/homebrew/thinpack.rb",
                format!(
                    "class Thinpack < Formula\n  version \"{v}\"\n  url \"https://github.com/thinpack-js/thinpack.js/releases/download/v{v}/thinpack-{v}-x86_64-unknown-linux-gnu.tar.gz\"\nend\n"
                ),
            ),
        ];
        for (rel, body) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body.replace('\n', eol)).unwrap();
        }
    }

    #[test]
    fn workspace_and_fixtures_check_version_sync() {
        check(&crate::repo_root()).expect("repo docs and packaging must match Cargo.toml");
        for eol in ["\n", "\r\n"] {
            let temp = tempfile::tempdir().unwrap();
            write_fixture(temp.path(), "1.2.3", "1.2.3", SHA, eol);
            check(temp.path()).unwrap();
        }
    }

    #[test]
    fn detects_stale_versions_across_docs_and_packaging() {
        let temp = tempfile::tempdir().unwrap();
        write_fixture(temp.path(), "0.8.11", "0.8.10", "not-a-sha", "\n");
        let out = check(temp.path())
            .expect_err("stale versions must fail")
            .to_string();
        for want in [
            "README.md:1: pin `not-a-sha`",
            "README.md:1: pin comment `v0.8.10`",
            "README.md:3: input `version: v0.8.10`",
            "README.zh-CN.md:1: pin `not-a-sha`",
            "README.zh-CN.md:3: input `version: v0.8.10`",
            "docs/github-actions.md:1: `the v0.8.10 release`",
            "action.yml:3: example `v0.8.10`",
            "npm/thinpack/package.json: version `0.8.10`",
            "packaging/homebrew/thinpack.rb:2: version `0.8.10`",
            "packaging/homebrew/thinpack.rb:3: download URL",
        ] {
            assert!(out.contains(want), "missing `{want}` in:\n{out}");
        }
    }
}
