crate::builtin_extension! {
    name: "thinpack_node_events",
    deps: ["thinpack_node_internals"],
    builtins: [
        "node:events" => "events/node-events.js",
        "node:thinpack/internal/events/symbols" => "events/events_symbols.js",
        "node:thinpack/internal/fixed_queue" => "events/fixed_queue.js",
    ],
}
