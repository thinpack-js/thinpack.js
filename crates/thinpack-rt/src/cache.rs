use std::env;

pub(crate) fn prepare_bytecode_cache() {
    if !matches!(thinpack_core::BACKEND, thinpack_core::Backend::QuickJs) {
        return;
    }
    // SAFETY: configuration runs before the event loop, engine, and worker threads start.
    unsafe {
        if let Some(disabled) = env::var_os("THINPACK_NO_BC_CACHE") {
            env::set_var("V82JSC_NO_BC_CACHE", disabled);
            return;
        }
        if let Some(dir) = env::var_os("THINPACK_BC_CACHE_DIR") {
            env::remove_var("V82JSC_NO_BC_CACHE");
            env::set_var("V82JSC_BC_CACHE_DIR", dir);
            return;
        }
    }
    if env::var_os("V82JSC_BC_CACHE_DIR").is_some() || env::var_os("V82JSC_NO_BC_CACHE").is_some() {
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
    unsafe { env::set_var("V82JSC_BC_CACHE_DIR", &dir) };
}
