crate::builtin_extension! {
    name: "thinpack_node_timers",
    deps: ["thinpack_io"],
    startup: [
        "thinpack:node/timers" => "timers/timers.js",
    ],
    builtins: [
        "node:timers" => inline "const timers = globalThis.__thinpack_timers;\n\
             module.exports = {\n\
             \x20 setTimeout: timers.setTimeout,\n\
             \x20 clearTimeout: timers.clearTimeout,\n\
             \x20 setInterval: timers.setInterval,\n\
             \x20 clearInterval: timers.clearInterval,\n\
             \x20 setImmediate: timers.setImmediate,\n\
             \x20 clearImmediate: timers.clearImmediate,\n\
             };\n",
        "node:timers/promises" => "timers/promises.js",
        "node:thinpack/internal/timers" => "timers/internal_timers.js",
        "node:thinpack/internal/binding/timers" => "timers/binding_timers.js",
        "node:thinpack/internal/watchdog" => "timers/watchdog.js",
    ],
}
