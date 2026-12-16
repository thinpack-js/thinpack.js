crate::builtin_extension! {
    name: "thinpack_node_constants",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:constants" => "constants/constants.js",
    ],
}
