use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

const BUILTINS: &[ExtensionFileSource] = &[
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/index",
        thinpack_js::js!("minimatch.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/ast",
        thinpack_js::js!("minimatch_ast.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/brace-expressions",
        thinpack_js::js!("minimatch_brace_expressions.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/escape",
        thinpack_js::js!("minimatch_escape.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/unescape",
        thinpack_js::js!("minimatch_unescape.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/minimatch/assert-valid-pattern",
        thinpack_js::js!("minimatch_assert_valid_pattern.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/brace-expansion",
        thinpack_js::js!("brace_expansion.js"),
    ),
    ExtensionFileSource::new_compressed(
        "node:thinpack/internal/deps/balanced-match",
        thinpack_js::js!("balanced_match.js"),
    ),
];

#[must_use]
pub fn init() -> Extension {
    Extension {
        name: "thinpack_glob",
        deps: &["thinpack_node_internals"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
