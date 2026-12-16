crate::builtin_extension! {
    name: "thinpack_node_test",
    deps: ["thinpack_node_async_hooks", "thinpack_node_internals"],
    builtins: [
        "node:test" => "test/node-test.js",
        "node:thinpack/internal/test_runner" => "test/node-test-runner.js",
    ],
}
