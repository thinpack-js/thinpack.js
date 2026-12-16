crate::builtin_extension! {
    name: "thinpack_node_buffer",
    deps: ["thinpack_node_internals"],
    startup: [
        "thinpack:node/buffer" => "buffer/buffer.js",
    ],
    builtins: [
        "node:buffer" => "buffer/node-buffer.js",
        "node:thinpack/internal/buffer" => "buffer/node-internal-buffer.js",
        "node:thinpack/internal/blob" => "buffer/node-internal-blob.js",
        "node:thinpack/internal/file" => "buffer/node-internal-file.js",
        "node:thinpack/internal/binding/blob" => "buffer/binding_blob.js",
        "node:thinpack/internal/webidl" => "buffer/node-internal-webidl.js",
        "node:thinpack/internal/v8/startup_snapshot" => "buffer/startup_snapshot.js",
    ],
}
