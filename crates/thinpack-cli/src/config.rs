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
    assets: Option<BTreeMap<String, String>>,
    bytecode_cache: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct LoadedConfig {
    pub(crate) base_dir: PathBuf,
    raw: RawConfig,
}

impl LoadedConfig {
    fn resolve_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.base_dir.join(path)
        }
    }
}

/// Discover and load project configuration for `pack` or `run`.
///
/// Discovery order (unless `--no-config` or `--config <path>` is specified):
/// 1. `thinpack.json` in the candidate project/working directory
/// 2. `"thinpack"` field in `package.json` in that directory
pub(crate) fn load_config(common: &CommonOptions) -> Result<Option<LoadedConfig>> {
    if common.no_config {
        return Ok(None);
    }
    if let Some(explicit) = common.config.as_deref() {
        return load_explicit_config(explicit).map(Some);
    }
    let cwd = normalize(&std::env::current_dir().context("cannot determine working directory")?);
    let candidates = discovery_directories(common.entry.as_deref(), common.root.as_deref(), &cwd)?;
    for directory in candidates {
        let thinpack_json = directory.join("thinpack.json");
        if thinpack_json.is_file() {
            return load_thinpack_json(&thinpack_json).map(Some);
        }
        let package_json = directory.join("package.json");
        if package_json.is_file()
            && let Some(loaded) = load_package_json_config(&package_json)?
        {
            return Ok(Some(loaded));
        }
    }
    Ok(None)
}

fn load_explicit_config(path: &Path) -> Result<LoadedConfig> {
    let absolute = normalize(&std::path::absolute(path)?);
    match fs::metadata(&absolute) {
        Ok(metadata) if metadata.is_dir() => {
            bail!("--config {} is a directory, not a file", path.display());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("config file not found: {}", path.display());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read config file {}", path.display()));
        }
    }
    if absolute
        .file_name()
        .is_some_and(|name| name == "package.json")
    {
        return load_package_json_config(&absolute)?.ok_or_else(|| {
            anyhow!(
                "{}: missing `\"thinpack\"` configuration object",
                path.display()
            )
        });
    }
    load_thinpack_json(&absolute)
}

fn load_thinpack_json(path: &Path) -> Result<LoadedConfig> {
    let bytes =
        fs::read(path).with_context(|| format!("cannot read config file {}", path.display()))?;
    let raw: RawConfig = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid thinpack configuration", path.display()))?;
    validate_raw_config(&raw, path)?;
    let base_dir = path
        .parent()
        .map(normalize)
        .ok_or_else(|| anyhow!("{}: config file has no parent directory", path.display()))?;
    Ok(LoadedConfig { base_dir, raw })
}

fn load_package_json_config(path: &Path) -> Result<Option<LoadedConfig>> {
    let bytes = fs::read(path)
        .with_context(|| format!("cannot read package manifest {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid package.json", path.display()))?;
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(section) = object.get("thinpack") else {
        return Ok(None);
    };
    if section.is_null() {
        return Ok(None);
    }
    let raw: RawConfig = serde_json::from_value(section.clone())
        .with_context(|| format!("{}: invalid `\"thinpack\"` configuration", path.display()))?;
    validate_raw_config(&raw, path)?;
    let base_dir = path.parent().map(normalize).ok_or_else(|| {
        anyhow!(
            "{}: package manifest has no parent directory",
            path.display()
        )
    })?;
    Ok(Some(LoadedConfig { base_dir, raw }))
}

fn validate_raw_config(raw: &RawConfig, source: &Path) -> Result<()> {
    for (field, list) in [
        ("with", raw.with.as_deref()),
        ("without", raw.without.as_deref()),
        ("conditions", raw.conditions.as_deref()),
        ("allowMissing", raw.allow_missing.as_deref()),
    ] {
        if let Some(items) = list {
            for item in items {
                if item.trim().is_empty() {
                    bail!("{}: `{field}` contains an empty entry", source.display());
                }
            }
        }
    }
    if let Some(assets) = &raw.assets {
        for (key, path) in assets {
            validate_asset_key(key)
                .map_err(|msg| anyhow!("{}: assets.{key}: {msg}", source.display()))?;
            if path.trim().is_empty() {
                bail!(
                    "{}: `assets.{key}` path must not be empty",
                    source.display()
                );
            }
        }
    }
    if let Some(entry) = &raw.entry
        && entry.as_os_str().is_empty()
    {
        bail!("{}: `entry` must not be empty", source.display());
    }
    if let Some(output) = &raw.output
        && output.as_os_str().is_empty()
    {
        bail!("{}: `output` must not be empty", source.display());
    }
    if let Some(root_path) = &raw.root
        && root_path.as_os_str().is_empty()
    {
        bail!("{}: `root` must not be empty", source.display());
    }
    if let Some(includes) = &raw.include {
        for item in includes {
            if item.as_os_str().is_empty() {
                bail!("{}: `include` contains an empty path", source.display());
            }
        }
    }
    Ok(())
}

fn discovery_directories(
    cli_entry: Option<&Path>,
    cli_root: Option<&Path>,
    cwd: &Path,
) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        let dir = normalize(&dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(explicit_root) = cli_root {
        push_unique(std::path::absolute(explicit_root)?);
    }

    if let Some(entry) = cli_entry {
        let abs_entry = normalize(&std::path::absolute(entry)?);
        if fs::metadata(&abs_entry).is_ok_and(|metadata| metadata.is_dir()) {
            push_unique(abs_entry.clone());
            if let Ok(detected) = root::project_root(&abs_entry.join("package.json"), None) {
                push_unique(detected);
            }
        } else if let Some(parent) = abs_entry.parent() {
            if parent.join("thinpack.json").is_file() {
                push_unique(parent.to_path_buf());
            }
            // Nearest package.json directory outside node_modules.
            for ancestor in parent.ancestors() {
                if ancestor.join("package.json").is_file()
                    && !thinpack_resolve::is_under_node_modules(ancestor)
                {
                    push_unique(ancestor.to_path_buf());
                    break;
                }
            }
            if let Ok(detected) = root::project_root(&abs_entry, None) {
                push_unique(detected);
            }
            // If the entry is within cwd (e.g. `thinpack pack src/cli.js` in a
            // project with `thinpack.json` and no `package.json`), check cwd too.
            if abs_entry.starts_with(cwd) {
                push_unique(cwd.to_path_buf());
            }
        }
    } else {
        push_unique(cwd.to_path_buf());
    }

    Ok(dirs)
}

/// Apply shared configuration fields (`entry`, `root`, `strict`, `conditions`,
/// `with`, `without`, `allowMissing`) with CLI flags taking precedence.
pub(crate) fn apply_common_config(common: &mut CommonOptions, config: &LoadedConfig) {
    let raw = &config.raw;

    if common.entry.is_none()
        && let Some(entry) = &raw.entry
    {
        common.entry = Some(config.resolve_path(entry));
    }

    if common.root.is_none()
        && let Some(root_path) = &raw.root
    {
        common.root = Some(config.resolve_path(root_path));
    }

    if !common.strict
        && let Some(strict) = raw.strict
    {
        common.strict = strict;
    }

    if let Some(conditions) = &raw.conditions {
        common
            .conditions
            .extend(conditions.iter().map(|s| s.trim().to_owned()));
        common.conditions.sort_unstable();
        common.conditions.dedup();
    }

    if let Some(allow_missing) = &raw.allow_missing {
        let mut merged: Vec<String> = allow_missing.iter().map(|s| s.trim().to_owned()).collect();
        merged.extend(std::mem::take(&mut common.allow_missing));
        common.allow_missing = dedup_preserve_order(merged);
    }

    let cli_with: HashSet<String> = common.with.iter().cloned().collect();
    let cli_without: HashSet<String> = common.without.iter().cloned().collect();

    if let Some(cfg_with) = &raw.with {
        let mut merged: Vec<String> = cfg_with
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|name| !cli_without.contains(name))
            .collect();
        merged.extend(std::mem::take(&mut common.with));
        common.with = dedup_preserve_order(merged);
    }

    if let Some(cfg_without) = &raw.without {
        let mut merged: Vec<String> = cfg_without
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|name| !cli_with.contains(name))
            .collect();
        merged.extend(std::mem::take(&mut common.without));
        common.without = dedup_preserve_order(merged);
    }
}

/// Apply all configuration fields for `thinpack pack`, with CLI flags overriding config values.
pub(crate) fn apply_pack_config(options: &mut PackOptions, config: &LoadedConfig) {
    apply_common_config(&mut options.common, config);
    let raw = &config.raw;

    if options.output.is_none()
        && let Some(output) = &raw.output
    {
        options.output = Some(config.resolve_path(output));
    }

    if options.compression.is_none()
        && let Some(compression) = raw.compression
    {
        options.compression = Some(compression);
    }

    if let Some(bytecode_cache) = raw.bytecode_cache
        && !options.no_bytecode_cache
    {
        options.bytecode_cache = bytecode_cache;
    }

    if let Some(includes) = &raw.include {
        let mut merged: Vec<PathBuf> = includes
            .iter()
            .map(|path| config.resolve_path(path))
            .collect();
        merged.extend(std::mem::take(&mut options.include));
        options.include = merged;
    }

    if let Some(cfg_assets) = &raw.assets {
        let cli_keys: HashSet<String> = options
            .assets
            .iter()
            .map(|asset| asset.key.clone())
            .collect();
        let mut merged: Vec<AssetInput> = cfg_assets
            .iter()
            .filter(|(key, _)| !cli_keys.contains(key.as_str()))
            .map(|(key, path)| AssetInput {
                key: key.clone(),
                path: config.resolve_path(Path::new(path)),
            })
            .collect();
        merged.extend(std::mem::take(&mut options.assets));
        options.assets = merged;
    }
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(items.len());
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

/// Resolve an entry point from a package directory (`thinpack pack .` or `thinpack pack <dir>`).
///
/// Resolution order inside `<dir>/package.json`:
/// 1. `"thinpack".entry` (unless `no_config` is set)
/// 2. `"bin"` (string, or single-key object; multi-key object fails listing all available bins)
/// 3. `"main"`
pub(crate) fn resolve_directory_entry(
    directory: &Path,
    display_entry: &Path,
    no_config: bool,
) -> Result<PathBuf> {
    let manifest_path = directory.join("package.json");
    if !manifest_path.is_file() {
        bail!(
            "entry {} is a directory and has no package.json; specify an entry file explicitly",
            display_entry.display()
        );
    }
    let bytes = fs::read(&manifest_path)
        .with_context(|| format!("cannot read {}", manifest_path.display()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid package.json", manifest_path.display()))?;
    let Some(object) = value.as_object() else {
        bail!("{}: expected a JSON object", manifest_path.display());
    };

    if !no_config
        && let Some(thinpack_entry) = object
            .get("thinpack")
            .and_then(serde_json::Value::as_object)
            .and_then(|section| section.get("entry"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
    {
        return resolve_manifest_entry_file(directory, thinpack_entry, &manifest_path);
    }

    if let Some(bin) = object.get("bin") {
        match bin {
            serde_json::Value::String(path) if !path.trim().is_empty() => {
                return resolve_manifest_entry_file(directory, path.trim(), &manifest_path);
            }
            serde_json::Value::Object(map) => {
                let mut entries: Vec<(&str, &str)> = map
                    .iter()
                    .filter_map(|(name, target)| {
                        target
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| (name.as_str(), s))
                    })
                    .collect();
                entries.sort_unstable_by_key(|&(name, _)| name);
                match entries.as_slice() {
                    [] => {}
                    [(_, only)] => {
                        return resolve_manifest_entry_file(directory, only, &manifest_path);
                    }
                    many => {
                        let listing = many
                            .iter()
                            .map(|(name, target)| format!("  - {name}: {target}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let example = many[0].1;
                        bail!(
                            "entry {} has multiple `bin` entries in {}:\n{listing}\n\
                             specify one explicitly (for example `thinpack pack {example}`) \
                             or set `\"entry\"` in thinpack.json / package.json#thinpack",
                            display_entry.display(),
                            manifest_path.display()
                        );
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(main) = object
        .get("main")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        return resolve_manifest_entry_file(directory, main, &manifest_path);
    }

    bail!(
        "entry {} is a directory and {} has no `thinpack.entry`, `bin`, or `main` entry point",
        display_entry.display(),
        manifest_path.display()
    );
}

fn resolve_manifest_entry_file(
    directory: &Path,
    raw: &str,
    manifest_path: &Path,
) -> Result<PathBuf> {
    let candidate = normalize(&directory.join(raw));
    if candidate.is_file() {
        return Ok(candidate);
    }
    for extension in ["js", "cjs", "mjs", "ts", "cts", "mts"] {
        let mut with_ext = candidate.as_os_str().to_os_string();
        with_ext.push(".");
        with_ext.push(extension);
        let path = PathBuf::from(with_ext);
        if path.is_file() {
            return Ok(path);
        }
    }
    if candidate.is_dir() {
        for index in [
            "index.js",
            "index.cjs",
            "index.mjs",
            "index.ts",
            "index.cts",
            "index.mts",
        ] {
            let path = candidate.join(index);
            if path.is_file() {
                return Ok(path);
            }
        }
        bail!(
            "{}: entry `{raw}` resolves to directory {}, not a file",
            manifest_path.display(),
            candidate.display()
        );
    }
    bail!(
        "{}: entry file not found: {raw} (resolved to {})",
        manifest_path.display(),
        candidate.display()
    );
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
    fn resolve_directory_entry_follows_thinpack_then_bin_then_main() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("src/tp.js"), "console.log('tp');\n");
        write(&root.join("bin/cli.js"), "console.log('bin');\n");
        write(&root.join("index.js"), "console.log('main');\n");

        // 1. thinpack.entry wins over bin and main.
        write(
            &root.join("package.json"),
            r#"{ "main": "index.js", "bin": "bin/cli.js", "thinpack": { "entry": "src/tp.js" } }"#,
        );
        assert_eq!(
            resolve_directory_entry(root, Path::new("."), false).unwrap(),
            normalize(&root.join("src/tp.js"))
        );
        // With --no-config, skip package.json#thinpack and fall back to bin.
        assert_eq!(
            resolve_directory_entry(root, Path::new("."), true).unwrap(),
            normalize(&root.join("bin/cli.js"))
        );

        // 2. Single-key bin object wins over main.
        write(
            &root.join("package.json"),
            r#"{ "main": "index.js", "bin": { "mycli": "./bin/cli.js" } }"#,
        );
        assert_eq!(
            resolve_directory_entry(root, Path::new("."), false).unwrap(),
            normalize(&root.join("bin/cli.js"))
        );

        // 3. Multi-key bin object fails with all available paths listed.
        write(
            &root.join("package.json"),
            r#"{ "bin": { "zebra": "./bin/z.js", "alpha": "./bin/a.js" } }"#,
        );
        let err =
            resolve_directory_entry(root, Path::new("."), false).expect_err("multi-bin must fail");
        let rendered = err.to_string();
        assert!(rendered.contains("multiple `bin` entries"), "{rendered}");
        assert!(rendered.contains("alpha: ./bin/a.js"), "{rendered}");
        assert!(rendered.contains("zebra: ./bin/z.js"), "{rendered}");

        // 4. Falls back to main (including extensionless main).
        write(&root.join("package.json"), r#"{ "main": "index" }"#);
        assert_eq!(
            resolve_directory_entry(root, Path::new("."), false).unwrap(),
            normalize(&root.join("index.js"))
        );
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_asset_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("thinpack.json");
        write(&cfg, r#"{ "entri": "app.js" }"#);
        let err = load_thinpack_json(&cfg).expect_err("unknown field must fail");
        let rendered = format!("{err:#}");
        assert!(rendered.contains("unknown field `entri`"), "{rendered}");

        write(&cfg, r#"{ "assets": { "__thinpack/secret": "a.txt" } }"#);
        let err = load_thinpack_json(&cfg).expect_err("reserved asset key must fail");
        let rendered = format!("{err:#}");
        assert!(rendered.contains("reserved prefix"), "{rendered}");

        write(&cfg, r#"{ "with": ["fs", "  "] }"#);
        let err = load_thinpack_json(&cfg).expect_err("empty module name must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("`with` contains an empty entry"),
            "{rendered}"
        );
    }

    #[test]
    fn config_prefers_thinpack_json_over_package_json_and_resolves_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("src/a.js"), "console.log('a');\n");
        write(
            &root.join("package.json"),
            r#"{ "name": "demo", "thinpack": { "entry": "src/from-pkg.js", "compression": "fast" } }"#,
        );
        write(
            &root.join("thinpack.json"),
            r#"{ "entry": "src/a.js", "output": "dist/demo", "compression": "max", "strict": true, "bytecodeCache": false, "assets": { "cfg": "data/cfg.json" }, "include": ["assets/*.json"] }"#,
        );

        let common = CommonOptions {
            entry: None,
            with: Vec::new(),
            without: Vec::new(),
            allow_missing: Vec::new(),
            conditions: Vec::new(),
            backend: None,
            strict: false,
            root: Some(root.to_path_buf()),
            config: None,
            no_config: false,
        };
        let loaded = load_config(&common).unwrap().expect("config loaded");
        assert_eq!(loaded.base_dir, normalize(root));
        assert_eq!(loaded.raw.entry, Some(PathBuf::from("src/a.js")));
        assert_eq!(loaded.raw.compression, Some(CompressionLevel::Max));
        assert_eq!(loaded.raw.bytecode_cache, Some(false));
    }

    #[test]
    fn cli_flags_override_config_values() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cfg = root.join("thinpack.json");
        write(
            &cfg,
            r#"{
                "entry": "from-config.js",
                "output": "dist/from-config",
                "root": ".",
                "compression": "max",
                "strict": true,
                "conditions": ["workerd"],
                "with": ["fs", "os"],
                "without": ["http2"],
                "allowMissing": ["optional-pkg"],
                "include": ["assets/*.json"],
                "assets": { "a": "a.txt", "b": "b.txt" },
                "bytecodeCache": false
            }"#,
        );
        let loaded = load_thinpack_json(&cfg).unwrap();
        let mut pack = PackOptions {
            common: CommonOptions {
                entry: Some(PathBuf::from("from-cli.js")),
                with: vec!["http2".to_owned()],
                without: vec!["os".to_owned()],
                allow_missing: vec!["cli-missing".to_owned()],
                conditions: vec!["custom".to_owned()],
                backend: None,
                strict: false,
                root: None,
                config: None,
                no_config: false,
            },
            output: Some(PathBuf::from("cli-out")),
            assets: vec![AssetInput {
                key: "a".to_owned(),
                path: PathBuf::from("cli-a.txt"),
            }],
            compression: Some(CompressionLevel::Fast),
            include: vec![PathBuf::from("extra.txt")],
            target: None,
            link_kit: None,
            list_capabilities: false,
            no_bytecode_cache: false,
            bytecode_cache: true,
        };
        apply_pack_config(&mut pack, &loaded);
        assert_eq!(pack.common.entry, Some(PathBuf::from("from-cli.js")));
        assert_eq!(pack.output, Some(PathBuf::from("cli-out")));
        assert_eq!(pack.compression, Some(CompressionLevel::Fast));
        assert!(pack.common.strict);
        assert!(!pack.bytecode_cache);
        assert_eq!(pack.common.conditions, vec!["custom", "workerd"]);
        // CLI `--without os` overrides config `"with": ["os"]`; CLI `--with http2` overrides config `"without": ["http2"]`.
        assert_eq!(pack.common.with, vec!["fs", "http2"]);
        assert_eq!(pack.common.without, vec!["os"]);
        assert_eq!(
            pack.common.allow_missing,
            vec!["optional-pkg", "cli-missing"]
        );
        assert_eq!(pack.include.len(), 2);
        // CLI asset `a` replaces config asset `a`; config asset `b` stays.
        assert_eq!(
            pack.assets,
            vec![
                AssetInput {
                    key: "b".to_owned(),
                    path: normalize(root).join("b.txt"),
                },
                AssetInput {
                    key: "a".to_owned(),
                    path: PathBuf::from("cli-a.txt"),
                },
            ]
        );
    }
}
