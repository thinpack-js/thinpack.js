crate::builtin_extension! {
    name: "thinpack_node_test",
    deps: [
        "thinpack_node_internals",
        "thinpack_node_assert",
        "thinpack_node_async_hooks",
        "thinpack_node_buffer",
        "thinpack_node_events",
        "thinpack_node_fs",
        "thinpack_node_path",
        "thinpack_node_stream",
        "thinpack_node_string_decoder",
        "thinpack_node_util",
        "thinpack_node_url",
        "thinpack_node_vm",
    ],
    builtins: [
        "node:test" => "test/node-test.js",
        "node:test/reporters" => "test/node-test-reporters.js",
        "node:thinpack/internal/test_runner" => "test/node-test-runner.js",
        "node:thinpack/internal/test_mock" => "test/node-test-mock.js",
        "node:thinpack/internal/test_snapshot" => "test/node-test-snapshot.js",
    ],
}
