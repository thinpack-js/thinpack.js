use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let cmake_source = manifest_dir.join("cmake");
    let simde_source = manifest_dir.join("vendor/simde");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let build_dir = out_dir.join("wamr-build");

    // WAMR's CMake cache is sensitive to compile definition changes; rebuild it
    // from a clean directory whenever this script runs.
    if build_dir.exists() {
        fs::remove_dir_all(&build_dir).expect("remove stale WAMR CMake build directory");
    }
    fs::create_dir_all(&build_dir).expect("create WAMR CMake build directory");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_family = env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();

    let mut configure = vec![
        "-DCMAKE_BUILD_TYPE=Release".to_owned(),
        "-DCMAKE_POLICY_VERSION_MINIMUM=3.5".to_owned(),
        format!("-DFETCHCONTENT_SOURCE_DIR_SIMDE={}", simde_source.display()),
        // WAMR's hardware bound-check installs SIGSEGV/SIGBUS handlers that
        // fight Rust's stack-overflow guard and signal handling. Force the
        // software bounds-check paths instead.
        "-DWAMR_DISABLE_HW_BOUND_CHECK=1".to_owned(),
        "-DWAMR_DISABLE_STACK_HW_BOUND_CHECK=1".to_owned(),
    ];

    if let Some(platform) = wamr_platform(&target_os) {
        configure.push(format!("-DWAMR_BUILD_PLATFORM={platform}"));
    }
    if let Some(target) = wamr_target(&target_arch) {
        configure.push(format!("-DWAMR_BUILD_TARGET={target}"));
    }
    if target_os == "windows" && (target_arch == "aarch64" || target_env != "msvc") {
        // Visual Studio's ASM_MASM integration invokes x86 MASM even for
        // native ARM64 projects, and MinGW has no MASM at all. Use WAMR's
        // portable native-call bridge so the build has no assembler input.
        configure.push("-DWAMR_BUILD_INVOKE_NATIVE_GENERAL=1".to_owned());
    }
    if target_os == "windows" && target_env == "msvc" {
        // Keep WAMR's C runtime linkage aligned with Rust (crt-static uses
        // /MT; the default uses /MD).
        let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
        let runtime = if target_features
            .split(',')
            .any(|feature| feature == "crt-static")
        {
            "MultiThreaded"
        } else {
            "MultiThreadedDLL"
        };
        configure.push("-DCMAKE_POLICY_DEFAULT_CMP0091=NEW".to_owned());
        configure.push(format!("-DCMAKE_MSVC_RUNTIME_LIBRARY={runtime}"));
    }

    configure.push(cmake_source.to_string_lossy().into_owned());
    run_cmake(
        &build_dir,
        &configure.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    let jobs = env::var("CARGO_BUILD_JOBS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|jobs| *jobs > 0)
        .or_else(|| {
            std::thread::available_parallelism()
                .ok()
                .map(std::num::NonZeroUsize::get)
        })
        .unwrap_or(1);
    run_cmake(
        &build_dir,
        &[
            "--build",
            ".",
            "--config",
            "Release",
            "--parallel",
            &jobs.to_string(),
        ],
    );

    println!("cargo:rustc-link-search=native={}", build_dir.display());
    println!(
        "cargo:rustc-link-search=native={}",
        build_dir.join("Release").display()
    );
    println!("cargo:rustc-link-lib=static=vmlib");
    if target_family == "unix" {
        println!("cargo:rustc-link-lib=m");
    }
    if target_os == "windows" {
        // win_socket.c / win_thread.c pull in winsock. The #pragma comment(lib)
        // in the objects covers MSVC link.exe; be explicit for lld-link.
        println!("cargo:rustc-link-lib=ws2_32");
    }
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("vendor/wamr").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("cmake").display()
    );
    println!("cargo:rerun-if-changed={}", simde_source.display());
}

fn wamr_platform(target_os: &str) -> Option<&'static str> {
    match target_os {
        "linux" => Some("linux"),
        "macos" | "ios" => Some("darwin"),
        "windows" => Some("windows"),
        "android" => Some("android"),
        "freebsd" => Some("freebsd"),
        _ => None,
    }
}

fn wamr_target(target_arch: &str) -> Option<&'static str> {
    match target_arch {
        "x86_64" => Some("X86_64"),
        "x86" => Some("X86_32"),
        "aarch64" => Some("AARCH64"),
        "arm" => Some("ARM"),
        "riscv64" => Some("RISCV64"),
        _ => None,
    }
}

fn run_cmake(cwd: &Path, args: &[&str]) {
    let status = Command::new("cmake")
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("cmake is required to build vendored WAMR");
    assert!(status.success(), "cmake {args:?} failed ({status})");
}
