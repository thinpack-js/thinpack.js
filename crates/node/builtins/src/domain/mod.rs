crate::builtin_extension! {
    name: "thinpack_node_domain",
    deps: ["thinpack_node_internals", "thinpack_node_events"],
    builtins: [
        "node:domain" => "domain/domain.js",
    ],
}
