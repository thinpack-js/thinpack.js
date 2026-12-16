crate::builtin_extension! {
    name: "thinpack_node_string_decoder",
    deps: ["thinpack_node_buffer"],
    builtins: [
        "node:string_decoder" => "string_decoder/node-string-decoder.js",
        "node:thinpack/internal/binding/string_decoder" => "string_decoder/binding_string_decoder.js",
    ],
}
