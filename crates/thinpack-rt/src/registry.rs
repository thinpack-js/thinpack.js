use deno_core::Extension;
use thinpack_core::IsolateInputs;

macro_rules! register {
    (push $krate:ident, $extensions:ident, $isolate:ident) => {
        let _ = $isolate;
        $extensions.push($krate::init());
    };
    (extend $krate:ident, $extensions:ident, $isolate:ident) => {
        $extensions.extend($krate::init($isolate));
    };
}

#[cfg(not(feature = "link-kit"))]
macro_rules! registrations {
    ($($(#[$cfg:meta])* $symbol:ident: $name:expr => $action:ident $krate:ident,)*) => {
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
    ($($(#[$cfg:meta])* $symbol:ident: $name:expr => $action:ident $krate:ident,)*) => {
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

/// The selection object supplies a count and a pointer to an array of descriptor addresses.
/// The descriptors themselves are Rust statics, opaque to the selection writer.
#[cfg(feature = "link-kit")]
#[repr(C)]
struct Selection {
    count: usize,
    entries: *const std::ffi::c_void,
}

#[cfg(feature = "link-kit")]
unsafe extern "C" {
    static THINPACK_LINK_REGISTRY: Selection;
}

#[cfg(feature = "link-kit")]
fn registrations() -> &'static [&'static Registration] {
    // SAFETY: the selection writer emits an aligned array with one relocation per
    // descriptor and a header containing its address and length. LLD resolves the
    // relocations to the static descriptors above. Both live for the entire process.
    unsafe {
        let selection = &THINPACK_LINK_REGISTRY;
        std::slice::from_raw_parts(selection.entries.cast(), selection.count)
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

#[cfg(all(
    not(feature = "link-kit"),
    any(
        feature = "node-module",
        feature = "node-sea",
        feature = "node-worker-threads"
    )
))]
pub(crate) const fn selected(_name: &str) -> bool {
    // Ordinary templates guard the call sites with the corresponding Cargo feature.
    true
}
