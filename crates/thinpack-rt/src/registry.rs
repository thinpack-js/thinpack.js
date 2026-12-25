use thinpack_core::IsolateInputs;
use thinpack_engine::Extension;

#[allow(unused_macros, reason = "a minimal template can omit every builtin")]
macro_rules! register {
    (push $krate:path, $extensions:ident, $isolate:ident) => {{
        use $krate as builtin;
        let _ = $isolate;
        $extensions.push(builtin::init());
    }};
    (extend $krate:path, $extensions:ident, $isolate:ident) => {{
        use $krate as builtin;
        $extensions.extend(builtin::init($isolate));
    }};
}

#[cfg(not(feature = "link-kit"))]
macro_rules! registrations {
    ($($(#[$cfg:meta])* $symbol:ident: $name:expr => $action:ident $krate:path,)*) => {
        #[allow(clippy::vec_init_then_push, reason = "registration follows Cargo features")]
        #[allow(
            unused_variables,
            unused_mut,
            clippy::missing_const_for_fn,
            reason = "a template can omit every builtin or every per-isolate builtin"
        )]
        pub(crate) fn extensions(isolate: &IsolateInputs) -> Vec<Extension> {
            let mut extensions = Vec::new();
            $($(#[$cfg])* register!($action $krate, extensions, isolate);)*
            extensions
        }

        pub(crate) fn enabled() -> Vec<&'static str> {
            const NAMES: &[Option<&str>] = &[$($(#[$cfg])* $name,)*];
            NAMES.iter().flatten().copied().collect()
        }
    };
}

#[cfg(feature = "link-kit")]
macro_rules! registrations {
    ($($(#[$cfg:meta])* $symbol:ident: $name:expr => $action:ident $krate:path,)*) => {
        $(
            $(#[$cfg])*
            #[unsafe(no_mangle)]
            static $symbol: Registration = Registration {
                name: $name,
                init: |extensions, isolate| {
                    register!($action $krate, extensions, isolate);
                },
            };
        )*
    };
}

include!("registry_entries.rs");

#[cfg(feature = "link-kit")]
struct Registration {
    name: Option<&'static str>,
    init: fn(&mut Vec<Extension>, &IsolateInputs),
}

/// The selection object supplies a count followed by that many descriptor addresses.
/// The descriptors themselves are Rust statics, opaque to the selection writer.
#[cfg(feature = "link-kit")]
#[repr(C)]
struct Selection {
    count: usize,
    entries: [*const std::ffi::c_void; 0],
}

#[cfg(feature = "link-kit")]
unsafe extern "C" {
    static THINPACK_LINK_REGISTRY: Selection;
}

#[cfg(feature = "link-kit")]
fn registrations() -> &'static [&'static Registration] {
    // SAFETY: the selection writer allocates an aligned count and an inline array
    // of that length. The linker resolves each slot to a static descriptor above.
    unsafe {
        let selection = &raw const THINPACK_LINK_REGISTRY;
        let entries = (&raw const (*selection).entries).cast();
        std::slice::from_raw_parts(entries, (*selection).count)
    }
}

#[cfg(feature = "link-kit")]
pub(crate) fn enabled() -> Vec<&'static str> {
    registrations()
        .iter()
        .filter_map(|entry| entry.name)
        .collect()
}

#[cfg(feature = "link-kit")]
pub(crate) fn extensions(isolate: &IsolateInputs) -> Vec<Extension> {
    let mut extensions = Vec::new();
    for entry in registrations() {
        (entry.init)(&mut extensions, isolate);
    }
    extensions
}

#[cfg(feature = "link-kit")]
pub(crate) fn selected(name: &str) -> bool {
    registrations().iter().any(|entry| entry.name == Some(name))
}

#[cfg(feature = "link-kit")]
pub(crate) fn needs_io() -> bool {
    registrations().iter().any(|entry| {
        matches!(
            entry.name,
            Some("net" | "dgram" | "dns" | "fetch" | "tls" | "http2" | "child_process" | "cluster")
        )
    })
}

#[cfg(not(feature = "link-kit"))]
pub(crate) const fn needs_io() -> bool {
    cfg!(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
        feature = "node-fetch",
        feature = "node-tls",
        feature = "node-http2",
        feature = "node-child-process",
        feature = "node-cluster",
    ))
}

#[cfg(all(
    not(feature = "link-kit"),
    any(feature = "node-module", feature = "node-worker-threads")
))]
pub(crate) const fn selected(_name: &str) -> bool {
    // Ordinary templates guard the call sites with the corresponding Cargo feature.
    true
}
