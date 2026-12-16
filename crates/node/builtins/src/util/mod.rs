crate::builtin_extension! {
    name: "thinpack_node_util",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:util" => "util/node-util.js",
        "node:thinpack/internal/util/inspect/impl" => "util/node-internal-util-inspect.js",
        "node:util/types" => inline "module.exports = require('node:thinpack/internal/util/types');\n",
        "node:thinpack/internal/mime" => "util/mime.js",
        "node:thinpack/internal/util/parse_args/parse_args" => "util/parse_args.js",
        "node:thinpack/internal/util/parse_args/utils" => "util/parse_args_utils.js",
        "node:thinpack/internal/util/throttle" => "util/throttle.js",
        "node:thinpack/internal/util/debounce" => "util/debounce.js",
        "node:thinpack/internal/util/diff" => "util/util_diff.js",
        "node:thinpack/internal/util/trace_sigint" => "util/util_trace_sigint.js",
        "node:thinpack/internal/bootstrap/realm" => "util/bootstrap_realm.js",
    ],
}
