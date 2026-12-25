//! Type stripping and diagnostics for packed TypeScript and JSX.
//!
//! Packing runs `.ts`/`.mts`/`.cts` through the OXC-based strip-only pass
//! (matching Node.js / `amaro` strip-only semantics), which erases type syntax
//! in place instead of regenerating the source. The payload carries JavaScript
//! that preserves line breaks and therefore its `Function#toString` output.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use thinpack_resolve::Resolver;
use thinpack_ts_strip::ErrorKind;

use crate::Error;

const PREBUILD_HINT: &str =
    "pre-compile with `tsc`, `esbuild`, or `tsdown` and pack the emitted JavaScript entry";

/// Whether `path` is a JSX source file (`.jsx`) that must be compiled before
/// packing.
pub(crate) fn is_jsx(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()) == Some("jsx")
}

fn is_typescript_source(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("ts" | "mts" | "cts")
    )
}

/// Strips the types from a TypeScript module for the packed payload.
///
/// Node's rules apply: only erasable syntax is accepted, so transform-only
/// constructs are rejected here rather than becoming broken JavaScript in the
/// payload. `.tsx` and `.jsx` are not supported, and TypeScript under
/// `node_modules` is refused the way Node refuses it.
pub(crate) fn strip(path: &Path, source: String) -> Result<String, Error> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    if matches!(extension, Some("ts" | "mts" | "cts" | "tsx"))
        && thinpack_resolve::is_under_node_modules(path)
    {
        return Err(Error::Unsupported {
            path: path.to_path_buf(),
            message: "TypeScript under node_modules is not type-stripped (ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING); ship the dependency as JavaScript".to_owned(),
        });
    }
    match extension {
        Some("ts" | "mts" | "cts") => {}
        Some("tsx") => {
            return Err(Error::Unsupported {
                path: path.to_path_buf(),
                message: format!(
                    "TypeScript JSX (.tsx) is not supported in Node.js strip-only mode; {PREBUILD_HINT}"
                ),
            });
        }
        Some("jsx") => {
            return Err(Error::Unsupported {
                path: path.to_path_buf(),
                message: format!("JSX (.jsx) is not supported directly; {PREBUILD_HINT}"),
            });
        }
        _ => return Ok(source),
    }

    let filename = path.display().to_string();
    match thinpack_ts_strip::strip(source, Some(&filename)) {
        Ok(output) => Ok(output),
        Err(error) => {
            let message = error.message().to_owned();
            Err(if error.kind() == ErrorKind::UnsupportedSyntax {
                let base = message.trim_end_matches('.');
                Error::Unsupported {
                    path: path.to_path_buf(),
                    message: format!(
                        "{base}. Thinpack uses Node.js strip-only TypeScript (erasable syntax only); {PREBUILD_HINT}"
                    ),
                }
            } else {
                Error::Parse {
                    path: path.to_path_buf(),
                    message,
                }
            })
        }
    }
}

/// Returns an actionable hint when a relative import from a `.ts`/`.mts`/`.cts`
/// file fails to resolve because of `NodeNext` `.js` -> `.ts` extension mapping
/// or an extensionless TypeScript specifier whose target exists on disk.
pub(crate) fn relative_import_hint(
    specifier: &str,
    from: &Path,
    is_import: bool,
    resolver: &Resolver<'_>,
) -> Option<String> {
    if !is_typescript_source(from) {
        return None;
    }
    let (raw_path, suffix) = if is_import {
        split_query_or_hash(specifier)
    } else {
        (specifier, "")
    };
    if !thinpack_resolve::is_relative_specifier(raw_path) {
        return None;
    }
    let path_spec: Cow<'_, str> = if raw_path.contains('\\') {
        Cow::Owned(raw_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(raw_path)
    };
    let base = from.parent().unwrap_or_else(|| Path::new("/"));

    if let Some((ts_ext, ts_specifier)) = mapped_ts_specifier(&path_spec) {
        let candidate = thinpack_resolve::normalize(&base.join(&ts_specifier));
        if is_strip_ts_file(&candidate, resolver) {
            let example = example_statement(&ts_specifier, suffix, is_import);
            return Some(format!(
                "Found {} on disk: Node.js strip-only TypeScript requires the on-disk `{ts_ext}` extension — use `{example}`, or {PREBUILD_HINT}",
                candidate.display()
            ));
        }
        return None;
    }

    let dir_only = matches!(path_spec.as_ref(), "." | "..") || path_spec.ends_with('/');
    if !dir_only && has_module_extension(&path_spec) {
        return None;
    }

    let (ts_ext, ts_specifier, candidate) =
        find_extensionless_ts_candidate(&path_spec, base, dir_only, resolver)?;
    let example = example_statement(&ts_specifier, suffix, is_import);
    Some(format!(
        "Found {} on disk: Node.js strip-only TypeScript does not resolve extensionless imports — use the explicit `{ts_ext}` extension (`{example}`), or {PREBUILD_HINT}",
        candidate.display()
    ))
}

fn split_query_or_hash(specifier: &str) -> (&str, &str) {
    specifier
        .find(['?', '#'])
        .map_or((specifier, ""), |index| specifier.split_at(index))
}

fn mapped_ts_specifier(specifier: &str) -> Option<(&'static str, String)> {
    for (js_ext, ts_ext) in [(".js", ".ts"), (".mjs", ".mts"), (".cjs", ".cts")] {
        if let Some(stem) = specifier.strip_suffix(js_ext) {
            return Some((ts_ext, format!("{stem}{ts_ext}")));
        }
    }
    None
}

fn has_module_extension(specifier: &str) -> bool {
    matches!(
        Path::new(specifier)
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "json" | "node")
    )
}

fn find_extensionless_ts_candidate(
    specifier: &str,
    base: &Path,
    dir_only: bool,
    resolver: &Resolver<'_>,
) -> Option<(&'static str, String, PathBuf)> {
    const EXTENSIONS: [&str; 3] = [".ts", ".mts", ".cts"];

    if !dir_only {
        for ext in EXTENSIONS {
            let ts_specifier = format!("{specifier}{ext}");
            let candidate = thinpack_resolve::normalize(&base.join(&ts_specifier));
            if is_strip_ts_file(&candidate, resolver) {
                return Some((ext, ts_specifier, candidate));
            }
        }
    }

    let base_spec = specifier.trim_end_matches('/');
    for ext in EXTENSIONS {
        let ts_specifier = format!("{base_spec}/index{ext}");
        let candidate = thinpack_resolve::normalize(&base.join(&ts_specifier));
        if is_strip_ts_file(&candidate, resolver) {
            return Some((ext, ts_specifier, candidate));
        }
    }

    None
}

fn is_strip_ts_file(path: &Path, resolver: &Resolver<'_>) -> bool {
    resolver.is_file(path) && !thinpack_resolve::is_declaration(path)
}

fn example_statement(specifier: &str, suffix: &str, is_import: bool) -> String {
    if is_import {
        format!("import '{specifier}{suffix}'")
    } else {
        format!("require('{specifier}{suffix}')")
    }
}
