use std::fs::{self, File};
use std::io::Write as _;
use std::path::PathBuf;

use thinpack_pack::Backend;

use crate::build;

use super::elf::{
    glibc_requirement_from_bytes, parse_glibc_requirement, parse_version, version_text,
};
use super::{Config, HashingWriter, archive, distribution_files, kit_archive, release_metadata};

#[test]
fn windows_archive_keeps_the_published_asset_label() {
    let config = Config {
        backend: Backend::QuickJs,
        target: "x86_64-pc-windows-gnullvm".to_owned(),
        out: PathBuf::new(),
        skip_verify: false,
    };
    assert_eq!(
        config.stem(),
        concat!(
            "thinpack-",
            env!("CARGO_PKG_VERSION"),
            "-x86_64-pc-windows-msvc"
        ),
    );
    assert_eq!(
        config.kit_stem(),
        concat!(
            "thinpack-link-kit-",
            env!("CARGO_PKG_VERSION"),
            "-x86_64-pc-windows-gnullvm"
        ),
    );
    assert_eq!(config.file_name("thinpack", true), "thinpack.exe");
}

#[test]
fn standalone_kit_archive_contains_only_link_kit_and_records_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path().join("stage");
    let out = dir.path().join("out");
    fs::create_dir_all(stage.join("link-kit/inputs")).unwrap();
    fs::create_dir_all(stage.join("host/bin")).unwrap();
    fs::write(stage.join("LICENSE"), "MIT").unwrap();
    fs::write(stage.join("README.md"), "# thinpack").unwrap();
    fs::write(stage.join("thinpack"), "cli-binary").unwrap();
    fs::write(stage.join("host/bin/lld"), "host-lld").unwrap();
    fs::write(stage.join("link-kit/kit.json"), "{}").unwrap();
    fs::write(stage.join("link-kit/link.args"), "-pie\n").unwrap();
    fs::write(stage.join("link-kit/inputs/a.o"), "obj").unwrap();

    let config = Config {
        backend: Backend::QuickJs,
        target: "aarch64-apple-darwin".to_owned(),
        out: out.clone(),
        skip_verify: true,
    };
    let files = distribution_files(&stage).unwrap();
    let full = archive(&config, &stage, &files).unwrap();
    let kit = kit_archive(&config, &stage, &files).unwrap();
    let metadata_path = release_metadata(&config, &full.path, &kit.path, None).unwrap();

    let kit_name = format!(
        "thinpack-link-kit-{}-aarch64-apple-darwin.tar.gz",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        kit.path.file_name().and_then(|name| name.to_str()),
        Some(kit_name.as_str())
    );
    assert_eq!(kit.sha256, build::sha256_file(&kit.path).unwrap());
    assert_eq!(
        fs::read_to_string(out.join(format!("{kit_name}.sha256"))).unwrap(),
        format!("{}  {kit_name}\n", kit.sha256)
    );

    let reader = flate2::read::GzDecoder::new(File::open(&kit.path).unwrap());
    let mut tar = tar::Archive::new(reader);
    let entries: Vec<String> = tar
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            assert_eq!(entry.header().mode().unwrap(), 0o644);
            entry.path().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec![
            "link-kit/inputs/a.o",
            "link-kit/kit.json",
            "link-kit/link.args",
        ]
    );

    let metadata: toml::Value =
        toml::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    let assets = metadata["asset"].as_array().unwrap();
    assert_eq!(assets.len(), 1);
    assert_eq!(
        assets[0]["archive"].as_str(),
        full.path.file_name().and_then(|name| name.to_str())
    );
    assert_eq!(assets[0]["link_kit"].as_str(), Some(kit_name.as_str()));
    assert_eq!(assets[0]["target"].as_str(), Some("aarch64-apple-darwin"));
    assert_eq!(assets[0]["backend"].as_str(), Some("quickjs"));
}

#[test]
fn ignores_libstdcxx_and_unnumbered_versions() {
    assert_eq!(parse_glibc_requirement("GLIBC_2.38"), Some((2, 38, 0)));
    assert_eq!(parse_glibc_requirement("GLIBC_2.2.5"), Some((2, 2, 5)));
    assert_eq!(parse_glibc_requirement("GLIBC_PRIVATE"), None);
    assert_eq!(parse_glibc_requirement("GLIBCXX_3.4.30"), None);
    assert_eq!(parse_glibc_requirement("GCC_3.0"), None);
}

#[test]
fn compares_glibc_versions_by_component() {
    assert_eq!(parse_version("2.2.5"), Some((2, 2, 5)));
    assert!(parse_version("2.40").unwrap() > parse_version("2.9").unwrap());
    assert_eq!(version_text((2, 2, 5)), "2.2.5");
    assert_eq!(version_text((2, 38, 0)), "2.38");
    assert_eq!(parse_version("2"), None);
}

#[test]
fn rejects_non_elf_bytes_when_measuring_glibc() {
    assert!(glibc_requirement_from_bytes(b"not an ELF binary").is_err());
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn reads_glibc_requirement_directly_from_elf_verneed() {
    let exe = std::env::current_exe().expect("locate test binary");
    let version = super::elf::glibc_requirement(&exe)
        .expect("parse ELF .gnu.version_r")
        .expect("linux-gnu binary requires glibc");
    assert!(version >= (2, 2, 5), "unexpected glibc version {version:?}");
}

#[test]
fn hashing_writer_matches_streaming_sha256_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.bin");
    let payload = b"thinpack release archive payload ".repeat(4096);
    let mut writer = HashingWriter::new(File::create(&path).unwrap());
    writer.write_all(&payload).unwrap();
    writer.flush().unwrap();
    let (written, digest) = writer.finish();

    assert_eq!(written, payload.len() as u64);
    assert_eq!(digest, build::sha256_file(&path).unwrap());
}

#[test]
fn distribution_files_lists_sorted_regular_files_and_rejects_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path();
    fs::create_dir_all(stage.join("link-kit/lib")).unwrap();
    fs::create_dir_all(stage.join("host/bin")).unwrap();
    fs::write(stage.join("link-kit/kit.json"), "{}").unwrap();
    fs::write(stage.join("link-kit/lib/a.a"), "lib").unwrap();
    fs::write(stage.join("host/bin/lld"), "bin").unwrap();

    assert_eq!(
        distribution_files(stage).unwrap(),
        vec![
            PathBuf::from("host/bin/lld"),
            PathBuf::from("link-kit/kit.json"),
            PathBuf::from("link-kit/lib/a.a"),
        ]
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            stage.join("link-kit/kit.json"),
            stage.join("link-kit/extra-link"),
        )
        .unwrap();
        let error = distribution_files(stage)
            .expect_err("symlinks in the distribution must fail")
            .to_string();
        assert!(error.contains("unexpected distribution entry"), "{error}");
    }
}

mod kit_plan {
    use std::fs;
    use std::path::PathBuf;

    use sha2::{Digest as _, Sha256};
    use thinpack_link::Target;
    use thinpack_pack::Backend;

    use crate::build;

    use super::super::kit::{
        HostContext, KitBuildPlan, has_defined_symbol, read_toolchain_channel, verify_kit_checksums,
    };

    fn unix_host() -> HostContext {
        HostContext {
            repo_root: PathBuf::from("/repo"),
            target_root: PathBuf::from("/work/target"),
            xtask: PathBuf::from("/work/target/release/xtask"),
            scratch: PathBuf::from("/dist/stage/.build.1-0"),
            toolchain_channel: "1.99.1".to_owned(),
            python: "python3".to_owned(),
            existing_cflags: None,
            existing_cxxflags: None,
            sysroot: Some(PathBuf::from("/rust/sysroot")),
            sdkroot: Some(PathBuf::from("/sdk/MacOSX.sdk")),
            target_libdir: None,
            winpthreads: None,
        }
    }

    fn windows_host() -> HostContext {
        HostContext {
            repo_root: PathBuf::from(r"C:\repo"),
            target_root: PathBuf::from(r"C:\work\target"),
            xtask: PathBuf::from(r"C:\work\target\x86_64-pc-windows-gnullvm\release\xtask.exe"),
            scratch: PathBuf::from(r"C:\dist\stage\.build.1-0"),
            toolchain_channel: "1.99.1".to_owned(),
            python: "python.exe".to_owned(),
            existing_cflags: None,
            existing_cxxflags: None,
            sysroot: None,
            sdkroot: None,
            target_libdir: Some(PathBuf::from(
                r"C:\rust\lib\rustlib\x86_64-pc-windows-gnullvm\lib",
            )),
            winpthreads: Some(PathBuf::from(
                r"C:\llvm-mingw\x86_64-w64-mingw32\lib\libwinpthread.a",
            )),
        }
    }

    #[test]
    fn linux_x64_gnu_plan_matches_release_contract() {
        let host = unix_host();
        let target = Target::parse("x86_64-unknown-linux-gnu").unwrap();
        let plan = KitBuildPlan::for_target(target, Backend::QuickJs, &host).unwrap();
        let expected_driver = host.repo_root.join("scripts/link-kit").join("link.py");

        assert_eq!(plan.rustup_toolchain, "1.99.1");
        assert_eq!(
            plan.cargo_target_dir,
            Some(host.target_root.join("link-kit"))
        );
        assert_eq!(plan.cargo_extra_args, Vec::<String>::new());
        assert_eq!(plan.capture_driver, expected_driver);
        assert!(plan.windows_package.is_none());
        assert_eq!(
            plan.env.get("RUSTFLAGS").map(String::as_str),
            Some(
                "-C force-unwind-tables=no -C llvm-args=-inline-threshold=12 -C llvm-args=-inlinehint-threshold=12"
            )
        );
        assert!(!plan.env.contains_key("CARGO_PROFILE_RELEASE_LTO"));
        assert_eq!(
            plan.env.get("CFLAGS").map(String::as_str),
            Some(
                "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fmerge-all-constants -fno-ident"
            )
        );
        assert_eq!(
            plan.env.get("CXXFLAGS").map(String::as_str),
            Some(
                "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fno-exceptions -fmerge-all-constants -fno-ident"
            )
        );
        assert_eq!(
            plan.env
                .get("CFLAGS_x86_64_unknown_linux_gnu")
                .map(String::as_str),
            Some("")
        );
        assert_eq!(
            plan.env.get("THINPACK_KIT_CAPTURE").map(String::as_str),
            Some(expected_driver.to_string_lossy().as_ref())
        );
        assert_eq!(
            plan.env.get("THINPACK_KIT_SYSROOT").map(String::as_str),
            Some("/rust/sysroot")
        );
        assert_eq!(
            plan.rustc_args,
            vec![
                "-C",
                "linker-flavor=ld.lld",
                "-C",
                "linker=/work/target/release/xtask",
                "-C",
                "link-arg=--thinpack-kit-stage=/dist/stage/.build.1-0",
            ]
        );
    }

    #[test]
    fn linux_arm64_gnu_plan_inlines_atomics_in_isolated_target_dir() {
        let host = unix_host();
        let target = Target::parse("aarch64-unknown-linux-gnu").unwrap();
        let plan = KitBuildPlan::for_target(target, Backend::QuickJs, &host).unwrap();

        assert_eq!(
            plan.cargo_target_dir,
            Some(host.target_root.join("link-kit").join("inline-atomics"))
        );
        assert_eq!(
            plan.env.get("RUSTFLAGS").map(String::as_str),
            Some(
                "-C force-unwind-tables=no -C llvm-args=-inline-threshold=12 -C llvm-args=-inlinehint-threshold=12"
            )
        );
        assert!(!plan.env.contains_key("CARGO_PROFILE_RELEASE_LTO"));
        assert_eq!(
            plan.env.get("CFLAGS").map(String::as_str),
            Some(
                "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fmerge-all-constants -fno-ident -mno-outline-atomics"
            )
        );
        assert_eq!(
            plan.env.get("CXXFLAGS").map(String::as_str),
            Some(
                "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fno-exceptions -fmerge-all-constants -fno-ident"
            )
        );
        assert!(!plan.env.contains_key("CFLAGS_x86_64_unknown_linux_gnu"));
    }

    #[test]
    fn linux_musl_plans_pass_lgcc_and_keep_release_lto() {
        let host = unix_host();
        for triple in ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"] {
            let target = Target::parse(triple).unwrap();
            let plan = KitBuildPlan::for_target(target, Backend::QuickJs, &host).unwrap();

            assert_eq!(plan.rustup_toolchain, "1.99.1");
            assert_eq!(
                plan.cargo_target_dir,
                Some(host.target_root.join("link-kit"))
            );
            assert_eq!(
                plan.env.get("RUSTFLAGS").map(String::as_str),
                Some(
                    "-C force-unwind-tables=no -C llvm-args=-inline-threshold=12 -C llvm-args=-inlinehint-threshold=12"
                )
            );
            assert!(!plan.env.contains_key("CARGO_PROFILE_RELEASE_LTO"));
            assert!(!plan.env.contains_key("CFLAGS_x86_64_unknown_linux_gnu"));
            assert_eq!(
                plan.env.get("THINPACK_KIT_TARGET").map(String::as_str),
                Some(triple)
            );
            assert_eq!(
                plan.rustc_args,
                vec![
                    "-C",
                    "linker-flavor=ld.lld",
                    "-C",
                    "linker=/work/target/release/xtask",
                    "-C",
                    "link-arg=--thinpack-kit-stage=/dist/stage/.build.1-0",
                    "-C",
                    "link-arg=-lgcc",
                ]
            );
        }
    }

    #[test]
    fn darwin_plans_append_c_flags_and_use_ld64_capture() {
        let mut host = unix_host();
        host.existing_cflags = Some("-mmacosx-version-min=13.0".to_owned());
        host.existing_cxxflags = Some("-stdlib=libc++".to_owned());

        let expected_driver = host.repo_root.join("scripts/link-kit").join("native.py");
        for triple in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
            let target = Target::parse(triple).unwrap();
            let plan = KitBuildPlan::for_target(target, Backend::QuickJs, &host).unwrap();

            assert_eq!(plan.rustup_toolchain, "1.99.1");
            assert_eq!(
                plan.cargo_target_dir,
                Some(host.target_root.join("link-kit"))
            );
            assert_eq!(plan.capture_driver, expected_driver);
            assert_eq!(
                plan.env.get("THINPACK_KIT_CAPTURE").map(String::as_str),
                Some(expected_driver.to_string_lossy().as_ref())
            );
            assert_eq!(
                plan.env.get("RUSTFLAGS").map(String::as_str),
                Some(
                    "-C force-unwind-tables=no -C llvm-args=-inline-threshold=12 -C llvm-args=-inlinehint-threshold=12"
                )
            );
            assert_eq!(
                plan.env.get("CFLAGS").map(String::as_str),
                Some(
                    "-mmacosx-version-min=13.0 -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables"
                )
            );
            assert_eq!(
                plan.env.get("CXXFLAGS").map(String::as_str),
                Some(
                    "-stdlib=libc++ -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fno-exceptions"
                )
            );
            assert_eq!(
                plan.env.get("SDKROOT").map(String::as_str),
                Some("/sdk/MacOSX.sdk")
            );
            assert_eq!(
                plan.rustc_args,
                vec![
                    "-C",
                    "linker-flavor=ld64.lld",
                    "-C",
                    "linker=/work/target/release/xtask",
                    "-C",
                    "link-arg=--thinpack-kit-stage=/dist/stage/.build.1-0",
                ]
            );
        }
    }

    #[test]
    fn windows_gnullvm_plan_inherits_toolchain_flags_and_schedules_packaging() {
        let target = Target::parse("x86_64-pc-windows-gnullvm").unwrap();
        let host = windows_host();
        let plan = KitBuildPlan::for_target(target, Backend::QuickJs, &host).unwrap();
        let expected_driver = host
            .repo_root
            .join("scripts/link-kit")
            .join("probe-windows-gnullvm.py");

        assert_eq!(plan.rustup_toolchain, "1.99.1-x86_64-pc-windows-gnullvm");
        assert_eq!(plan.cargo_target_dir, None);
        assert_eq!(plan.cargo_extra_args, vec!["--bin", "thinpack-rt"]);
        assert_eq!(plan.capture_driver, expected_driver);
        assert_eq!(
            plan.env.get("THINPACK_KIT_CAPTURE").map(String::as_str),
            Some(expected_driver.to_string_lossy().as_ref())
        );
        assert!(!plan.env.contains_key("RUSTFLAGS"));
        assert!(!plan.env.contains_key("CFLAGS"));
        assert!(!plan.env.contains_key("CXXFLAGS"));
        assert_eq!(
            plan.env.get("RUST_TARGET").map(String::as_str),
            Some("x86_64-pc-windows-gnullvm")
        );
        assert_eq!(
            plan.env.get("THINPACK_PROBE_RUST_LIB").map(String::as_str),
            Some(r"C:\rust\lib\rustlib\x86_64-pc-windows-gnullvm\lib")
        );
        assert_eq!(
            plan.env.get("THINPACK_KIT_PYTHON").map(String::as_str),
            Some("python.exe")
        );
        assert_eq!(
            plan.rustc_args,
            vec![
                "-C",
                "link-arg=C:/llvm-mingw/x86_64-w64-mingw32/lib/libwinpthread.a",
                "-C",
                "link-arg=C:/dist/stage/.build.1-0/seed.o",
                "-C",
                "linker=C:/work/target/x86_64-pc-windows-gnullvm/release/xtask.exe",
                "-C",
                "save-temps",
            ]
        );
        let package = plan.windows_package.expect("Windows package plan");
        assert_eq!(package.python, "python.exe");
        assert_eq!(package.channel, "1.99.1");
        assert_eq!(package.record, host.scratch.join("record"));
        assert_eq!(package.selection, host.scratch.join("seed.o"));
        assert_eq!(
            package.env.get("THINPACK_KIT_BACKEND").map(String::as_str),
            Some("quickjs")
        );
    }

    #[test]
    fn reads_pinned_toolchain_channel_from_workspace() {
        let channel = read_toolchain_channel(&crate::repo_root()).unwrap();
        assert_ne!(channel, "");
        assert!(
            channel
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        );
    }

    #[test]
    fn verifies_kit_checksums_and_rejects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path();
        fs::create_dir_all(kit.join("inputs")).unwrap();
        fs::write(kit.join("inputs/a.o"), b"object bytes").unwrap();
        fs::write(kit.join("link.args"), b"-pie\n").unwrap();

        let a_hash = build::sha256_file(&kit.join("inputs/a.o")).unwrap();
        let args_hash = build::sha256_file(&kit.join("link.args")).unwrap();
        let sums = format!("{a_hash}  inputs/a.o\n{args_hash}  link.args\n");
        let id = build::format_sha256(&Sha256::digest(sums.as_bytes()));
        fs::write(kit.join("SHA256SUMS"), &sums).unwrap();
        fs::write(kit.join("kit.json"), format!("{{\"id\": \"{id}\"}}\n")).unwrap();

        verify_kit_checksums(kit).unwrap();

        // Tampering with a kit file must fail verification.
        fs::write(kit.join("inputs/a.o"), b"tampered").unwrap();
        let error = verify_kit_checksums(kit).unwrap_err().to_string();
        assert!(error.contains("SHA256SUMS mismatch"), "{error}");

        // Restoring the file but mismatching kit.json's id must fail.
        fs::write(kit.join("inputs/a.o"), b"object bytes").unwrap();
        fs::write(kit.join("kit.json"), "{\"id\": \"deadbeef\"}\n").unwrap();
        let error = verify_kit_checksums(kit).unwrap_err().to_string();
        assert!(error.contains("does not match SHA256SUMS"), "{error}");

        // Path traversal entries in SHA256SUMS must be rejected.
        fs::write(kit.join("SHA256SUMS"), format!("{a_hash}  ../escape\n")).unwrap();
        let error = verify_kit_checksums(kit).unwrap_err().to_string();
        assert!(error.contains("invalid relative path"), "{error}");
    }

    #[test]
    fn detects_defined_clock_gettime64_symbol() {
        let nm = "0000000000000000 T pthread_create\r\n0000000000000040 T clock_gettime64\r\n";
        assert!(has_defined_symbol(nm, "clock_gettime64"));
        assert!(!has_defined_symbol(
            "                 U clock_gettime64\n",
            "clock_gettime64"
        ));
        assert!(!has_defined_symbol(
            "0000000000000040 T clock_gettime64_extra\n",
            "clock_gettime64"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn gnu_link_driver_omits_pack_time_lto_and_rejects_plugin_opt() {
        let scripts = crate::repo_root().join("scripts/link-kit");
        let output = std::process::Command::new("python3")
            .args([
                "-B",
                "-c",
                r"
import sys
sys.path.insert(0, sys.argv[1])
import link

assert not hasattr(link, 'premerge')
for x64 in (True, False):
    flags = link.gnu_flags(x64)
    assert '-O2' in flags
    assert '--hash-style=gnu' in flags
    assert '--gc-sections' in flags
    assert '--icf=safe' in flags
    assert '--strip-all' in flags
    assert '--as-needed' in flags
    assert 'pack-relative-relocs' in flags
    assert not any(f.startswith('--lto-') or f == '-mllvm' for f in flags)
    assert not any(f.startswith('--export-dynamic-symbol=') for f in flags)
assert len(link.napi_export_flags()) == 157

inputs, libs, out = link.rust_inputs([
    '-flavor', 'gnu', 'a.o', 'b.rlib', '-lstdc++', '-ldl', '-lc', '-ldl',
    '--gc-sections', '-pie', '--strip-all', '-o', 'out.bin',
    '--thinpack-kit-stage=/tmp/stage',
])
assert [p.name for p in inputs] == ['a.o', 'b.rlib']
assert libs == ['libdl.so.2', 'libc.so.6']
assert out.name == 'out.bin'

try:
    link.rust_inputs(['-plugin-opt=O2', '-o', 'out.bin'])
except ValueError:
    pass
else:
    raise AssertionError('expected -plugin-opt to be rejected')
",
            ])
            .arg(&scripts)
            .output()
            .expect("run python3 link.py unit check");
        assert!(
            output.status.success(),
            "link.py check failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn musl_link_plan_places_libiwasm_before_c_runtime_archives() {
        let scripts = crate::repo_root().join("scripts/link-kit");
        let output = std::process::Command::new("python3")
            .args([
                "-B",
                "-c",
                r"
from pathlib import Path
import sys

sys.path.insert(0, sys.argv[1])
import link

def plan(args):
    link_args, libs, out = link.musl_link_plan(
        args,
        lambda name: Path('/sys') / name,
        lambda path: f'stored/{path.name}',
    )
    return link_args, libs, out

# 1. Bundled liblibc-*.rlib and self-contained/libc.a before -lgcc (no earlier -l*).
args, libs, out = plan([
    '-flavor', 'gnu',
    '/crt/rcrt1.o', '/crt/crti.o', '/crt/crtbeginS.o',
    '/build/thinpack_rt.rcgu.o',
    '--as-needed', '-Bstatic',
    '/deps/libthinpack_wasm-1234.rlib',
    '/deps/libstd-5678.rlib',
    '/rustlib/liblibc-9abc.rlib',
    '/rustlib/self-contained/libc.a',
    '/rustlib/libcompiler_builtins-def0.rlib',
    '-Bdynamic', '--gc-sections', '-static', '-pie',
    '-lstdc++', '-lgcc',
    '/crt/crtendS.o', '/crt/crtn.o',
    '-o', '/build/thinpack-rt',
    '--thinpack-kit-stage=/tmp/stage',
])
assert out.name == 'thinpack-rt'
assert libs == ['libgcc.a']
wamr_idx = args.index('inputs/libiwasm.a')
assert args.index('stored/thinpack_rt.rcgu.o') < wamr_idx
assert args.index('stored/libthinpack_wasm-1234.rlib') < wamr_idx
assert args.index('stored/libstd-5678.rlib') < wamr_idx
assert wamr_idx < args.index('stored/liblibc-9abc.rlib')
assert wamr_idx < args.index('stored/libc.a')
assert wamr_idx < args.index('stored/libcompiler_builtins-def0.rlib')
assert wamr_idx < args.index('stored/libgcc.a')

# 2. Direct self-contained/libc.a without liblibc-*.rlib.
args, libs, _ = plan([
    '/crt/rcrt1.o', '/build/thinpack_rt.rcgu.o',
    '/rustlib/self-contained/libc.a', '-lgcc', '/crt/crtendS.o',
    '-o', '/build/thinpack-rt',
])
assert args.index('stored/thinpack_rt.rcgu.o') < args.index('inputs/libiwasm.a') < args.index('stored/libc.a')

# 3. rustc lto=yes layout with -lunwind / -lc / libcompiler_builtins / -lgcc.
args, libs, _ = plan([
    '/crt/rcrt1.o', '/crt/crti.o', '/crt/crtbeginS.o',
    '/build/thinpack_rt.rcgu.o', '--as-needed', '-Bstatic',
    '/deps/librquickjs_sys-1111.rlib',
    '-lunwind', '-lc', '/rustlib/libcompiler_builtins-2222.rlib',
    '-Bdynamic', '--gc-sections', '-static', '-pie', '-lgcc',
    '/crt/crtendS.o', '/crt/crtn.o', '-o', '/build/thinpack-rt',
])
assert libs == ['libunwind.a', 'libc.a', 'libgcc.a']
wamr_idx = args.index('inputs/libiwasm.a')
assert args.index('stored/librquickjs_sys-1111.rlib') < wamr_idx < args.index('stored/libunwind.a') < args.index('stored/libc.a')

# 4. Fallback before crtendS.o when no C-runtime archives or -l* flags appear.
args, _, _ = plan([
    '/crt/rcrt1.o', '/build/thinpack_rt.rcgu.o', '/crt/crtendS.o', '/crt/crtn.o',
    '-o', '/build/thinpack-rt',
])
assert args.index('stored/thinpack_rt.rcgu.o') < args.index('inputs/libiwasm.a') < args.index('stored/crtendS.o')
",
            ])
            .arg(&scripts)
            .output()
            .expect("run python3 musl_link_plan unit check");
        assert!(
            output.status.success(),
            "musl_link_plan check failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `install.sh` against a release directory served over `file://`. The stubbed `uname` and
/// `ldd` put the host's libc to the test instead of whatever built the suite.
#[cfg(unix)]
mod installer {
    use std::fmt::Write as _;
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::process::{Command, Output};

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, EntryType, Header};
    use tempfile::TempDir;

    use crate::build;

    use super::super::{Asset, Release};

    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const GNU: &str = "x86_64-unknown-linux-gnu";
    const MUSL: &str = "x86_64-unknown-linux-musl";
    const DARWIN: &str = "aarch64-apple-darwin";

    #[derive(Clone, Copy)]
    struct Host {
        system: &'static str,
        machine: &'static str,
        ldd: Option<&'static str>,
    }

    const GLIBC_HOST: Host = Host {
        system: "Linux",
        machine: "x86_64",
        ldd: Some("ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39"),
    };
    const MUSL_HOST: Host = Host {
        system: "Linux",
        machine: "x86_64",
        ldd: Some("musl libc (x86_64)"),
    };
    const MACOS_HOST: Host = Host {
        system: "Darwin",
        machine: "arm64",
        ldd: None,
    };

    /// A release directory as `cargo xtask dist` and the release job leave it.
    struct Mirror {
        root: TempDir,
        assets: PathBuf,
        bin: PathBuf,
        install: PathBuf,
    }

    impl Mirror {
        fn new(host: Host) -> Self {
            let root = TempDir::new().expect("create temporary mirror");
            let (assets, bin, install) = (
                root.path().join("assets"),
                root.path().join("bin"),
                root.path().join("install"),
            );
            for dir in [&assets, &bin, &install] {
                fs::create_dir_all(dir).expect("create the fixture directory");
            }

            let mirror = Self {
                root,
                assets,
                bin,
                install,
            };
            mirror.stub(
                "uname",
                &format!(
                    "#!/bin/sh\ncase \"$1\" in\n    -s) echo {} ;;\n    -m) echo {} ;;\nesac\n",
                    host.system, host.machine
                ),
            );
            if let Some(banner) = host.ldd {
                mirror.stub("ldd", &format!("#!/bin/sh\necho '{banner}'\n"));
            }
            mirror
        }

        fn stub(&self, name: &str, body: &str) {
            let path = self.bin.join(name);
            fs::write(&path, body).expect("write the stub");
            let mut permissions = fs::metadata(&path).expect("read the stub").permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).expect("make the stub executable");
        }

        /// Publishes one archive per `(target, min_glibc)` with its checksums and the
        /// `[[asset]]` tables concatenated the way the release job merges the fragments.
        fn publish(&self, assets: &[(&str, Option<&str>)]) {
            self.publish_layout(assets, false);
        }

        fn publish_legacy_layout(&self, assets: &[(&str, Option<&str>)]) {
            self.publish_layout(assets, true);
        }

        fn publish_layout(&self, assets: &[(&str, Option<&str>)], legacy: bool) {
            let mut manifest = String::new();
            let mut sums = String::new();
            for (target, min_glibc) in assets {
                let archive = format!("thinpack-{VERSION}-{target}.tar.gz");
                let link_kit = format!("thinpack-link-kit-{VERSION}-{target}.tar.gz");
                self.archive(&archive, target, legacy);
                self.kit_archive(&link_kit, target);
                let digest = build::sha256_file(&self.assets.join(&archive)).expect("digest");
                let kit_digest =
                    build::sha256_file(&self.assets.join(&link_kit)).expect("kit digest");
                let _ = writeln!(sums, "{digest}  {archive}");
                let _ = writeln!(sums, "{kit_digest}  {link_kit}");
                manifest.push_str(
                    &toml::to_string(&Release {
                        asset: [Asset {
                            archive,
                            link_kit,
                            backend: "quickjs",
                            target: (*target).to_owned(),
                            min_glibc: min_glibc.map(ToOwned::to_owned),
                        }],
                    })
                    .expect("encode one release table"),
                );
            }
            fs::write(self.assets.join("thinpack-release.toml"), manifest)
                .expect("write the manifest");
            fs::write(self.assets.join("SHA256SUMS"), sums).expect("write the checksums");
        }

        /// Drops the manifest to exercise selection by archive name.
        fn predate_manifest(&self) {
            fs::remove_file(self.assets.join("thinpack-release.toml")).expect("drop the manifest");
        }

        /// The CLI contains the target name so the installed file identifies the archive.
        fn archive(&self, archive: &str, marker: &str, legacy: bool) {
            let stem = archive.strip_suffix(".tar.gz").expect("archive suffix");
            let encoder = GzEncoder::new(
                File::create(self.assets.join(archive)).expect("create the archive"),
                Compression::fast(),
            );
            let mut tar = Builder::new(encoder);
            let files: &[&str] = if legacy {
                &["thinpack", "link-kit/kit.json", "link-kit/bin/rust-lld"]
            } else {
                &["thinpack", "link-kit/kit.json", "host/bin/lld"]
            };
            for file in files {
                let mut header = Header::new_ustar();
                header.set_entry_type(EntryType::Regular);
                header.set_size(marker.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                tar.append_data(&mut header, format!("{stem}/{file}"), marker.as_bytes())
                    .expect("append the staged file");
            }
            tar.into_inner()
                .expect("finish the tarball")
                .finish()
                .expect("compress the tarball");
        }

        fn kit_archive(&self, archive: &str, marker: &str) {
            let encoder = GzEncoder::new(
                File::create(self.assets.join(archive)).expect("create the kit archive"),
                Compression::fast(),
            );
            let mut tar = Builder::new(encoder);
            let mut header = Header::new_ustar();
            header.set_entry_type(EntryType::Regular);
            header.set_size(marker.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, "link-kit/kit.json", marker.as_bytes())
                .expect("append kit file");
            tar.into_inner()
                .expect("finish the kit tarball")
                .finish()
                .expect("compress the kit tarball");
        }

        /// Runs the installer and returns the marker it installed.
        fn installed(&self, static_: bool) -> String {
            let output = self.install(static_);
            assert!(
                output.status.success(),
                "install failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            fs::read_to_string(self.install.join("thinpack")).expect("read the installed binary")
        }

        fn install(&self, static_: bool) -> Output {
            self.install_with_env(static_, &[])
        }

        fn install_with_env(
            &self,
            static_: bool,
            extra_env: &[(&str, &std::path::Path)],
        ) -> Output {
            let path = std::iter::once(self.bin.clone())
                .chain(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default(),
                ))
                .collect::<Vec<_>>();
            let mut command = Command::new("sh");
            command
                .arg(crate::repo_root().join("scripts/install.sh"))
                .env("HOME", self.root.path())
                .env("PATH", std::env::join_paths(path).expect("join PATH"))
                .env("THINPACK_BACKEND", "quickjs")
                .env("THINPACK_VERSION", VERSION)
                .env(
                    "THINPACK_BASE_URL",
                    format!("file://{}", self.assets.display()),
                )
                .env("THINPACK_INSTALL_DIR", &self.install)
                .env_remove("THINPACK_STATIC")
                .env_remove("THINPACK_DATA_DIR")
                .env_remove("XDG_DATA_HOME");
            if static_ {
                command.env("THINPACK_STATIC", "1");
            }
            for &(key, val) in extra_env {
                command.env(key, val);
            }
            command.output().expect("run the installer")
        }

        fn bin_entries(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.install)
                .expect("read install bin dir")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn manifest_prefers_a_runnable_glibc_archive() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(release.installed(false), GNU);

        // A floor above the host's glibc leaves only the static archive.
        let old = Mirror::new(GLIBC_HOST);
        old.publish(&[(GNU, Some("99.0")), (MUSL, None)]);
        assert_eq!(old.installed(false), MUSL);

        // A musl host has no glibc at all.
        let alpine = Mirror::new(MUSL_HOST);
        alpine.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(alpine.installed(false), MUSL);

        // macOS publishes a single archive and no glibc floor.
        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        assert_eq!(mac.installed(false), DARWIN);
    }

    #[test]
    fn static_flag_selects_the_static_archive() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(release.installed(true), MUSL);

        // The flag is a Linux choice: macOS installs its only archive either way.
        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        assert_eq!(mac.installed(true), DARWIN);
    }

    #[test]
    fn legacy_link_kit_layouts_still_install() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish_legacy_layout(&[(GNU, Some("2.39"))]);
        assert_eq!(release.installed(false), GNU);
    }

    #[test]
    fn archives_without_a_release_manifest_are_selected_by_name() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        release.predate_manifest();
        assert_eq!(release.installed(false), GNU);
        assert_eq!(release.installed(true), MUSL);

        // A release without the glibc archive falls through to the static one.
        let static_only = Mirror::new(GLIBC_HOST);
        static_only.publish(&[(MUSL, None)]);
        static_only.predate_manifest();
        assert_eq!(static_only.installed(false), MUSL);

        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        mac.predate_manifest();
        assert_eq!(mac.installed(false), DARWIN);
        assert_eq!(mac.installed(true), DARWIN);
    }

    #[test]
    fn install_places_distribution_in_data_dir_and_keeps_bin_dir_clean() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);

        // Seed a legacy `.thinpack-*` directory in the bin dir to verify migration cleanup.
        let legacy = release.install.join(".thinpack-0000000000000000");
        fs::create_dir_all(legacy.join("link-kit")).expect("create legacy dir");
        fs::write(legacy.join("link-kit/kit.json"), "{}").expect("write legacy kit.json");

        // 1. Default XDG fallback uses `$HOME/.local/share/thinpack/dist-<sha256>`.
        assert_eq!(release.installed(false), GNU);
        assert_eq!(release.bin_entries(), vec!["thinpack"]);
        assert!(
            !legacy.exists(),
            "legacy .thinpack-* dir must be cleaned up"
        );
        let link_target = fs::read_link(release.install.join("thinpack")).expect("read symlink");
        let default_data = release
            .root
            .path()
            .canonicalize()
            .expect("canonical root")
            .join(".local/share/thinpack");
        assert!(
            link_target.starts_with(&default_data),
            "symlink {link_target:?} should point into {default_data:?}"
        );
        let dist_dir = link_target.parent().expect("dist dir");
        assert!(
            dist_dir
                .file_name()
                .expect("dist name")
                .to_string_lossy()
                .starts_with("dist-")
        );
        assert!(dist_dir.join("link-kit/kit.json").is_file());
        assert!(dist_dir.join("host/bin/lld").is_file());

        // Seed an unrelated `dist-other/` directory in DATA_DIR to verify cleanup leaves it alone.
        let unrelated = default_data.join("dist-other");
        fs::create_dir_all(&unrelated).expect("create unrelated dist dir");
        fs::write(unrelated.join("keep.txt"), "keep").expect("write keep.txt");

        // 2. Switching to the static archive atomically replaces the symlink and prunes the old dist-*.
        assert_eq!(release.installed(true), MUSL);
        assert_eq!(release.bin_entries(), vec!["thinpack"]);
        assert!(
            unrelated.join("keep.txt").is_file(),
            "unrelated dist-other/ must be preserved"
        );
        let data_entries: Vec<_> = fs::read_dir(&default_data)
            .expect("read data dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            data_entries.len(),
            2,
            "expected new dist-* plus preserved dist-other: {data_entries:?}"
        );
        assert!(!dist_dir.exists(), "previous dist dir should be removed");

        // 3. Respects `XDG_DATA_HOME` and `THINPACK_DATA_DIR` precedence.
        let xdg_home = release.root.path().join("custom-xdg");
        let out = release.install_with_env(false, &[("XDG_DATA_HOME", &xdg_home)]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let xdg_target = fs::read_link(release.install.join("thinpack")).expect("read symlink");
        assert!(xdg_target.starts_with(xdg_home.canonicalize().unwrap().join("thinpack")));

        let custom_data = release.root.path().join("explicit-data");
        let out = release.install_with_env(
            false,
            &[
                ("XDG_DATA_HOME", &xdg_home),
                ("THINPACK_DATA_DIR", &custom_data),
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let custom_target = fs::read_link(release.install.join("thinpack")).expect("read symlink");
        assert!(custom_target.starts_with(custom_data.canonicalize().unwrap()));
        assert_eq!(release.bin_entries(), vec!["thinpack"]);

        // 4. Symlink-to-directory at `INSTALL_DIR/thinpack` fails cleanly instead of moving inside it.
        let dir_target = release.root.path().join("some-dir");
        fs::create_dir_all(&dir_target).expect("create dir target");
        fs::remove_file(release.install.join("thinpack")).expect("remove thinpack symlink");
        std::os::unix::fs::symlink(&dir_target, release.install.join("thinpack"))
            .expect("symlink to dir");
        let dir_link_err = release.install(false);
        assert!(!dir_link_err.status.success());
        assert!(
            String::from_utf8_lossy(&dir_link_err.stderr).contains("is a directory"),
            "{}",
            String::from_utf8_lossy(&dir_link_err.stderr)
        );
        assert!(!dir_target.join("thinpack").exists());
    }
}
