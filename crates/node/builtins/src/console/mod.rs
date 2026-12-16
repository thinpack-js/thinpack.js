crate::builtin_extension! {
    name: "thinpack_node_console",
    deps: ["thinpack_io"],
    startup: [
        "thinpack:node/console" => "console/console.js",
    ],
    builtins: [
        "node:console" => inline "module.exports = globalThis.console;\nmodule.exports.Console = globalThis.console.Console;\n",
    ],
}
