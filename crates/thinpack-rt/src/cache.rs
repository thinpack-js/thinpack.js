use std::env;

pub(crate) fn prepare_bytecode_cache() {
    if env::var_os("THINPACK_NO_BC_CACHE").is_some()
        || env::var_os("THINPACK_BC_CACHE_DIR").is_some()
    {
        return;
    }
    let Ok(root) = thinpack_pack::cache_root() else {
        return;
    };
    let dir = root.join("bytecode");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // SAFETY: configuration runs before the event loop, engine, and worker threads start.
    unsafe { env::set_var("THINPACK_BC_CACHE_DIR", &dir) };
}
