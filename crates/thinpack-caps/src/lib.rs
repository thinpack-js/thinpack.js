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
///
/// This is a canonical-name lookup for capabilities and diagnostics. Use
/// [`module_of_specifier`] when resolving a module specifier, which follows
/// Node's rule that some builtins require the `node:` prefix.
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

/// Whether `builtin` is a Node.js core module specifier Thinpack recognises,
/// including core modules it does not ship.
///
/// `node:`-prefixed names match every recognised core module. Bare names match
/// only modules Node exposes without the prefix, so `node:sqlite` is a builtin
/// while `sqlite` is a package specifier.
#[must_use]
pub fn is_node_builtin(builtin: &str) -> bool {
    builtin.strip_prefix("node:").map_or_else(
        || module_for_specifier(builtin).is_some() || UNSUPPORTED_BUILTINS.contains(&builtin),
        |name| module_of_builtin(name).is_some() || UNSUPPORTED_BUILTINS.contains(&name),
    )
}

pub fn baseline() -> impl Iterator<Item = &'static Module> {
    MODULES.iter().filter(|module| module.ambient)
}

/// Module that owns the canonical `builtin` name, accepting the optional
/// `node:` prefix.
///
/// Capability keys and overrides are stored without the prefix, so this lookup
/// accepts either spelling. Use [`module_for_specifier`] to resolve a module
/// specifier with Node's prefix rules.
#[must_use]
pub fn module_for_builtin(builtin: &str) -> Option<&'static Module> {
    static OWNERS: OnceLock<HashMap<&'static str, &'static Module>> = OnceLock::new();
    let name = builtin.strip_prefix("node:").unwrap_or(builtin);
    OWNERS
        .get_or_init(|| index_modules(|module| module.builtins))
        .get(name)
        .copied()
}

/// Module that owns `specifier`, following Node's builtin resolution rules.
///
/// `node:`-prefixed specifiers can name any catalog builtin. Bare specifiers
/// name only builtins Node exposes without the prefix; `sqlite`, `test`, `sea`
/// and `ffi` resolve as packages when written without `node:`.
#[must_use]
pub fn module_for_specifier(specifier: &str) -> Option<&'static Module> {
    let module = module_for_builtin(specifier)?;
    if !specifier.starts_with("node:") && module.node_prefixed_only {
        return None;
    }
    Some(module)
}

/// Module that owns `specifier`, following Node's builtin resolution rules.
#[must_use]
pub fn module_of_specifier(specifier: &str) -> Option<&'static str> {
    module_for_specifier(specifier).map(|module| module.name)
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
        BUILTIN_MODULES, MODULES, capabilities_hash, closure_excluding, is_node_builtin, module,
        module_builtins, module_for_builtin, module_for_specifier, module_of_specifier,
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
    fn node_scheme_only_builtins_require_the_node_prefix() {
        for builtin in ["ffi", "sea", "sqlite", "test", "test/reporters"] {
            assert!(
                module_for_builtin(builtin).is_some(),
                "canonical lookup failed for {builtin}"
            );
            assert!(
                module_for_specifier(builtin).is_none(),
                "bare {builtin} resolved as a builtin"
            );
            let prefixed = format!("node:{builtin}");
            assert!(
                module_for_specifier(&prefixed).is_some(),
                "{prefixed} did not resolve as a builtin"
            );
            assert!(module_of_specifier(&prefixed).is_some());
            assert!(!is_node_builtin(builtin), "bare {builtin} is a builtin");
            assert!(is_node_builtin(&prefixed), "{prefixed} is not a builtin");
        }
        assert!(module_for_specifier("path").is_some());
        assert!(module_for_specifier("node:path").is_some());
        assert!(is_node_builtin("path"));
        assert!(is_node_builtin("node:path"));
        assert!(is_node_builtin("wasi"));
        assert!(is_node_builtin("node:wasi"));
    }

    #[test]
    fn events_and_stream_closures_do_not_add_public_async_hooks() {
        for root in ["events", "stream"] {
            let modules =
                closure_excluding(&[root.to_owned()], &[]).expect("capability closure succeeds");
            assert!(
                !modules.iter().any(|module| module.name == "async_hooks"),
                "{root} closure pulled the public async_hooks capability"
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
