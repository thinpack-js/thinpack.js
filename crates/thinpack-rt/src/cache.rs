use std::env;

pub(crate) fn prepare_bytecode_cache() {
    if env::var_os("THINPACK_NO_BC_CACHE").is_some()
        || env::var_os("THINPACK_BC_CACHE_DIR").is_some()
    {
        return;
    }
    let Ok(root) = thinpack_secure_fs::cache_root() else {
        return;
    };
    thinpack_core::set_bytecode_cache_dir(Some(root.join("bytecode")));
}
