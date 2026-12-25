use std::fs;
use std::path::PathBuf;

fn napi_symbols() -> Vec<String> {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../thinpack-napi/napi-symbols.txt");
    println!("cargo:rerun-if-changed={}", path.display());
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS");
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV");
    let link_kit = std::env::var_os("CARGO_FEATURE_LINK_KIT").is_some();
    let napi = std::env::var_os("CARGO_FEATURE_NODE_NAPI").is_some();
    if napi {
        let symbols = napi_symbols();
        match target_os.as_deref() {
            Ok("linux") if !link_kit && target_env.as_deref() != Ok("musl") => {
                // Native addons resolve Node-API entry points from the host executable's
                // dynamic symbol table when dlopen loads them. Static musl binaries have no
                // dynamic symbol table and musl's GNU ld 2.33.1 does not support
                // `--export-dynamic-symbol=`. Link-kit packs supply the same flags at pack
                // time only when `napi` is selected.
                for symbol in &symbols {
                    println!(
                        "cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--export-dynamic-symbol={symbol}"
                    );
                }
            }
            Ok("macos") if !link_kit => {
                // ld64 hides global symbols that are not explicitly exported. Link-kit
                // packs supply the same list at pack time only when `napi` is selected.
                for symbol in &symbols {
                    println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,-exported_symbol,_{symbol}");
                }
            }
            Ok("windows") => {
                // COFF has no export-by-default dynamic symbol table. During Windows
                // link-kit capture, the capture driver strips these /export options from
                // kit/link.args and thinpack-link emits them at pack time only when
                // `napi` is selected.
                for symbol in &symbols {
                    if target_env.as_deref() == Ok("msvc") {
                        println!("cargo:rustc-link-arg-bin=thinpack-rt=/export:{symbol}");
                    } else {
                        println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,/export:{symbol}");
                    }
                }
            }
            _ => {}
        }
    }
    if target_os.as_deref() == Ok("windows") {
        // Linux and macOS give the main thread an 8 MiB stack; Windows PE
        // executables default to 1 MiB. Nested module loading and QuickJS frames
        // need the same headroom there as on the other platforms.
        if target_env.as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bin=thinpack-rt=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--stack,8388608");
        }
    }
}
