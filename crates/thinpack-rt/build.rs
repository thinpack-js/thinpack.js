use std::fs;
use std::path::PathBuf;

fn napi_symbols() -> Vec<String> {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../thinpack-engine-rquickjs/napi-symbols.txt");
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
    let symbols = napi_symbols();
    match target_os.as_deref() {
        Ok("linux") if !link_kit => {
            // Native addons resolve Node-API entry points from the host executable's
            // dynamic symbol table when dlopen loads them. The link kit supplies the
            // same flags in its final link arguments.
            for symbol in &symbols {
                println!(
                    "cargo:rustc-link-arg-bin=thinpack-rt=-Wl,--export-dynamic-symbol={symbol}"
                );
            }
        }
        Ok("macos") if !link_kit => {
            // ld64 hides global symbols that are not explicitly exported. The link
            // kit driver injects the same list into its link.args.
            for symbol in &symbols {
                println!("cargo:rustc-link-arg-bin=thinpack-rt=-Wl,-exported_symbol,_{symbol}");
            }
        }
        Ok("windows") => {
            // COFF has no export-by-default dynamic symbol table. The link kit
            // capture scripts retain these /export options in link.args.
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
