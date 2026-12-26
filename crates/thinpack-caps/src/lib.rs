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
    /// An excluded module is ambient or a hard dependency of an ambient module.
    CannotExcludeAmbient {
        module: &'static str,
        via: Option<&'static str>,
    },
    /// An excluded module is still required (directly or transitively) as a hard dependency
    /// by one or more retained modules.
    RequiredByIncluded {
        excluded: &'static str,
        required_by: Vec<&'static str>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModule(name) => write!(formatter, "unknown module `{name}`"),
            Self::CannotExcludeAmbient { module, via: None } => write!(
                formatter,
                "cannot exclude ambient module `{module}` (always required by the runtime)"
            ),
            Self::CannotExcludeAmbient {
                module,
                via: Some(ambient),
            } => write!(
                formatter,
                "cannot exclude `{module}` because it is required by ambient module `{ambient}`"
            ),
            Self::RequiredByIncluded {
                excluded,
                required_by,
            } => {
                write!(
                    formatter,
                    "cannot exclude `{excluded}` because it is required by "
                )?;
                for (index, dependent) in required_by.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(", ")?;
                    }
                    write!(formatter, "`{dependent}`")?;
                }
                Ok(())
            }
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

/// Computes the bitmask of all ambient modules and their transitive hard
/// dependencies, recording which ambient module pulls in each non-ambient
/// dependency.
fn ambient_closure() -> (u64, [Option<&'static str>; 64]) {
    const { assert!(MODULES.len() <= 64) };
    let mut mask: u64 = 0;
    let mut via: [Option<&'static str>; 64] = [None; 64];

    for (ambient_index, module) in MODULES.iter().enumerate() {
        if !module.ambient {
            continue;
        }
        let ambient_bit = 1u64 << ambient_index;
        mask |= ambient_bit;
        via[ambient_index] = None;

        let mut visited = ambient_bit;
        let mut pending: u64 = 0;
        for &dep in module.deps {
            if let Some(dep_index) = module_index(dep) {
                let dep_bit = 1u64 << dep_index;
                if visited & dep_bit == 0 {
                    pending |= dep_bit;
                }
            }
        }
        while pending != 0 {
            let index = pending.trailing_zeros() as usize;
            let bit = 1u64 << index;
            pending &= !bit;
            if visited & bit != 0 {
                continue;
            }
            visited |= bit;
            mask |= bit;
            if !MODULES[index].ambient && via[index].is_none() {
                via[index] = Some(module.name);
            }
            for &dep in MODULES[index].deps {
                if let Some(dep_index) = module_index(dep) {
                    let dep_bit = 1u64 << dep_index;
                    if visited & dep_bit == 0 {
                        pending |= dep_bit;
                    }
                }
            }
        }
    }

    (mask, via)
}

fn check_excluded_ambient(excluded_mask: u64) -> Result<(), Error> {
    let (ambient_mask, ambient_via) = ambient_closure();
    let excluded_ambient = excluded_mask & ambient_mask;
    if excluded_ambient == 0 {
        return Ok(());
    }
    let mut remaining = excluded_ambient;
    let mut first_transitive = None;
    while remaining != 0 {
        let index = remaining.trailing_zeros() as usize;
        remaining &= remaining - 1;
        if MODULES[index].ambient {
            return Err(Error::CannotExcludeAmbient {
                module: MODULES[index].name,
                via: None,
            });
        }
        first_transitive.get_or_insert(index);
    }
    if let Some(index) = first_transitive {
        return Err(Error::CannotExcludeAmbient {
            module: MODULES[index].name,
            via: ambient_via[index],
        });
    }
    Ok(())
}

fn check_hard_dependencies(included: u64, excluded_mask: u64) -> Result<(), Error> {
    let mut excluded_remaining = excluded_mask;
    while excluded_remaining != 0 {
        let excluded_index = excluded_remaining.trailing_zeros() as usize;
        excluded_remaining &= excluded_remaining - 1;
        let excluded_bit = 1u64 << excluded_index;
        let excluded_name = MODULES[excluded_index].name;

        // Compute reverse hard-dependency reachability within `included` so all
        // retained modules that directly or transitively require `excluded_name`
        // are reported together (making `--without <excluded>,<dependents>` succeed
        // on the first try).
        let mut needing = excluded_bit;
        loop {
            let mut added = 0u64;
            let mut candidates = included & !needing;
            while candidates != 0 {
                let index = candidates.trailing_zeros() as usize;
                let bit = 1u64 << index;
                candidates &= candidates - 1;
                if MODULES[index].deps.iter().any(|&dep| {
                    module_index(dep).is_some_and(|dep_index| needing & (1u64 << dep_index) != 0)
                }) {
                    added |= bit;
                }
            }
            if added == 0 {
                break;
            }
            needing |= added;
        }

        let dependents = needing & !excluded_bit;
        if dependents != 0 {
            let mut required_by = Vec::with_capacity(dependents.count_ones() as usize);
            let mut remaining = dependents;
            while remaining != 0 {
                let index = remaining.trailing_zeros() as usize;
                remaining &= remaining - 1;
                required_by.push(MODULES[index].name);
            }
            return Err(Error::RequiredByIncluded {
                excluded: excluded_name,
                required_by,
            });
        }
    }
    Ok(())
}

/// Computes the transitive capability closure while excluding `excluded` modules and any
/// dependencies only reachable through them.
///
/// # Errors
///
/// - Returns [`Error::UnknownModule`] when a module in `roots`, `excluded`, or a transitive
///   dependency has no entry in the capability table.
/// - Returns [`Error::CannotExcludeAmbient`] when an excluded module is ambient or a hard
///   dependency of an ambient module.
/// - Returns [`Error::RequiredByIncluded`] when an excluded module is still required as a
///   hard dependency by a retained module.
pub fn closure_excluding(
    roots: &[String],
    excluded: &[String],
) -> Result<Vec<&'static Module>, Error> {
    const { assert!(MODULES.len() <= 64) };

    let mut root_mask: u64 = 0;
    for name in roots {
        let index = module_index(name).ok_or_else(|| Error::UnknownModule(name.clone()))?;
        root_mask |= 1u64 << index;
    }

    let mut excluded_mask: u64 = 0;
    for name in excluded {
        let index = module_index(name).ok_or_else(|| Error::UnknownModule(name.clone()))?;
        excluded_mask |= 1u64 << index;
    }

    if excluded_mask != 0 {
        check_excluded_ambient(excluded_mask)?;
    }

    let mut included: u64 = 0;
    let mut pending = root_mask & !excluded_mask;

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

    if excluded_mask != 0 {
        check_hard_dependencies(included, excluded_mask)?;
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
    fn compression_stream_globals_select_zlib_without_pulling_zlib_for_stream() {
        for global in ["CompressionStream", "DecompressionStream"] {
            let module = module_for_global(global).expect("compression stream global is mapped");
            assert_eq!(module.name, "zlib");
        }
        let zlib_closure =
            closure_excluding(&["zlib".to_owned()], &[]).expect("zlib closure succeeds");
        assert!(
            zlib_closure.iter().any(|module| module.name == "stream"),
            "zlib closure must include stream so CompressionStream/DecompressionStream globals exist"
        );
        let stream_closure =
            closure_excluding(&["stream".to_owned()], &[]).expect("stream closure succeeds");
        assert!(
            !stream_closure.iter().any(|module| module.name == "zlib"),
            "ordinary stream closure must not pull zlib"
        );
    }

    #[test]
    fn closure_excluding_prunes_excluded_branches() {
        let with_https = closure_excluding(&["https".to_owned(), "dns".to_owned()], &[])
            .expect("https closure succeeds");
        assert!(with_https.iter().any(|m| m.name == "http"));
        assert!(with_https.iter().any(|m| m.name == "tls"));
        assert!(with_https.iter().any(|m| m.name == "dns"));

        let without_https = closure_excluding(
            &["https".to_owned(), "dns".to_owned()],
            &["https".to_owned()],
        )
        .expect("excluding root https prunes its exclusive deps");
        assert!(!without_https.iter().any(|m| m.name == "https"));
        assert!(!without_https.iter().any(|m| m.name == "http"));
        assert!(!without_https.iter().any(|m| m.name == "tls"));
        assert!(without_https.iter().any(|m| m.name == "dns"));

        let error =
            closure_excluding(&["nonexistent".to_owned()], &[]).expect_err("unknown root fails");
        assert_eq!(error, Error::UnknownModule("nonexistent".to_owned()));
        assert_eq!(error.to_string(), "unknown module `nonexistent`");

        let error = closure_excluding(&[], &["nonexistent".to_owned()])
            .expect_err("unknown excluded module fails");
        assert_eq!(error, Error::UnknownModule("nonexistent".to_owned()));
    }

    #[test]
    fn closure_excluding_rejects_ambient_modules_and_their_hard_deps() {
        let baseline_roots: Vec<String> = super::baseline().map(|m| m.name.to_owned()).collect();

        for ambient in ["buffer", "console", "process", "timers", "url"] {
            let error = closure_excluding(&baseline_roots, &[ambient.to_owned()])
                .expect_err(&format!("ambient module `{ambient}` must not be excluded"));
            assert_eq!(
                error,
                Error::CannotExcludeAmbient {
                    module: ambient,
                    via: None,
                }
            );
            assert!(
                error.to_string().contains(ambient) && error.to_string().contains("ambient"),
                "{error}"
            );
        }

        for (dep, expected_ambient) in [("querystring", "url"), ("util", "console")] {
            let error = closure_excluding(&baseline_roots, &[dep.to_owned()])
                .expect_err(&format!("ambient dependency `{dep}` must not be excluded"));
            assert_eq!(
                error,
                Error::CannotExcludeAmbient {
                    module: dep,
                    via: Some(expected_ambient),
                }
            );
            let rendered = error.to_string();
            assert!(
                rendered.contains(dep) && rendered.contains(expected_ambient),
                "{rendered}"
            );
        }

        // Direct ambient violation takes precedence over transitive ambient dep.
        let both = closure_excluding(
            &baseline_roots,
            &["querystring".to_owned(), "url".to_owned()],
        )
        .expect_err("excluding url and querystring must fail");
        assert_eq!(
            both,
            Error::CannotExcludeAmbient {
                module: "url",
                via: None,
            }
        );
    }

    #[test]
    fn closure_excluding_enforces_hard_dependencies_and_allows_optional_deps() {
        let mut fetch_roots: Vec<String> = super::baseline().map(|m| m.name.to_owned()).collect();
        fetch_roots.push("fetch".to_owned());

        // Excluding `stream` while `fetch` is active must fail naming both.
        let conflict = closure_excluding(&fetch_roots, &["stream".to_owned()])
            .expect_err("excluding hard dependency stream of fetch must fail");
        assert_eq!(
            conflict,
            Error::RequiredByIncluded {
                excluded: "stream",
                required_by: vec!["fetch"],
            }
        );
        assert_eq!(
            conflict.to_string(),
            "cannot exclude `stream` because it is required by `fetch`"
        );

        // Multiple retained dependents are reported in canonical order.
        let mut fetch_and_https = fetch_roots.clone();
        fetch_and_https.push("https".to_owned());
        let multi = closure_excluding(&fetch_and_https, &["stream".to_owned()])
            .expect_err("excluding stream with fetch and https must fail");
        assert_eq!(
            multi,
            Error::RequiredByIncluded {
                excluded: "stream",
                required_by: vec!["fetch", "http", "https", "net", "tls"],
            }
        );
        assert_eq!(
            multi.to_string(),
            "cannot exclude `stream` because it is required by `fetch`, `http`, `https`, `net`, `tls`"
        );

        // Excluding both `stream` and `fetch` succeeds cleanly.
        let without_both =
            closure_excluding(&fetch_roots, &["stream".to_owned(), "fetch".to_owned()])
                .expect("excluding both stream and fetch succeeds");
        assert!(!without_both.iter().any(|m| m.name == "fetch"));
        assert!(!without_both.iter().any(|m| m.name == "stream"));
        assert!(without_both.iter().any(|m| m.name == "url"));

        // `http2` and `tls` are optional_deps of `fetch`, so `--without` succeeds even if also in roots.
        let without_http2 = closure_excluding(&fetch_roots, &["http2".to_owned()])
            .expect("excluding optional_dep http2 succeeds");
        assert!(without_http2.iter().any(|m| m.name == "fetch"));
        assert!(!without_http2.iter().any(|m| m.name == "http2"));

        let without_tls = closure_excluding(&fetch_roots, &["tls".to_owned()])
            .expect("excluding optional_dep tls succeeds");
        assert!(without_tls.iter().any(|m| m.name == "fetch"));
        assert!(!without_tls.iter().any(|m| m.name == "tls"));

        let mut fetch_with_http2 = fetch_roots;
        fetch_with_http2.push("http2".to_owned());
        let pruned_http2 = closure_excluding(&fetch_with_http2, &["http2".to_owned()])
            .expect("excluding optional_dep http2 from roots succeeds");
        assert!(pruned_http2.iter().any(|m| m.name == "fetch"));
        assert!(!pruned_http2.iter().any(|m| m.name == "http2"));
    }

    #[test]
    fn closure_excluding_reports_full_transitive_dependents_for_multi_hop_conflicts() {
        let baseline: Vec<String> = super::baseline().map(|m| m.name.to_owned()).collect();

        // Multi-hop: `https` -> `http`/`tls` -> `net`.
        let mut https_roots = baseline.clone();
        https_roots.push("https".to_owned());
        let error = closure_excluding(&https_roots, &["net".to_owned()])
            .expect_err("excluding transitive hard dep net of https must fail");
        assert_eq!(
            error,
            Error::RequiredByIncluded {
                excluded: "net",
                required_by: vec!["http", "https", "tls"],
            }
        );
        let Error::RequiredByIncluded {
            excluded,
            required_by,
        } = error
        else {
            unreachable!();
        };
        let mut suggested = vec![excluded.to_owned()];
        suggested.extend(required_by.into_iter().map(str::to_owned));
        let resolved = closure_excluding(&https_roots, &suggested)
            .expect("excluding reported transitive dependents succeeds on the first try");
        assert!(!resolved.iter().any(|m| m.name == "https"));
        assert!(!resolved.iter().any(|m| m.name == "net"));

        // 3-hop: `cluster` -> `net` -> `stream` -> `string_decoder`.
        let mut cluster_roots = baseline;
        cluster_roots.push("cluster".to_owned());
        let error = closure_excluding(&cluster_roots, &["string_decoder".to_owned()])
            .expect_err("excluding 3-hop hard dep string_decoder of cluster must fail");
        assert_eq!(
            error,
            Error::RequiredByIncluded {
                excluded: "string_decoder",
                required_by: vec!["cluster", "net", "stream"],
            }
        );
        let Error::RequiredByIncluded {
            excluded,
            required_by,
        } = error
        else {
            unreachable!();
        };
        let mut suggested = vec![excluded.to_owned()];
        suggested.extend(required_by.into_iter().map(str::to_owned));
        let resolved = closure_excluding(&cluster_roots, &suggested)
            .expect("excluding cluster transitive dependents succeeds on the first try");
        assert!(!resolved.iter().any(|m| m.name == "cluster"));
        assert!(!resolved.iter().any(|m| m.name == "string_decoder"));
    }

    #[test]
    fn capabilities_hash_matches_for_sorted_and_unsorted_inputs() {
        let sorted = ["assert", "buffer", "crypto", "zlib"];
        let unsorted = ["zlib", "buffer", "assert", "crypto"];
        assert_eq!(capabilities_hash(&sorted), capabilities_hash(&unsorted));
        assert_eq!(capabilities_hash(&[]), 0xcbf2_9ce4_8422_2325);
    }
}
