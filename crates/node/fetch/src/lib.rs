//! Native Rust HTTP/HTTPS WHATWG `fetch` capability for thinpack.
//!
//! Backs `fetch`, `Headers`, `Request`, `Response`, `FormData`, and
//! `--experimental-eventsource`-gated `EventSource` with a pooled async
//! HTTP/1.1 + `tokio-rustls` client and streaming `gzip`/`deflate`/`br`
//! decompression, without requiring `node:http`, `node:net`, `node:tls`, or
//! `node:zlib`.

mod client;
mod decompress;
mod ops;
mod tls;

use std::borrow::Cow;
use std::rc::Rc;

use thinpack_engine::{Extension, ExtensionFileSource};

/// Registers the native `fetch` capability extension.
#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/fetch-globals",
        thinpack_js::js_script!("fetch_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/undici",
            thinpack_js::js!("fetch.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/event_source",
            thinpack_js::js!("event_source.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_fetch",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_buffer",
            "thinpack_node_events",
            "thinpack_node_stream",
            "thinpack_node_url",
            "thinpack_node_util",
        ],
        ops: Cow::Borrowed(ops::OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(Rc::new(ops::FetchState::default()));
        })),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
    }
}
