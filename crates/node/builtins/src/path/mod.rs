crate::builtin_extension! {
    name: "thinpack_node_path",
    deps: ["thinpack_node_internals", "thinpack_glob"],
    builtins: [
        "node:path" => "path/node-path.js",
        "node:path/posix" => inline "module.exports = require('node:path').posix;\n",
        "node:path/win32" => inline "module.exports = require('node:path').win32;\n",
        "node:thinpack/internal/path/glob" => "path/glob_pattern.js",
    ],
}
