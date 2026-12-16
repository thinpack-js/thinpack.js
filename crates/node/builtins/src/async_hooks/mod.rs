crate::builtin_extension! {
    name: "thinpack_node_async_hooks",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:async_hooks" => "async_hooks/async_hooks.js",
    ],
}
