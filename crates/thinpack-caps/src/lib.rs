mod table;

use std::fmt;

pub use table::{LINK_LAYERS, MODULES, Module};

const fn count_builtins() -> usize {
    let mut total = 0;
    let mut index = 0;
    while index < MODULES.len() {
        total += MODULES[index].builtins.len();
        index += 1;
    }
    total
}

const fn count_globals() -> usize {
    let mut total = 0;
    let mut index = 0;
    while index < MODULES.len() {
        total += MODULES[index].globals.len();
        index += 1;
    }
    total
}

const fn str_lt(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let limit = if left.len() < right.len() {
        left.len()
    } else {
        right.len()
    };
    let mut index = 0;
    while index < limit {
        if left[index] != right[index] {
            return left[index] < right[index];
        }
        index += 1;
    }
    left.len() < right.len()
}

const fn sort_index<const N: usize>(mut table: [(&'static str, u8); N]) -> [(&'static str, u8); N] {
    let mut i = 1;
    while i < N {
        let entry = table[i];
        let mut j = i;
        while j > 0 && str_lt(entry.0, table[j - 1].0) {
            table[j] = table[j - 1];
            j -= 1;
        }
        table[j] = entry;
        i += 1;
    }
    table
}

const BUILTIN_INDEX: [(&str, u8); count_builtins()] = {
    assert!(MODULES.len() <= 64);
    let mut table = [("", 0u8); count_builtins()];
    let mut pos = 0;
    let mut module_index = 0;
    while module_index < MODULES.len() {
        let builtins = MODULES[module_index].builtins;
        let mut i = 0;
        while i < builtins.len() {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "MODULES.len() is statically asserted to be at most 64"
            )]
            {
                table[pos] = (builtins[i], module_index as u8);
            }
            pos += 1;
            i += 1;
        }
        module_index += 1;
    }
    sort_index(table)
};

const GLOBAL_INDEX: [(&str, u8); count_globals()] = {
    assert!(MODULES.len() <= 64);
    let mut table = [("", 0u8); count_globals()];
    let mut pos = 0;
    let mut module_index = 0;
    while module_index < MODULES.len() {
        let globals = MODULES[module_index].globals;
        let mut i = 0;
        while i < globals.len() {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "MODULES.len() is statically asserted to be at most 64"
            )]
            {
                table[pos] = (globals[i], module_index as u8);
            }
            pos += 1;
            i += 1;
        }
        module_index += 1;
    }
    sort_index(table)
};

/// Failure while resolving capability modules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    /// A requested module name is not in the capability catalog.
    UnknownModule(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModule(name) => write!(formatter, "unknown module `{name}`"),
        }
    }
}

impl std::error::Error for Error {}

fn module_index(name: &str) -> Option<usize> {
    MODULES
        .binary_search_by_key(&name, |module| module.name)
        .ok()
}

#[must_use]
pub fn module(name: &str) -> Option<&'static Module> {
    module_index(name).map(|index| &MODULES[index])
}

/// Builtins of a catalog module.
#[must_use]
pub fn module_builtins(name: &str) -> Option<&'static [&'static str]> {
    module(name).map(|module| module.builtins)
}

/// Module that owns `builtin`, accepting the optional `node:` prefix.
///
/// This is a canonical-name lookup for capabilities and diagnostics. Use
/// [`module_of_specifier`] when resolving a module specifier, which follows
/// Node's rule that some builtins require the `node:` prefix.
#[must_use]
pub fn module_of_builtin(builtin: &str) -> Option<&'static str> {
    module_for_builtin(builtin).map(|module| module.name)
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
    let name = builtin.strip_prefix("node:").unwrap_or(builtin);
    BUILTIN_INDEX
        .binary_search_by_key(&name, |&(key, _)| key)
        .ok()
        .map(|index| &MODULES[usize::from(BUILTIN_INDEX[index].1)])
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
    GLOBAL_INDEX
        .binary_search_by_key(&global, |&(key, _)| key)
        .ok()
        .map(|index| &MODULES[usize::from(GLOBAL_INDEX[index].1)])
}

/// # Errors
///
/// Returns [`Error::UnknownModule`] when a module has no entry in the capability table.
pub fn closure(roots: &[String]) -> Result<Vec<&'static Module>, Error> {
    closure_excluding(roots, &[])
}

/// Computes the transitive capability closure while excluding `excluded` modules and any
/// dependencies only reachable through them.
///
/// # Errors
///
/// Returns [`Error::UnknownModule`] when a module has no entry in the capability table.
pub fn closure_excluding(
    roots: &[String],
    excluded: &[String],
) -> Result<Vec<&'static Module>, Error> {
    const { assert!(MODULES.len() <= 64) };

    let mut excluded_mask: u64 = 0;
    for name in excluded {
        if let Some(index) = module_index(name) {
            excluded_mask |= 1u64 << index;
        }
    }

    let mut included: u64 = 0;
    let mut pending: u64 = 0;
    for name in roots {
        let index = module_index(name).ok_or_else(|| Error::UnknownModule(name.clone()))?;
        let bit = 1u64 << index;
        if excluded_mask & bit == 0 {
            pending |= bit;
        }
    }

    while pending != 0 {
        let index = pending.trailing_zeros() as usize;
        let bit = 1u64 << index;
        pending &= !bit;
        if included & bit != 0 {
            continue;
        }
        included |= bit;
        for &dep in MODULES[index].deps {
            let dep_index =
                module_index(dep).ok_or_else(|| Error::UnknownModule(dep.to_owned()))?;
            let dep_bit = 1u64 << dep_index;
            if excluded_mask & dep_bit == 0 && included & dep_bit == 0 {
                pending |= dep_bit;
            }
        }
    }

    let mut result = Vec::with_capacity(included.count_ones() as usize);
    let mut remaining = included;
    while remaining != 0 {
        let index = remaining.trailing_zeros() as usize;
        remaining &= remaining - 1;
        result.push(&MODULES[index]);
    }
    Ok(result)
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
        BUILTIN_INDEX, Error, GLOBAL_INDEX, MODULES, capabilities_hash, closure_excluding,
        is_node_builtin, module, module_builtins, module_for_builtin, module_for_global,
        module_for_specifier, module_of_specifier,
    };

    #[test]
    fn module_tables_are_strictly_sorted_for_binary_search() {
        assert!(MODULES.windows(2).all(|pair| pair[0].name < pair[1].name));
        assert!(BUILTIN_INDEX.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(GLOBAL_INDEX.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for entry in MODULES {
            assert_eq!(module(entry.name).map(|m| m.name), Some(entry.name));
            assert_eq!(module_builtins(entry.name), Some(entry.builtins));
            for &builtin in entry.builtins {
                assert_eq!(
                    module_for_builtin(builtin).map(|m| m.name),
                    Some(entry.name)
                );
            }
            for &global in entry.globals {
                assert_eq!(module_for_global(global).map(|m| m.name), Some(entry.name));
            }
        }
        assert!(module("nonexistent").is_none());
        assert!(module_builtins("nonexistent").is_none());
        assert!(module_for_builtin("nonexistent").is_none());
        assert!(module_for_global("nonexistent").is_none());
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

        let error =
            closure_excluding(&["nonexistent".to_owned()], &[]).expect_err("unknown module fails");
        assert_eq!(error, Error::UnknownModule("nonexistent".to_owned()));
        assert_eq!(error.to_string(), "unknown module `nonexistent`");
    }

    #[test]
    fn capabilities_hash_matches_for_sorted_and_unsorted_inputs() {
        let sorted = ["assert", "buffer", "crypto", "zlib"];
        let unsorted = ["zlib", "buffer", "assert", "crypto"];
        assert_eq!(capabilities_hash(&sorted), capabilities_hash(&unsorted));
        assert_eq!(capabilities_hash(&[]), 0xcbf2_9ce4_8422_2325);
    }
}
