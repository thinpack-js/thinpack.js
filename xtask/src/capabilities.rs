use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Args as ClapArgs;
use serde::Deserialize;

const MANIFEST: &str = "capabilities.toml";
const TABLE: &str = "crates/thinpack-caps/src/table.rs";
const REGISTRY: &str = "crates/thinpack-rt/src/registry_entries.rs";
const RT_MANIFEST: &str = "crates/thinpack-rt/Cargo.toml";
const BUILTINS_CRATE: &str = "thinpack-node-builtins";
const FEATURES_BEGIN: &str = "# BEGIN GENERATED FEATURES";
const FEATURES_END: &str = "# END GENERATED FEATURES";

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Fail if generated files differ from capabilities.toml instead of rewriting them.
    #[arg(long)]
    pub check: bool,
}

fn repo_path(relative: &str) -> PathBuf {
    crate::repo_root().join(relative)
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent capability flags"
)]
struct Module {
    name: String,
    krate: String,
    feature: String,
    js_only: bool,
    builtins: Vec<String>,
    deps: Vec<String>,
    optional_deps: Vec<String>,
    globals: Vec<String>,
    layers: Vec<String>,
    per_isolate: bool,
    ambient: bool,
    optional: bool,
    node_prefixed_only: bool,
}

impl Module {
    fn new(name: String, entry: Entry) -> Self {
        let slug = name.replace('_', "-");
        Self {
            krate: if entry.js_only {
                BUILTINS_CRATE.to_owned()
            } else {
                format!("thinpack-node-{slug}")
            },
            feature: format!("node-{slug}"),
            js_only: entry.js_only,
            builtins: entry.builtins,
            deps: entry.deps,
            optional_deps: entry.optional_deps,
            globals: entry.globals,
            layers: entry.layers,
            per_isolate: entry.per_isolate,
            ambient: entry.ambient,
            optional: entry.optional,
            node_prefixed_only: entry.node_prefixed_only,
            name,
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    modules: BTreeMap<String, Entry>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(clippy::struct_excessive_bools, reason = "independent manifest flags")]
struct Entry {
    builtins: Vec<String>,
    #[serde(default)]
    js_only: bool,
    #[serde(default)]
    deps: Vec<String>,
    #[serde(default)]
    optional_deps: Vec<String>,
    #[serde(default)]
    globals: Vec<String>,
    #[serde(default)]
    layers: Vec<String>,
    #[serde(default)]
    per_isolate: bool,
    #[serde(default)]
    ambient: bool,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    node_prefixed_only: bool,
}

#[derive(Deserialize)]
struct CargoManifest {
    #[serde(default)]
    dependencies: BTreeMap<String, toml::Value>,
}

pub(crate) fn run(args: &Args) -> Result<()> {
    generate(args.check)
}

fn load() -> Result<(Vec<Module>, String)> {
    let text = fs::read_to_string(repo_path(MANIFEST)).context(MANIFEST)?;
    let manifest: Manifest = toml::from_str(&text).context(MANIFEST)?;

    let mut modules: Vec<Module> = manifest
        .modules
        .into_iter()
        .map(|(name, entry)| Module::new(name, entry))
        .collect();
    modules.sort_by(|left, right| left.name.cmp(&right.name));

    let runtime_manifest = fs::read_to_string(repo_path(RT_MANIFEST)).context(RT_MANIFEST)?;
    Ok((modules, runtime_manifest))
}

fn generate(check: bool) -> Result<()> {
    let (modules, runtime_manifest) = load()?;
    let order = validate(&modules, &runtime_manifest)?;
    let sources = [
        (TABLE, None, render_table(&modules, &order)),
        (REGISTRY, None, render_registry(&order)),
        (
            RT_MANIFEST,
            Some(runtime_manifest.as_str()),
            render_manifest(&runtime_manifest, &modules)?,
        ),
    ];

    let mut stale = Vec::new();
    for (name, current, expected) in &sources {
        if !sync(&repo_path(name), *current, expected, check)? {
            stale.push(*name);
        }
    }

    if stale.is_empty() {
        return Ok(());
    }

    if check {
        bail!(
            "generated files disagree with their source: {}\nrun `cargo xtask gen` to regenerate.",
            stale.join(", ")
        );
    }

    println!("regenerated: {}", stale.join(", "));
    Ok(())
}

fn sync(path: &Path, current: Option<&str>, expected: &str, check: bool) -> Result<bool> {
    let matches = current.map_or_else(
        || fs::read_to_string(path).ok().as_deref() == Some(expected),
        |existing| existing == expected,
    );
    if matches {
        return Ok(true);
    }
    if !check {
        fs::write(path, expected).with_context(|| path.display().to_string())?;
    }
    Ok(false)
}

fn validate<'a>(modules: &'a [Module], runtime_manifest: &str) -> Result<Vec<&'a Module>> {
    let cargo_manifest: CargoManifest = toml::from_str(runtime_manifest).context(RT_MANIFEST)?;
    let mut features: BTreeMap<&str, &str> = thinpack_pack::Backend::ALL
        .into_iter()
        .map(|backend| (backend.feature(), "thinpack-rt backend"))
        .collect();
    let mut builtins = BTreeMap::new();
    let mut globals = BTreeMap::new();
    let mut checked_dependencies = BTreeSet::new();

    for module in modules {
        if !is_module_name(&module.name) {
            bail!(
                "module name `{}` must be a lowercase identifier (a letter followed by lowercase letters, digits or underscores)",
                module.name
            );
        }
        if let Some(other) = features.insert(&module.feature, &module.name) {
            bail!(
                "feature `{}` is declared twice: by `{other}` and by `{}`",
                module.feature,
                module.name
            );
        }
        if module.builtins.is_empty() && module.globals.is_empty() {
            bail!("module `{}` declares no builtin or global", module.name);
        }
        for builtin in &module.builtins {
            if let Some(other) = builtins.insert(builtin, &module.name) {
                bail!(
                    "builtin `{builtin}` is declared twice: by `{other}` and by `{}`",
                    module.name
                );
            }
        }
        for global in &module.globals {
            if let Some(other) = globals.insert(global, &module.name) {
                bail!(
                    "global `{global}` is declared twice: by `{other}` and by `{}`",
                    module.name
                );
            }
        }
        check_crate_dir(&module.krate)?;
        if module.js_only {
            let relative = format!("crates/node/builtins/src/{}/mod.rs", module.name);
            if !repo_path(&relative).is_file() {
                bail!("no source file {relative} for module `{}`", module.name);
            }
        }
        if checked_dependencies.insert(module.krate.as_str()) {
            check_optional_dependency(&cargo_manifest, &module.krate)?;
        }
    }

    for module in modules {
        for dep in &module.deps {
            if dep == &module.name {
                bail!("module `{}` depends on itself", module.name);
            }
            if !modules.iter().any(|candidate| &candidate.name == dep) {
                bail!(
                    "module `{}` depends on undeclared module `{dep}`",
                    module.name
                );
            }
        }
        for dep in &module.optional_deps {
            if dep == &module.name {
                bail!("module `{}` optionally depends on itself", module.name);
            }
            if !modules.iter().any(|candidate| &candidate.name == dep) {
                bail!(
                    "module `{}` optionally depends on undeclared module `{dep}`",
                    module.name
                );
            }
        }
        for layer in &module.layers {
            if !is_layer_name(layer) {
                bail!("layer `{layer}` must be a package name starting with `thinpack-`");
            }
            check_crate_dir(layer)?;
            if checked_dependencies.insert(layer.as_str()) {
                check_optional_dependency(&cargo_manifest, layer)?;
            }
        }
    }

    dependency_order(modules)
}

fn is_module_name(name: &str) -> bool {
    let mut chars = name.chars();
    let starts_lowercase = chars.next().is_some_and(|first| first.is_ascii_lowercase());
    starts_lowercase && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_layer_name(name: &str) -> bool {
    name.strip_prefix("thinpack-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

fn dependency_order(modules: &[Module]) -> Result<Vec<&Module>> {
    let mut ordered: Vec<&Module> = Vec::with_capacity(modules.len());
    let mut remaining: Vec<&Module> = modules.iter().collect();

    while !remaining.is_empty() {
        let ready: Vec<&Module> = remaining
            .iter()
            .copied()
            .filter(|module| {
                module
                    .deps
                    .iter()
                    .all(|dep| ordered.iter().any(|done| done.name == *dep))
            })
            .collect();

        if ready.is_empty() {
            let names: Vec<&str> = remaining
                .iter()
                .map(|module| module.name.as_str())
                .collect();
            bail!("dependency cycle: {}", names.join(", "));
        }

        remaining.retain(|module| !ready.iter().any(|before| before.name == module.name));
        ordered.extend(ready);
    }

    Ok(ordered)
}

/// Checks that `krate` has a crate directory: `crates/node/<name>` for a module crate and
/// `crates/<package>` for anything else.
fn check_crate_dir(krate: &str) -> Result<()> {
    let relative = if let Some(name) = krate.strip_prefix("thinpack-node-") {
        format!("crates/node/{name}")
    } else if krate.starts_with("thinpack-") {
        format!("crates/{krate}")
    } else {
        bail!("package `{krate}` must start with thinpack-");
    };

    if !repo_path(&relative).join("Cargo.toml").is_file() {
        bail!("no crate directory {relative} for package `{krate}`");
    }
    Ok(())
}

fn check_optional_dependency(manifest: &CargoManifest, krate: &str) -> Result<()> {
    let dep = manifest
        .dependencies
        .get(krate)
        .ok_or_else(|| anyhow!("{RT_MANIFEST} has no dependency on `{krate}`"))?;
    let optional = dep
        .as_table()
        .and_then(|table| table.get("optional"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    if !optional {
        bail!(
            "`{krate}` must be an optional dependency, otherwise it is linked even when disabled"
        );
    }
    Ok(())
}

fn render_table(modules: &[Module], ordered: &[&Module]) -> String {
    // `optional_deps` stays in the manifest: xtask validates it and documents
    // the lazy dependencies, but no generated consumer reads it back.
    let mut source = String::from(
        r"/// The runtime view of a module: every builtin it provides, whether or not the module is
/// compiled into this template. The loader's omitted-builtin diagnostics and
/// `--capabilities` read this table, so it never gains the packer-only columns.
#[derive(Debug)]
pub(crate) struct BuiltinModule {
    pub name: &'static str,
    pub builtins: &'static [&'static str],
}

#[rustfmt::skip]
pub(crate) const BUILTIN_MODULES: &[BuiltinModule] = &[
",
    );

    for module in modules {
        let _ = writeln!(
            source,
            "    BuiltinModule {{ name: {:?}, builtins: &{} }},",
            module.name,
            string_slice(&module.builtins)
        );
    }

    source.push_str(
        r"];

#[derive(Debug)]
pub struct Module {
    pub name: &'static str,
    pub feature: &'static str,
    pub builtins: &'static [&'static str],
    pub deps: &'static [&'static str],
    pub globals: &'static [&'static str],
    pub layers: &'static [&'static str],
    pub registration_order: usize,
    pub ambient: bool,
    pub optional: bool,
    pub node_prefixed_only: bool,
}

#[rustfmt::skip]
pub const MODULES: &[Module] = &[
",
    );

    for (index, module) in modules.iter().enumerate() {
        source.push_str("    Module {\n");
        let _ = writeln!(source, "        name: BUILTIN_MODULES[{index}].name,");
        let _ = writeln!(source, "        feature: {:?},", module.feature);
        let _ = writeln!(
            source,
            "        builtins: BUILTIN_MODULES[{index}].builtins,"
        );
        let _ = writeln!(source, "        deps: &{},", string_slice(&module.deps));
        let _ = writeln!(
            source,
            "        globals: &{},",
            string_slice(&module.globals)
        );
        let _ = writeln!(source, "        layers: &{},", string_slice(&module.layers));
        let order = ordered
            .iter()
            .position(|entry| entry.name == module.name)
            .unwrap();
        let _ = writeln!(source, "        registration_order: {order},");
        let _ = writeln!(source, "        ambient: {},", module.ambient);
        let _ = writeln!(source, "        optional: {},", module.optional);
        let _ = writeln!(
            source,
            "        node_prefixed_only: {},",
            module.node_prefixed_only
        );
        source.push_str("    },\n");
    }

    let layer_names: Vec<String> = layers(ordered)
        .into_iter()
        .map(|(layer, _)| layer.to_owned())
        .collect();
    let _ = write!(
        source,
        "];\n\npub const LINK_LAYERS: &[&str] = &{};\n",
        string_slice(&layer_names)
    );
    source
}

fn render_registry(ordered: &[&Module]) -> String {
    let layer_users: BTreeMap<&str, Vec<&Module>> = layers(ordered).into_iter().collect();
    let mut emitted_layers = BTreeSet::new();
    let mut source = String::from("registrations! {\n");

    for module in ordered {
        for layer in &module.layers {
            if !emitted_layers.insert(layer.as_str()) {
                continue;
            }
            let users = &layer_users[layer.as_str()];
            let features: Vec<String> = users
                .iter()
                .map(|user| format!("feature = {:?}", user.feature))
                .collect();
            let condition = if let [only] = features.as_slice() {
                only.clone()
            } else {
                format!("any({})", features.join(", "))
            };
            let krate = layer.replace('-', "_");
            let symbol = krate.to_ascii_uppercase();
            let _ = writeln!(source, "    #[cfg({condition})]");
            let _ = writeln!(
                source,
                "    THINPACK_LINK_LAYER_{symbol}: None => push {krate},"
            );
        }

        let symbol = module.name.to_ascii_uppercase();
        let mut krate = module.krate.replace('-', "_");
        if module.js_only {
            let _ = write!(krate, "::{}", module.name);
        }
        let action = if module.per_isolate { "extend" } else { "push" };
        let _ = writeln!(source, "    #[cfg(feature = {:?})]", module.feature);
        let _ = writeln!(
            source,
            "    THINPACK_LINK_MODULE_{symbol}: Some({:?}) => {action} {krate},",
            module.name
        );
    }
    source.push_str("}\n");
    source
}

fn render_manifest(manifest: &str, modules: &[Module]) -> Result<String> {
    let begin = manifest
        .find(FEATURES_BEGIN)
        .ok_or_else(|| anyhow!("{RT_MANIFEST} lacks `{FEATURES_BEGIN}`"))?;
    let end = manifest
        .find(FEATURES_END)
        .ok_or_else(|| anyhow!("{RT_MANIFEST} lacks `{FEATURES_END}`"))?;

    let all: Vec<String> = modules
        .iter()
        .map(|module| format!("{:?}", module.feature))
        .collect();
    let mut block =
        format!("{FEATURES_BEGIN}\n[features]\ndefault = [\"backend-quickjs\", \"node-all\"]\n");
    for backend in thinpack_pack::Backend::ALL {
        let feature = backend.feature();
        let target = feature.replace("backend-", "thinpack-core/backend-");
        let _ = writeln!(block, "{feature} = [\"{target}\"]");
    }
    let _ = writeln!(block, "node-all = [{}]", all.join(", "));
    for module in modules {
        let mut entries = vec![format!("\"dep:{}\"", module.krate)];
        if module.js_only {
            let slug = module.name.replace('_', "-");
            entries.push(format!("\"{}/{slug}\"", module.krate));
        }
        entries.extend(
            module
                .deps
                .iter()
                .map(|dep| format!("\"{}\"", feature_of(modules, dep))),
        );
        entries.extend(module.layers.iter().map(|layer| format!("\"dep:{layer}\"")));
        let _ = writeln!(block, "{} = [{}]", module.feature, entries.join(", "));
    }
    block.push_str("link-kit = [\"node-all\"]\n");
    block.push_str(FEATURES_END);

    let mut rendered = String::with_capacity(manifest.len() + block.len());
    rendered.push_str(&manifest[..begin]);
    rendered.push_str(&block);
    rendered.push_str(&manifest[end + FEATURES_END.len()..]);
    Ok(rendered)
}

fn feature_of<'a>(modules: &'a [Module], name: &str) -> &'a str {
    modules
        .iter()
        .find(|module| module.name == name)
        .map(|module| module.feature.as_str())
        .expect("validate() rejects unknown dependencies")
}

/// The shared layer crates in first-appearance order, each with the modules that list it.
fn layers<'a>(ordered: &[&'a Module]) -> Vec<(&'a str, Vec<&'a Module>)> {
    let mut layers: Vec<(&str, Vec<&Module>)> = Vec::new();
    for module in ordered {
        for layer in &module.layers {
            match layers.iter_mut().find(|(name, _)| name == layer) {
                Some((_, users)) => users.push(module),
                None => layers.push((layer, vec![module])),
            }
        }
    }
    layers
}

fn string_slice(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| format!("{value:?}")).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, deps: &[&str]) -> Module {
        Module::new(
            name.to_owned(),
            Entry {
                builtins: vec![name.to_owned()],
                deps: deps.iter().map(ToString::to_string).collect(),
                ..Entry::default()
            },
        )
    }

    fn layered_module(name: &str, deps: &[&str], layers: &[&str]) -> Module {
        Module::new(
            name.to_owned(),
            Entry {
                builtins: vec![name.to_owned()],
                deps: deps.iter().map(ToString::to_string).collect(),
                layers: layers.iter().map(ToString::to_string).collect(),
                ..Entry::default()
            },
        )
    }

    #[test]
    fn accepts_an_acyclic_graph() {
        let modules = [module("buffer", &[]), module("stream", &["buffer"])];
        assert_eq!(dependency_order(&modules).unwrap().len(), 2);
    }

    #[test]
    fn rejects_a_cycle() {
        let modules = [module("stream", &["fs"]), module("fs", &["stream"])];
        let error = dependency_order(&modules)
            .expect_err("dependency cycle must be rejected")
            .to_string();
        assert!(error.contains("dependency cycle"), "{error}");
    }

    #[test]
    fn manifest_features_pull_in_dependencies() {
        let manifest = "# BEGIN GENERATED FEATURES\n# END GENERATED FEATURES\n";
        let modules = [
            Module::new(
                "path".to_owned(),
                Entry {
                    builtins: vec!["path".to_owned()],
                    js_only: true,
                    deps: vec!["process".to_owned()],
                    layers: vec!["thinpack-glob".to_owned()],
                    ..Entry::default()
                },
            ),
            module("process", &[]),
        ];
        let rendered = render_manifest(manifest, &modules).expect("markers exist");

        assert!(rendered.contains("node-process = [\"dep:thinpack-node-process\"]"));
        assert!(rendered.contains(concat!(
            "node-path = [\"dep:thinpack-node-builtins\", \"thinpack-node-builtins/path\", ",
            "\"node-process\", \"dep:thinpack-glob\"]"
        )));
        assert!(rendered.contains("default = [\"backend-quickjs\", \"node-all\"]"));
        assert!(rendered.contains("node-all = [\"node-path\", \"node-process\"]"));
    }

    #[test]
    fn js_only_module_preserves_its_link_symbol() {
        let module = Module::new(
            "async_hooks".to_owned(),
            Entry {
                builtins: vec!["async_hooks".to_owned()],
                js_only: true,
                ..Entry::default()
            },
        );
        let rendered = render_registry(&[&module]);

        assert!(rendered.contains(concat!(
            "THINPACK_LINK_MODULE_ASYNC_HOOKS: Some(\"async_hooks\")",
            " => push thinpack_node_builtins::async_hooks,"
        )));
    }

    #[test]
    fn manifest_features_enable_the_layers_a_module_uses() {
        let manifest = "# BEGIN GENERATED FEATURES\n# END GENERATED FEATURES\n";
        let modules = [
            layered_module("child_process", &[], &["thinpack-child"]),
            layered_module("cluster", &[], &["thinpack-child"]),
        ];
        let rendered = render_manifest(manifest, &modules).expect("markers exist");

        assert!(
            rendered
                .contains("node-cluster = [\"dep:thinpack-node-cluster\", \"dep:thinpack-child\"]")
        );
    }

    #[test]
    fn a_per_isolate_module_receives_the_isolate_inputs() {
        let modules = [Module::new(
            "isolate".to_owned(),
            Entry {
                builtins: vec!["isolate".to_owned()],
                per_isolate: true,
                ..Entry::default()
            },
        )];
        let order = dependency_order(&modules).expect("the graph is acyclic");
        let rendered = render_registry(&order);

        assert!(rendered.contains("Some(\"isolate\") => extend thinpack_node_isolate"));
    }

    #[test]
    fn a_shared_layer_is_registered_once_before_its_first_user_and_after_earlier_deps() {
        let modules = [
            layered_module("child_process", &["process"], &["thinpack-child"]),
            layered_module("cluster", &["process"], &["thinpack-child"]),
            module("process", &[]),
        ];
        let order = dependency_order(&modules).expect("the graph is acyclic");
        let rendered = render_registry(&order);

        assert_eq!(rendered.matches("None => push thinpack_child,").count(), 1);
        let process = rendered
            .find("Some(\"process\") => push thinpack_node_process,")
            .expect("process is registered");
        let layer = rendered
            .find("None => push thinpack_child,")
            .expect("the layer is registered");
        let child_process = rendered
            .find("Some(\"child_process\") => push thinpack_node_child_process,")
            .expect("child_process is registered");
        let cluster = rendered
            .find("Some(\"cluster\") => push thinpack_node_cluster,")
            .expect("cluster is registered");
        assert!(
            process < layer,
            "a layer is registered after dependencies of its first user:\n{rendered}"
        );
        assert!(
            layer < child_process && child_process < cluster,
            "a layer is registered immediately before its first user:\n{rendered}"
        );
        assert!(
            rendered.contains(
                "#[cfg(any(feature = \"node-child-process\", feature = \"node-cluster\"))]"
            )
        );
    }

    #[test]
    fn optional_dependency_check_parses_toml_tables() {
        let manifest: CargoManifest = toml::from_str(
            r#"
[dependencies]
thinpack-glob = { workspace = true, optional = true }
thinpack-required = { workspace = true }
thinpack-string = "1.0"

[dependencies.thinpack-child]
workspace = true
optional = true

[dev-dependencies]
thinpack-dev-only = { version = "1", optional = true }
"#,
        )
        .unwrap();

        check_optional_dependency(&manifest, "thinpack-glob").unwrap();
        check_optional_dependency(&manifest, "thinpack-child").unwrap();
        assert!(
            check_optional_dependency(&manifest, "thinpack-required")
                .unwrap_err()
                .to_string()
                .contains("must be an optional dependency")
        );
        assert!(
            check_optional_dependency(&manifest, "thinpack-string")
                .unwrap_err()
                .to_string()
                .contains("must be an optional dependency")
        );
        assert!(
            check_optional_dependency(&manifest, "thinpack-dev-only")
                .unwrap_err()
                .to_string()
                .contains("has no dependency")
        );
    }
}
