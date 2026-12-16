mod table;

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use table::BUILTIN_MODULES;
pub use table::{LINK_LAYERS, MODULES, Module};

#[must_use]
pub fn module(name: &str) -> Option<&'static Module> {
    MODULES.iter().find(|module| module.name == name)
}

/// Builtins of a catalog module, whether or not the module is compiled in.
#[must_use]
pub fn module_builtins(name: &str) -> Option<&'static [&'static str]> {
    BUILTIN_MODULES
        .iter()
        .find(|module| module.name == name)
        .map(|module| module.builtins)
}

/// Module that owns `builtin`, accepting the optional `node:` prefix.
#[must_use]
pub fn module_of_builtin(builtin: &str) -> Option<&'static str> {
    static OWNERS: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let name = builtin.strip_prefix("node:").unwrap_or(builtin);
    OWNERS
        .get_or_init(|| {
            let mut owners = HashMap::new();
            for module in BUILTIN_MODULES {
                for &builtin in module.builtins {
                    owners.entry(builtin).or_insert(module.name);
                }
            }
            owners
        })
        .get(name)
        .copied()
}

/// Node.js core modules Thinpack knows about but does not provide as a
/// capability. Recognising their bare names lets packing report an unsupported
/// builtin instead of falling back to npm resolution and suggesting
/// `--allow-missing`.
const UNSUPPORTED_BUILTINS: &[&str] = &[
    "_http_agent",
    "_http_client",
    "_http_common",
    "_http_incoming",
    "_http_outgoing",
    "_http_server",
    "_tls_common",
    "_tls_wrap",
    "inspector/promises",
    "sys",
    "test/reporters",
    "trace_events",
    "wasi",
];

/// Whether `builtin` names any Node.js core module Thinpack recognises,
/// including core modules it does not ship, with or without the `node:` prefix.
#[must_use]
pub fn is_node_builtin(builtin: &str) -> bool {
    let name = builtin.strip_prefix("node:").unwrap_or(builtin);
    module_of_builtin(name).is_some() || UNSUPPORTED_BUILTINS.contains(&name)
}

pub fn baseline() -> impl Iterator<Item = &'static Module> {
    MODULES.iter().filter(|module| module.ambient)
}

#[must_use]
pub fn module_for_builtin(builtin: &str) -> Option<&'static Module> {
    static OWNERS: OnceLock<HashMap<&'static str, &'static Module>> = OnceLock::new();
    let name = builtin.strip_prefix("node:").unwrap_or(builtin);
    OWNERS
        .get_or_init(|| index_modules(|module| module.builtins))
        .get(name)
        .copied()
}

#[must_use]
pub fn module_for_global(global: &str) -> Option<&'static Module> {
    static OWNERS: OnceLock<HashMap<&'static str, &'static Module>> = OnceLock::new();
    OWNERS
        .get_or_init(|| index_modules(|module| module.globals))
        .get(global)
        .copied()
}

fn index_modules(
    names: impl Fn(&Module) -> &'static [&'static str],
) -> HashMap<&'static str, &'static Module> {
    let mut owners = HashMap::new();
    for module in MODULES {
        for &name in names(module) {
            owners.entry(name).or_insert(module);
        }
    }
    owners
}

/// # Errors
///
/// Returns the name of a module that has no entry in the capability table.
pub fn closure(roots: &[String]) -> Result<Vec<&'static Module>, String> {
    closure_excluding(roots, &[])
}

/// Computes the transitive capability closure while excluding `excluded` modules and any
/// dependencies only reachable through them.
///
/// # Errors
///
/// Returns the name of a module that has no entry in the capability table.
pub fn closure_excluding(
    roots: &[String],
    excluded: &[String],
) -> Result<Vec<&'static Module>, String> {
    let mut included: BTreeSet<&'static str> = BTreeSet::default();
    let mut pending: Vec<String> = roots.to_vec();

    while let Some(name) = pending.pop() {
        let module = module(&name).ok_or_else(|| format!("unknown module `{name}`"))?;
        if excluded.iter().any(|skipped| skipped == module.name) {
            continue;
        }
        if included.insert(module.name) {
            pending.extend(
                module
                    .deps
                    .iter()
                    .filter(|dep| !excluded.iter().any(|skipped| skipped == *dep))
                    .map(|dep| (*dep).to_owned()),
            );
        }
    }

    Ok(MODULES
        .iter()
        .filter(|module| included.contains(module.name))
        .collect())
}

#[must_use]
pub fn capabilities_hash(names: &[&str]) -> u64 {
    let mut sorted: Vec<&str> = names.to_vec();
    sorted.sort_unstable();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for name in sorted {
        for byte in name.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= u64::from(b'\n');
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
