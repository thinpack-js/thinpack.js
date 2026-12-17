fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS");
    let link_kit = std::env::var_os("CARGO_FEATURE_LINK_KIT").is_some();
    if !link_kit && target_os.as_deref() == Ok("linux") {
        // Native addons resolve Node-API entry points from the host executable's
        // dynamic symbol table when dlopen loads them. The link kit supplies the
        // same flag in its final link arguments.
        println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--export-dynamic-symbol=napi_*");
    }
    if target_os.as_deref() == Ok("windows") {
        // Linux and macOS give the main thread an 8 MiB stack; Windows PE
        // executables default to 1 MiB. Nested module loading and QuickJS frames
        // need the same headroom there as on the other platforms.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bin=thinpack-rt=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--stack,8388608");
        }
    }
}
