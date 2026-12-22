//! Type stripping for packed TypeScript.
//!
//! Node runs `.ts`/`.mts`/`.cts` through SWC's strip-only pass (the engine behind
//! `amaro`), which erases type syntax in place instead of regenerating the source.
//! Packing uses the same pass, so the payload carries JavaScript that keeps its
//! line breaks and therefore its `Function#toString` output.

use std::path::Path;

use thinpack_ts_strip::ErrorKind;

use crate::Error;

/// Strips the types from a TypeScript module for the packed payload.
///
/// Node's rules apply: only erasable syntax is accepted, so the transform-only
/// constructs are rejected here rather than becoming broken JavaScript in the
/// payload. `.tsx` is not supported at all, and TypeScript under `node_modules` is
/// refused the way Node refuses it.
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
                message: "TypeScript JSX (.tsx) is not supported; compile it to JavaScript before packing"
                    .to_owned(),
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
                Error::Unsupported {
                    path: path.to_path_buf(),
                    message,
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
