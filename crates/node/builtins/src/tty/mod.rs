crate::builtin_extension! {
    name: "thinpack_node_tty",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:tty" => "tty/tty.js",
    ],
}
