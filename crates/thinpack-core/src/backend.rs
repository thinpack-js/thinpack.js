pub use thinpack_pack::Backend;

#[cfg(not(any(feature = "backend-quickjs", feature = "backend-jsc")))]
compile_error!("enable exactly one backend: `backend-quickjs` or `backend-jsc`");

#[cfg(all(feature = "backend-quickjs", feature = "backend-jsc"))]
compile_error!("`backend-quickjs` and `backend-jsc` are mutually exclusive");

#[cfg(all(feature = "backend-jsc", not(target_os = "macos")))]
compile_error!("the `backend-jsc` template uses the macOS system JavaScriptCore framework");

#[cfg(feature = "backend-quickjs")]
pub const BACKEND: Backend = Backend::QuickJs;

#[cfg(feature = "backend-jsc")]
pub const BACKEND: Backend = Backend::Jsc;
