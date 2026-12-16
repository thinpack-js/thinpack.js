fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let link_kit = std::env::var_os("CARGO_FEATURE_LINK_KIT").is_some();
    if !link_kit && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        // Native addons resolve Node-API entry points from the host executable's
        // dynamic symbol table when dlopen loads them. The link kit supplies the
        // same flag in its final link arguments.
        println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--export-dynamic-symbol=napi_*");
    }
}
