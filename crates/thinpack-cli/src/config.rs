use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use thinpack_resolve::normalize;

use crate::options::{
    AssetInput, CommonOptions, CompressionLevel, PackOptions, validate_asset_key,
};
use crate::root;

const ENTRY_EXTENSIONS: &[&str] = &["js", "cjs", "mjs", "ts", "cts", "mts"];

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawConfig {
    entry: Option<PathBuf>,
    output: Option<PathBuf>,
    root: Option<PathBuf>,
    compression: Option<CompressionLevel>,
    strict: Option<bool>,
    conditions: Option<Vec<String>>,
    with: Option<Vec<String>>,
    without: Option<Vec<String>>,
    allow_missing: Option<Vec<String>>,
    include: Option<Vec<PathBuf>>,
    trace_files: Option<Vec<PathBuf>>,
    assets: Option<BTreeMap<String, String>>,
    full: Option<bool>,
    bytecode_cache: Option<bool>,
    precompile: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct LoadedConfig {
    pub path: PathBuf,
    base_dir: PathBuf,
    raw: RawConfig,
}

impl LoadedConfig {
    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.base_dir.join(path)
        }
    }
}

/// Discover and load project configuration (`thinpack.json` > `package.json#thinpack`).
pub(crate) fn load_config(common: &CommonOptions) -> Result<Option<LoadedConfig>> {
    if common.no_config {
        return Ok(None);
    }
    if let Some(explicit) = common.config.as_deref() {
        return load_explicit_config(explicit).map(Some);
    }
    let cwd = normalize(&std::env::current_dir().context("cannot determine working directory")?);
    for dir in discovery_directories(common.entry.as_deref(), common.root.as_deref(), &cwd)? {
        let tp = dir.join("thinpack.json");
        if tp.is_file() {
            return load_thinpack_json(&tp).map(Some);
        }
        let pkg = dir.join("package.json");
        if pkg.is_file()
            && let Some(loaded) = load_package_json_config(&pkg)?
        {
            return Ok(Some(loaded));
        }
    }
    Ok(None)
}

fn load_explicit_config(path: &Path) -> Result<LoadedConfig> {
    let abs = normalize(&std::path::absolute(path)?);
    let p = path.display();
    match fs::metadata(&abs) {
        Ok(m) if m.is_dir() => bail!("--config {p} is a directory, not a file"),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => bail!("config file not found: {p}"),
        Err(e) => return Err(e).with_context(|| format!("cannot read config file {p}")),
    }
    if abs.file_name().is_some_and(|n| n == "package.json") {
        return load_package_json_config(&abs)?
            .ok_or_else(|| anyhow!("{p}: missing `\"thinpack\"` configuration object"));
    }
    load_thinpack_json(&abs)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, label: &str) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("{}: invalid {label}", path.display()))
}

fn load_thinpack_json(path: &Path) -> Result<LoadedConfig> {
    finish_config(read_json(path, "thinpack configuration")?, path)
}

fn load_package_json_config(path: &Path) -> Result<Option<LoadedConfig>> {
    let value: serde_json::Value = read_json(path, "package.json")?;
    let Some(section) = value.get("thinpack").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw: RawConfig = serde_json::from_value(section.clone())
        .with_context(|| format!("{}: invalid `\"thinpack\"` configuration", path.display()))?;
    finish_config(raw, path).map(Some)
}

fn finish_config(raw: RawConfig, path: &Path) -> Result<LoadedConfig> {
    let p = path.display();
    let lists = [
        ("with", &raw.with),
        ("without", &raw.without),
        ("conditions", &raw.conditions),
        ("allowMissing", &raw.allow_missing),
    ];
    for (k, v) in lists {
        if v.iter().flatten().any(|s| s.trim().is_empty()) {
            bail!("{p}: `{k}` contains an empty entry");
        }
    }
    for (k, v) in raw.assets.iter().flatten() {
        validate_asset_key(k).map_err(|m| anyhow!("{p}: assets.{k}: {m}"))?;
        if v.trim().is_empty() {
            bail!("{p}: `assets.{k}` path must not be empty");
        }
    }
    for (k, v) in [
        ("entry", &raw.entry),
        ("output", &raw.output),
        ("root", &raw.root),
    ] {
        if v.iter().any(|x| x.as_os_str().is_empty()) {
            bail!("{p}: `{k}` must not be empty");
        }
    }
    for (k, v) in [("include", &raw.include), ("traceFiles", &raw.trace_files)] {
        if v.iter().flatten().any(|x| x.as_os_str().is_empty()) {
            bail!("{p}: `{k}` contains an empty path");
        }
    }
    let Some(base_dir) = path.parent().map(normalize) else {
        bail!("{p}: config file has no parent directory");
    };
    Ok(LoadedConfig {
        path: normalize(path),
        base_dir,
        raw,
    })
}

fn discovery_directories(
    cli_entry: Option<&Path>,
    cli_root: Option<&Path>,
    cwd: &Path,
) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    let mut push = |dir: PathBuf| {
        let dir = normalize(&dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(r) = cli_root {
        push(std::path::absolute(r)?);
    }
    let Some(entry) = cli_entry else {
        push(cwd.to_path_buf());
        return Ok(dirs);
    };
    let abs = normalize(&std::path::absolute(entry)?);
    let probe = if fs::metadata(&abs).is_ok_and(|m| m.is_dir()) {
        push(abs.clone());
        abs.join("package.json")
    } else {
        if let Some(parent) = abs.parent() {
            // Check ancestors up to `cwd` first so local `thinpack.json` beats parent `package.json`.
            if abs.starts_with(cwd) {
                for anc in parent.ancestors().take_while(|a| a.starts_with(cwd)) {
                    if anc.join("thinpack.json").is_file() || is_pkg_dir(anc) {
                        push(anc.to_path_buf());
                    }
                }
                push(cwd.to_path_buf());
            } else if parent.join("thinpack.json").is_file() {
                push(parent.to_path_buf());
            }
            if let Some(pkg) = parent.ancestors().find(|a| is_pkg_dir(a)) {
                push(pkg.to_path_buf());
            }
        }
        abs
    };
    if let Ok(detected) = root::project_root(&probe, None) {
        push(detected);
    }
    Ok(dirs)
}

fn is_pkg_dir(dir: &Path) -> bool {
    dir.join("package.json").is_file() && !thinpack_resolve::is_under_node_modules(dir)
}

/// Apply shared configuration fields with CLI flags taking precedence.
pub(crate) fn apply_common_config(common: &mut CommonOptions, config: &LoadedConfig) {
    let raw = &config.raw;
    if common.entry.is_none() {
        common.entry = raw.entry.as_deref().map(|p| config.resolve(p));
    }
    if common.root.is_none() {
        common.root = raw.root.as_deref().map(|p| config.resolve(p));
    }
    common.strict |= raw.strict.unwrap_or(false);
    if let Some(conds) = &raw.conditions {
        common
            .conditions
            .extend(conds.iter().map(|s| s.trim().to_owned()));
        common.conditions.sort_unstable();
        common.conditions.dedup();
    }
    let empty = HashSet::new();
    let cli_with: HashSet<_> = common.with.iter().cloned().collect();
    let cli_without: HashSet<_> = common.without.iter().cloned().collect();
    merge_list(
        raw.allow_missing.as_deref(),
        &mut common.allow_missing,
        &empty,
    );
    merge_list(raw.with.as_deref(), &mut common.with, &cli_without);
    merge_list(raw.without.as_deref(), &mut common.without, &cli_with);
}

/// Apply all configuration fields for `thinpack pack`, with CLI flags overriding config values.
pub(crate) fn apply_pack_config(options: &mut PackOptions, config: &LoadedConfig) {
    apply_common_config(&mut options.common, config);
    let raw = &config.raw;
    if options.output.is_none() {
        options.output = raw.output.as_deref().map(|p| config.resolve(p));
    }
    options.compression = options.compression.or(raw.compression);
    options.full |= raw.full.unwrap_or(false);
    if let Some(bc) = raw.bytecode_cache
        && !options.bytecode_cache_explicit
    {
        options.bytecode_cache = bc;
    }
    if options.precompile.is_none() {
        options.precompile = raw.precompile;
    }
    if let Some(includes) = &raw.include {
        options
            .include
            .splice(0..0, includes.iter().map(|p| config.resolve(p)));
    }
    if let Some(trace_files) = &raw.trace_files {
        options
            .trace_files
            .splice(0..0, trace_files.iter().map(|p| config.resolve(p)));
    }
    if let Some(cfg_assets) = &raw.assets {
        let cli_keys: HashSet<_> = options.assets.iter().map(|a| a.key.clone()).collect();
        let extra: Vec<_> = cfg_assets
            .iter()
            .filter(|(k, _)| !cli_keys.contains(k.as_str()))
            .map(|(k, p)| AssetInput {
                key: k.clone(),
                path: config.resolve(Path::new(p)),
            })
            .collect();
        options.assets.splice(0..0, extra);
    }
}

fn merge_list(cfg: Option<&[String]>, cli: &mut Vec<String>, exclude: &HashSet<String>) {
    let Some(items) = cfg else {
        return;
    };
    let mut seen = HashSet::new();
    let mut merged: Vec<_> = items
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !exclude.contains(s) && seen.insert(s.clone()))
        .collect();
    for s in std::mem::take(cli) {
        if seen.insert(s.clone()) {
            merged.push(s);
        }
    }
    *cli = merged;
}

/// Resolve an entry point from a package directory (`thinpack pack .` or `thinpack pack <dir>`):
/// `thinpack.json#entry` > `package.json#thinpack.entry` > `package.json#bin` > `package.json#main`.
pub(crate) fn resolve_directory_entry(
    directory: &Path,
    display_entry: &Path,
    no_config: bool,
) -> Result<PathBuf> {
    if !no_config {
        let tp = directory.join("thinpack.json");
        if tp.is_file()
            && let Some(entry) = load_thinpack_json(&tp)?.raw.entry
        {
            let raw = entry.to_string_lossy();
            if !raw.trim().is_empty() {
                return resolve_manifest_entry_file(directory, raw.trim(), &tp);
            }
        }
    }

    let manifest = directory.join("package.json");
    let (d, m) = (display_entry.display(), manifest.display());
    if !manifest.is_file() {
        bail!("entry {d} is a directory and has no package.json; specify an entry file explicitly");
    }
    let value: serde_json::Value = read_json(&manifest, "package.json")?;
    let Some(obj) = value.as_object() else {
        bail!("{m}: expected a JSON object");
    };
    let tp = (!no_config)
        .then(|| non_empty_str(obj.get("thinpack").and_then(|v| v.get("entry"))))
        .flatten();
    let raw = if let Some(e) = tp {
        e
    } else if let Some(e) = resolve_bin_field(obj.get("bin"), display_entry, &manifest)? {
        e
    } else if let Some(e) = non_empty_str(obj.get("main")) {
        e
    } else {
        bail!(
            "entry {d} is a directory and {m} has no `thinpack.entry`, `bin`, or `main` entry point"
        );
    };
    resolve_manifest_entry_file(directory, raw, &manifest)
}

fn resolve_bin_field<'a>(
    bin: Option<&'a serde_json::Value>,
    display_entry: &Path,
    manifest: &Path,
) -> Result<Option<&'a str>> {
    if let Some(path) = non_empty_str(bin) {
        return Ok(Some(path));
    }
    let Some(map) = bin.and_then(serde_json::Value::as_object) else {
        return Ok(None);
    };
    let mut bins: Vec<_> = map
        .iter()
        .filter_map(|(k, v)| non_empty_str(Some(v)).map(|s| (k.as_str(), s)))
        .collect();
    bins.sort_unstable_by_key(|&(name, _)| name);
    match bins.as_slice() {
        [] => Ok(None),
        [(_, only)] => Ok(Some(only)),
        many => {
            let list: Vec<_> = many.iter().map(|(k, v)| format!("  - {k}: {v}")).collect();
            let (d, m, ex) = (display_entry.display(), manifest.display(), many[0].1);
            bail!(
                "entry {d} has multiple `bin` entries in {m}:\n{}\n\
                 specify one explicitly (for example `thinpack pack {ex}`) \
                 or set `\"entry\"` in thinpack.json / package.json#thinpack",
                list.join("\n")
            );
        }
    }
}

fn non_empty_str(value: Option<&serde_json::Value>) -> Option<&str> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn resolve_manifest_entry_file(dir: &Path, raw: &str, manifest: &Path) -> Result<PathBuf> {
    let cand = normalize(&dir.join(raw));
    if cand.is_file() {
        return Ok(cand);
    }
    for ext in ENTRY_EXTENSIONS {
        let mut s = cand.as_os_str().to_os_string();
        s.push(".");
        s.push(ext);
        let p = PathBuf::from(s);
        if p.is_file() {
            return Ok(p);
        }
    }
    let (m, c) = (manifest.display(), cand.display());
    if cand.is_dir() {
        for ext in ENTRY_EXTENSIONS {
            let p = cand.join(format!("index.{ext}"));
            if p.is_file() {
                return Ok(p);
            }
        }
        bail!("{m}: entry `{raw}` resolves to directory {c}, not a file");
    }
    bail!("{m}: entry file not found: {raw} (resolved to {c})");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: &Path, contents: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn resolve_directory_entry_follows_thinpack_then_bin_then_main() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let res = |no_cfg| resolve_directory_entry(r, Path::new("."), no_cfg);
        let norm = |rel: &str| normalize(&r.join(rel));
        let pkg = |json: &str| put(&r.join("package.json"), json);
        for f in ["src/tp.js", "bin/cli.js", "index.js"] {
            put(&r.join(f), "console.log(1);\n");
        }

        pkg(r#"{"main":"index.js","bin":"bin/cli.js","thinpack":{"entry":"src/tp.js"}}"#);
        assert_eq!(res(false).unwrap(), norm("src/tp.js"));
        assert_eq!(res(true).unwrap(), norm("bin/cli.js"));

        pkg(r#"{"main":"index.js","bin":{"mycli":"./bin/cli.js"}}"#);
        assert_eq!(res(false).unwrap(), norm("bin/cli.js"));

        pkg(r#"{"bin":{"zebra":"./bin/z.js","alpha":"./bin/a.js"}}"#);
        let err = res(false).expect_err("multi-bin").to_string();
        assert!(err.contains("multiple `bin` entries") && err.contains("alpha: ./bin/a.js"));
        assert!(err.contains("zebra: ./bin/z.js"));

        pkg(r#"{"main":"index"}"#);
        assert_eq!(res(false).unwrap(), norm("index.js"));

        // `thinpack.json` beats multi-bin `package.json` and works without `package.json`.
        pkg(r#"{"bin":{"z":"./bin/z.js","a":"./bin/a.js"},"thinpack":{"entry":"index.js"}}"#);
        put(&r.join("thinpack.json"), r#"{"entry":"src/tp.js"}"#);
        assert_eq!(res(false).unwrap(), norm("src/tp.js"));
        fs::remove_file(r.join("package.json")).unwrap();
        assert_eq!(res(false).unwrap(), norm("src/tp.js"));
        let err = res(true).expect_err("no-cfg").to_string();
        assert!(err.contains("has no package.json"), "{err}");
    }

    #[test]
    fn discovery_validation_precedence_and_cli_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let (outer, r) = (dir.path(), dir.path().join("project"));
        let (op, ip) = (outer.join("package.json"), r.join("package.json"));
        put(&op, r#"{"name":"outer","thinpack":{"entry":"outer.js"}}"#);
        put(&r.join("src/cli.js"), "console.log('inner');\n");
        put(
            &ip,
            r#"{"name":"demo","thinpack":{"entry":"src/pkg.js","compression":"fast"}}"#,
        );

        let cfg = r.join("thinpack.json");
        for (json, needle) in [
            (r#"{"entri":"app.js"}"#, "unknown field `entri`"),
            (
                r#"{"assets":{"__thinpack/secret":"a.txt"}}"#,
                "reserved prefix",
            ),
            (r#"{"with":["fs","  "]}"#, "`with` contains an empty entry"),
            (
                r#"{"traceFiles":[""]}"#,
                "`traceFiles` contains an empty path",
            ),
        ] {
            put(&cfg, json);
            let msg = format!("{:#}", load_thinpack_json(&cfg).expect_err("must fail"));
            assert!(msg.contains(needle), "{msg}");
        }

        let valid = r#"{"entry":"src/cli.js","output":"dist/cfg","root":".","compression":"max",
            "strict":true,"conditions":["workerd"],"with":["fs","os"],"without":["http2"],
            "allowMissing":["optional-pkg"],"include":["assets/*.json"],
            "traceFiles":["traces/base.json"],
            "assets":{"a":"a.txt","b":"b.txt"},"full":true,"bytecodeCache":false,"precompile":true}"#;
        put(&cfg, valid);
        let dirs = discovery_directories(Some(&r.join("src/cli.js")), None, &r).unwrap();
        let pos = |p: &Path| dirs.iter().position(|d| *d == normalize(p));
        assert!(pos(outer).is_none_or(|o| pos(&r).unwrap() < o));

        let common = CommonOptions {
            root: Some(r.clone()),
            ..Default::default()
        };
        let loaded = load_config(&common).unwrap().expect("config loaded");
        assert_eq!(loaded.base_dir, normalize(&r));
        assert_eq!(loaded.raw.compression, Some(CompressionLevel::Max));

        let asset = |k: &str, path: PathBuf| AssetInput {
            key: k.into(),
            path,
        };
        let mut pack = PackOptions {
            common: CommonOptions {
                entry: Some("from-cli.js".into()),
                with: vec!["http2".into()],
                without: vec!["os".into()],
                allow_missing: vec!["cli-missing".into()],
                conditions: vec!["custom".into()],
                ..Default::default()
            },
            output: Some("cli-out".into()),
            assets: vec![asset("a", "cli-a.txt".into())],
            compression: Some(CompressionLevel::Fast),
            include: vec!["extra.txt".into()],
            trace_files: vec!["cli.trace.json".into()],
            bytecode_cache: true,
            ..Default::default()
        };
        apply_pack_config(&mut pack, &loaded);
        assert_eq!(pack.common.entry.as_deref(), Some(Path::new("from-cli.js")));
        assert_eq!(pack.output.as_deref(), Some(Path::new("cli-out")));
        assert_eq!(pack.compression, Some(CompressionLevel::Fast));
        assert!(
            pack.common.strict
                && pack.full
                && !pack.bytecode_cache
                && pack.precompile == Some(true)
                && pack.include.len() == 2
        );
        assert_eq!(
            pack.trace_files,
            vec![
                normalize(&r).join("traces/base.json"),
                PathBuf::from("cli.trace.json"),
            ]
        );

        // Explicit CLI `--bytecode-cache` overrides `"bytecodeCache": false` in config.
        let mut cli_override = PackOptions {
            bytecode_cache: true,
            bytecode_cache_explicit: true,
            precompile: Some(false),
            ..Default::default()
        };
        apply_pack_config(&mut cli_override, &loaded);
        assert!(cli_override.bytecode_cache && cli_override.precompile == Some(false));
        assert!(
            pack.common.conditions == ["custom", "workerd"] && pack.common.with == ["fs", "http2"]
        );
        assert!(
            pack.common.without == ["os"]
                && pack.common.allow_missing == ["optional-pkg", "cli-missing"]
        );
        let want = [
            asset("b", normalize(&r).join("b.txt")),
            asset("a", "cli-a.txt".into()),
        ];
        assert_eq!(pack.assets, want);
    }
}
