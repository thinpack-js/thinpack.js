crate::builtin_extension! {
    name: "thinpack_node_assert",
    deps: ["thinpack_node_internals", "thinpack_node_util"],
    builtins: [
        "node:assert" => "assert/node-assert.js",
        "node:assert/strict" => "assert/node-assert-strict.js",
        "node:thinpack/internal/assert/assertion_error" => "assert/node-internal-assertion-error.js",
        "node:thinpack/internal/assert/utils" => "assert/node-internal-assert-utils.js",
        "node:thinpack/internal/errors/error_source" => "assert/error_source.js",
    ],
}
