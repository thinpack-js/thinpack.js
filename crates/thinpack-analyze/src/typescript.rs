//! Type stripping and diagnostics for packed TypeScript and JSX.
//!
//! Packing runs `.ts`/`.mts`/`.cts` through the OXC-based strip-only pass
//! (matching Node.js / `amaro` strip-only semantics), which erases type syntax
//! in place instead of regenerating the source. The payload carries JavaScript
//! that preserves line breaks and therefore its `Function#toString` output.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::Path;

use thinpack_resolve::Resolver;
use thinpack_ts_strip::{ErrorKind, StripOptions};

use crate::Error;

const PREBUILD_HINT: &str =
    "pre-compile with `tsc`, `esbuild`, or `tsdown` and pack the emitted JavaScript entry";

fn ext(path: &Path) -> Option<&str> {
    path.extension().and_then(OsStr::to_str)
}

/// Whether `path` is a JSX source file (`.jsx`) that must be compiled before
/// packing.
pub(crate) fn is_jsx(path: &Path) -> bool {
    ext(path) == Some("jsx")
}

/// Strips the types from a TypeScript module for the packed payload.
///
/// Node's rules apply: only erasable syntax is accepted, so transform-only
/// constructs are rejected here rather than becoming broken JavaScript in the
/// payload. `.tsx` and `.jsx` are not supported, and TypeScript under
/// `node_modules` is refused the way Node refuses it.
pub(crate) fn strip(path: &Path, source: String) -> Result<String, Error> {
    let unsupported = |message: String| Error::Unsupported {
        path: path.to_path_buf(),
        message,
    };
    let extension = ext(path);
    if matches!(extension, Some("ts" | "mts" | "cts" | "tsx"))
        && thinpack_resolve::is_under_node_modules(path)
    {
        return Err(unsupported(
            "TypeScript under node_modules is not type-stripped (ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING); ship the dependency as JavaScript".to_owned(),
        ));
    }
    match extension {
        Some("ts" | "mts" | "cts") => {}
        Some("tsx") => {
            return Err(unsupported(format!(
                "TypeScript JSX (.tsx) is not supported in Node.js strip-only mode; {PREBUILD_HINT}"
            )));
        }
        Some("jsx") => {
            return Err(unsupported(format!(
                "JSX (.jsx) is not supported directly; {PREBUILD_HINT}"
            )));
        }
        _ => return Ok(source),
    }

    let filename = path.display().to_string();
    let options = StripOptions {
        erase_type_only_imports_from: Some(&thinpack_caps::is_node_builtin),
    };
    thinpack_ts_strip::strip_with_options(source, Some(&filename), &options).map_err(|error| {
        let message = error.message().to_owned();
        if error.kind() == ErrorKind::UnsupportedSyntax {
            let base = message.trim_end_matches('.');
            unsupported(format!(
                "{base}. Thinpack uses Node.js strip-only TypeScript (erasable syntax only); {PREBUILD_HINT}"
            ))
        } else {
            Error::Parse {
                path: path.to_path_buf(),
                message,
            }
        }
    })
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
    if !matches!(ext(from), Some("ts" | "mts" | "cts")) {
        return None;
    }
    let (raw_path, suffix) = if is_import {
        specifier
            .find(['?', '#'])
            .map_or((specifier, ""), |i| specifier.split_at(i))
    } else {
        (specifier, "")
    };
    if !thinpack_resolve::is_relative_specifier(raw_path) {
        return None;
    }
    let path_spec = if raw_path.contains('\\') {
        Cow::Owned(raw_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(raw_path)
    };
    let base = from.parent().unwrap_or_else(|| Path::new("/"));
    let probe = |spec: &str| {
        let candidate = thinpack_resolve::normalize(&base.join(spec));
        (resolver.is_file(&candidate) && !thinpack_resolve::is_declaration(&candidate))
            .then_some(candidate)
    };
    let example = |spec: &str| {
        if is_import {
            format!("import '{spec}{suffix}'")
        } else {
            format!("require('{spec}{suffix}')")
        }
    };

    for (js_ext, ts_ext) in [(".js", ".ts"), (".mjs", ".mts"), (".cjs", ".cts")] {
        if let Some(stem) = path_spec.strip_suffix(js_ext) {
            let ts_spec = format!("{stem}{ts_ext}");
            let candidate = probe(&ts_spec)?;
            return Some(format!(
                "Found {} on disk: Node.js strip-only TypeScript requires the on-disk `{ts_ext}` extension — use `{}`, or {PREBUILD_HINT}",
                candidate.display(),
                example(&ts_spec),
            ));
        }
    }

    let dir_only = matches!(path_spec.as_ref(), "." | "..") || path_spec.ends_with('/');
    if !dir_only
        && matches!(
            ext(Path::new(path_spec.as_ref())),
            Some("js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "json" | "node")
        )
    {
        return None;
    }

    let base_spec = path_spec.trim_end_matches('/');
    let prefixes: &[&str] = if dir_only {
        &["/index"]
    } else {
        &["", "/index"]
    };
    for mid in prefixes {
        for ts_ext in [".ts", ".mts", ".cts"] {
            let ts_spec = format!("{base_spec}{mid}{ts_ext}");
            if let Some(candidate) = probe(&ts_spec) {
                return Some(format!(
                    "Found {} on disk: Node.js strip-only TypeScript does not resolve extensionless imports — use the explicit `{ts_ext}` extension (`{}`), or {PREBUILD_HINT}",
                    candidate.display(),
                    example(&ts_spec),
                ));
            }
        }
    }
    None
}
