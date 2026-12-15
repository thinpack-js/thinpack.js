pub use thinpack_pack::Backend;

#[cfg(feature = "backend-jsc")]
compile_error!(
    "the `backend-jsc` feature was removed; the native engine backend is rquickjs (`backend-quickjs`)"
);

pub const BACKEND: Backend = Backend::QuickJs;
