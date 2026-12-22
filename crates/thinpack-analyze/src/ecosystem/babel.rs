//! Babel configuration discovery for preset and plugin packages.

use std::path::{Path, PathBuf};

use thinpack_resolve::{FileSystem, HostFs, Resolver};

/// Discover preset and plugin packages named in a Babel JSON config.
///
/// Babel resolves those package names relative to the config directory, so a
/// standalone pack has to carry them even though no JavaScript module imports
/// them statically.
#[must_use]
pub fn discover_babel_config_packages(root: &Path) -> Vec<PathBuf> {
    let fs = HostFs;
    let config_path = [".babelrc", ".babelrc.json", "babel.config.json"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| fs.is_file(path));
    let Some(config_path) = config_path else {
        return Vec::new();
    };
    let Ok(bytes) = fs.read(&config_path) else {
        return Vec::new();
    };
    let Ok(config) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let resolver = Resolver::new(&fs);
    let mut packages = Vec::new();
    for (field, kind) in [("presets", "preset"), ("plugins", "plugin")] {
        let Some(entries) = config.get(field).and_then(serde_json::Value::as_array) else {
            continue;
        };
        for entry in entries {
            let name = match entry {
                serde_json::Value::String(name) => name.as_str(),
                serde_json::Value::Array(items) => {
                    let Some(name) = items.first().and_then(serde_json::Value::as_str) else {
                        continue;
                    };
                    name
                }
                _ => continue,
            };
            if name.starts_with('.') || name.starts_with('/') {
                continue;
            }
            let specifier = standardize_babel_package(kind, name);
            let Ok(entry_path) = resolver.resolve_path(&specifier, &config_path) else {
                continue;
            };
            let package_name = thinpack_resolve::package_name(&specifier);
            let package_path = Path::new(package_name);
            let Some(directory) = entry_path.parent().and_then(|parent| {
                parent.ancestors().find(|ancestor| {
                    ancestor.ends_with(package_path) && fs.is_file(&ancestor.join("package.json"))
                })
            }) else {
                continue;
            };
            let directory = directory.to_path_buf();
            if !packages.contains(&directory) {
                packages.push(directory);
            }
        }
    }
    packages
}

fn standardize_babel_package(kind: &str, name: &str) -> String {
    let name = name.strip_prefix("module:").unwrap_or(name);
    if let Some(rest) = name.strip_prefix("@babel/") {
        if rest.starts_with(&format!("{kind}-")) {
            return name.to_owned();
        }
        return format!("@babel/{kind}-{rest}");
    }
    if name.starts_with('@') {
        let Some((scope, package)) = name.split_once('/') else {
            return format!("{name}/babel-{kind}");
        };
        let marker = format!("babel-{kind}");
        if package.starts_with(&format!("{kind}-")) || package.contains(&marker) {
            return name.to_owned();
        }
        return format!("{scope}/babel-{kind}-{package}");
    }
    let prefix = format!("babel-{kind}-");
    if name.starts_with(&prefix) {
        name.to_owned()
    } else {
        format!("{prefix}{name}")
    }
}
