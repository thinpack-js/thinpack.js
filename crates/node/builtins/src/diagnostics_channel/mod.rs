crate::builtin_extension! {
    name: "thinpack_node_diagnostics_channel",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:diagnostics_channel" => "diagnostics_channel/node-diagnostics-channel.js",
        "node:thinpack/internal/binding/diagnostics_channel" => "diagnostics_channel/binding_diagnostics_channel.js",
    ],
}
