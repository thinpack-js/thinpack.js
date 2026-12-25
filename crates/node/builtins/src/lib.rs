/// Defines a `pub fn init() -> Extension` returning a static builtin extension.
macro_rules! builtin_extension {
    (@startup) => {
        ::std::borrow::Cow::Borrowed(&[])
    };
    (@startup $($spec:literal => $path:tt),* $(,)?) => {{
        const STARTUP: &[::thinpack_engine::ExtensionFileSource] = &[
            $(
                ::thinpack_engine::ExtensionFileSource::new_compressed(
                    $spec,
                    ::thinpack_js::js_script!($path),
                ),
            )*
        ];
        ::std::borrow::Cow::Borrowed(STARTUP)
    }};
    (@entries [$($acc:expr,)*]) => {
        &[$($acc,)*]
    };
    (@entries [$($acc:expr,)*] $spec:literal => inline $source:literal $(, $($rest:tt)*)?) => {
        crate::builtin_extension!(
            @entries [
                $($acc,)*
                ::thinpack_engine::ExtensionFileSource::new($spec, $source),
            ]
            $($($rest)*)?
        )
    };
    (@entries [$($acc:expr,)*] $spec:literal => $path:tt $(, $($rest:tt)*)?) => {
        crate::builtin_extension!(
            @entries [
                $($acc,)*
                ::thinpack_engine::ExtensionFileSource::new_compressed(
                    $spec,
                    ::thinpack_js::js!($path),
                ),
            ]
            $($($rest)*)?
        )
    };
    (@ops) => {
        ::std::borrow::Cow::Borrowed(&[])
    };
    (@ops $ops:expr) => {
        ::std::borrow::Cow::Borrowed($ops)
    };
    (
        name: $name:literal,
        deps: [$($dep:literal),* $(,)?],
        $(ops: $ops:expr,)?
        $(startup: [$($startup_spec:literal => $startup_path:tt),* $(,)?],)?
        builtins: [$($builtins:tt)*] $(,)?
    ) => {
        #[must_use]
        pub fn init() -> ::thinpack_engine::Extension {
            const BUILTINS: &[::thinpack_engine::ExtensionFileSource] =
                crate::builtin_extension!(@entries [] $($builtins)*);

            ::thinpack_engine::Extension {
                name: $name,
                deps: &[$($dep),*],
                ops: crate::builtin_extension!(@ops $($ops)?),
                js_files: crate::builtin_extension!(@startup $($($startup_spec => $startup_path),*)?),
                lazy_loaded_js_files: ::std::borrow::Cow::Borrowed(BUILTINS),
                ..::thinpack_engine::Extension::default()
            }
        }
    };
}

pub(crate) use builtin_extension;

#[cfg(feature = "assert")]
pub mod assert;
#[cfg(feature = "async-hooks")]
pub mod async_hooks;
#[cfg(feature = "buffer")]
pub mod buffer;
#[cfg(feature = "console")]
pub mod console;
#[cfg(feature = "constants")]
pub mod constants;
#[cfg(feature = "diagnostics-channel")]
pub mod diagnostics_channel;
#[cfg(feature = "domain")]
pub mod domain;
#[cfg(feature = "encoding")]
pub mod encoding;
#[cfg(feature = "events")]
pub mod events;
#[cfg(feature = "fetch")]
pub mod fetch;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "https")]
pub mod https;
#[cfg(feature = "inspector")]
pub mod inspector;
#[cfg(feature = "module")]
pub mod module;
#[cfg(feature = "napi")]
pub mod napi;
#[cfg(feature = "path")]
pub mod path;
#[cfg(feature = "punycode")]
pub mod punycode;
#[cfg(feature = "querystring")]
pub mod querystring;
#[cfg(feature = "readline")]
pub mod readline;
#[cfg(feature = "repl")]
pub mod repl;
#[cfg(feature = "stream")]
pub mod stream;
#[cfg(feature = "string-decoder")]
pub mod string_decoder;
#[cfg(feature = "test")]
pub mod test;
#[cfg(feature = "timers")]
pub mod timers;
#[cfg(feature = "ts-strip")]
pub mod ts_strip;
#[cfg(feature = "tty")]
pub mod tty;
#[cfg(feature = "util")]
pub mod util;
#[cfg(feature = "v8")]
pub mod v8;
#[cfg(feature = "wasm")]
pub mod wasm;
#[cfg(feature = "websocket")]
pub mod websocket;
