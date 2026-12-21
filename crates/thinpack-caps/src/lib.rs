mod table;

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use table::BUILTIN_MODULES;
pub use table::{LINK_LAYERS, MODULES, Module};

#[must_use]
pub fn module(name: &str) -> Option<&'static Module> {
    MODULES
        .binary_search_by_key(&name, |module| module.name)
        .ok()
        .map(|index| &MODULES[index])
}

/// Builtins of a catalog module, whether or not the module is compiled in.
#[must_use]
pub fn module_builtins(name: &str) -> Option<&'static [&'static str]> {
    BUILTIN_MODULES
        .binary_search_by_key(&name, |module| module.name)
        .ok()
        .map(|index| BUILTIN_MODULES[index].builtins)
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
    let mut pending: Vec<&str> = roots.iter().map(String::as_str).collect();

    while let Some(name) = pending.pop() {
        let module = module(name).ok_or_else(|| format!("unknown module `{name}`"))?;
        if excluded.iter().any(|skipped| skipped == module.name) {
            continue;
        }
        if included.insert(module.name) {
            pending.extend(module.deps.iter().copied());
        }
    }

    Ok(MODULES
        .iter()
        .filter(|module| included.contains(module.name))
        .collect())
}

fn fnv1a_names(names: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for name in names {
        for &byte in name.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= u64::from(b'\n');
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[must_use]
pub fn capabilities_hash(names: &[&str]) -> u64 {
    if names.is_sorted() {
        return fnv1a_names(names);
    }
    let mut sorted = names.to_vec();
    sorted.sort_unstable();
    fnv1a_names(&sorted)
}

#[cfg(test)]
mod tests {
    use super::{
        BUILTIN_MODULES, MODULES, capabilities_hash, closure_excluding, module, module_builtins,
    };

    #[test]
    fn module_tables_are_strictly_sorted_for_binary_search() {
        assert!(MODULES.windows(2).all(|pair| pair[0].name < pair[1].name));
        assert!(
            BUILTIN_MODULES
                .windows(2)
                .all(|pair| pair[0].name < pair[1].name)
        );
        for entry in MODULES {
            assert_eq!(module(entry.name).map(|m| m.name), Some(entry.name));
            assert_eq!(module_builtins(entry.name), Some(entry.builtins));
        }
        assert!(module("nonexistent").is_none());
        assert!(module_builtins("nonexistent").is_none());
    }

    #[test]
    fn events_and_stream_closures_include_async_hooks() {
        for root in ["events", "stream"] {
            let modules =
                closure_excluding(&[root.to_owned()], &[]).expect("capability closure succeeds");
            assert!(
                modules.iter().any(|module| module.name == "async_hooks"),
                "{root} closure omitted async_hooks"
            );

            let without_async_hooks =
                closure_excluding(&[root.to_owned()], &["async_hooks".to_owned()])
                    .expect("capability closure without async_hooks succeeds");
            assert!(
                !without_async_hooks
                    .iter()
                    .any(|module| module.name == "async_hooks"),
                "{root} closure kept explicitly excluded async_hooks"
            );
        }
    }

    #[test]
    fn closure_excluding_prunes_excluded_branches() {
        let with_http =
            closure_excluding(&["https".to_owned()], &[]).expect("https closure succeeds");
        assert!(with_http.iter().any(|m| m.name == "http"));
        assert!(with_http.iter().any(|m| m.name == "tls"));

        let without_tls = closure_excluding(&["https".to_owned()], &["tls".to_owned()])
            .expect("https closure without tls succeeds");
        assert!(without_tls.iter().any(|m| m.name == "https"));
        assert!(without_tls.iter().any(|m| m.name == "http"));
        assert!(!without_tls.iter().any(|m| m.name == "tls"));

        assert!(closure_excluding(&["nonexistent".to_owned()], &[]).is_err());
    }

    #[test]
    fn capabilities_hash_matches_for_sorted_and_unsorted_inputs() {
        let sorted = ["assert", "buffer", "crypto", "zlib"];
        let unsorted = ["zlib", "buffer", "assert", "crypto"];
        assert_eq!(capabilities_hash(&sorted), capabilities_hash(&unsorted));
        assert_eq!(capabilities_hash(&[]), 0xcbf2_9ce4_8422_2325);
    }
}
