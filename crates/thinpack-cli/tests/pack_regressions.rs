#![allow(
    unused_crate_dependencies,
    reason = "these integration cases invoke the CLI binary and inspect packs; other dependencies belong to the CLI implementation"
)]

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::collections::hash_map::DefaultHasher;
    use std::fmt::Write as _;
    use std::fs;
    use std::hash::{Hash, Hasher};
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
    const POLL_START: Duration = Duration::from_millis(1);
    const POLL_LIMIT: Duration = Duration::from_millis(25);

    // A concurrent fork can keep a fixture executable's writer open until exec,
    // causing ETXTBSY when another test tries to run that executable.
    static EXECUTABLE_FIXTURES: Mutex<()> = Mutex::new(());

    fn native_addon_object(defined: &[&str], imported: &[&str]) -> Vec<u8> {
        use object::write::{Object, StandardSection, Symbol, SymbolSection};
        use object::{
            Architecture, BinaryFormat, Endianness, SymbolFlags, SymbolKind, SymbolScope,
        };

        let mut object = Object::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
        let text = object.section_id(StandardSection::Text);
        let offset = object.append_section_data(text, &[0xc3], 1);
        for name in defined {
            object.add_symbol(Symbol {
                name: name.as_bytes().to_vec(),
                value: offset,
                size: 1,
                kind: SymbolKind::Text,
                scope: SymbolScope::Dynamic,
                weak: false,
                section: SymbolSection::Section(text),
                flags: SymbolFlags::None,
            });
        }
        for name in imported {
            object.add_symbol(Symbol {
                name: name.as_bytes().to_vec(),
                value: 0,
                size: 0,
                kind: SymbolKind::Text,
                scope: SymbolScope::Unknown,
                weak: false,
                section: SymbolSection::Undefined,
                flags: SymbolFlags::None,
            });
        }
        object.write().expect("write synthetic native addon")
    }

    fn write_native_addon_fixture(directory: &TempDir, source: &str) -> (PathBuf, PathBuf) {
        let root = directory.path();
        fs::write(
            root.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = root.join("main.cjs");
        fs::write(&entry, source).expect("write entry");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        (entry, root.to_path_buf())
    }

    #[cfg(target_os = "linux")]
    fn write_ghusage_fixture(root: &Path) -> (PathBuf, String) {
        let arch = if cfg!(target_arch = "x86_64") {
            "x64"
        } else if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            panic!("unsupported test architecture");
        };
        let package_name = format!("@ghusage/ghusage-linux-{arch}");
        fs::write(
            root.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = root.join("main.cjs");
        fs::write(&entry, "require('ghusage');\n").expect("write entry");

        let launcher = root.join("node_modules/ghusage");
        fs::create_dir_all(launcher.join("src")).expect("create launcher package");
        fs::write(
            launcher.join("package.json"),
            r#"{"name":"ghusage","version":"0.3.0","main":"src/cli.js","optionalDependencies":{"@ghusage/ghusage-darwin-arm64":"0.3.0","@ghusage/ghusage-linux-arm64":"0.3.0","@ghusage/ghusage-linux-x64":"0.3.0","@ghusage/ghusage-win32-arm64":"0.3.0","@ghusage/ghusage-win32-x64":"0.3.0"}}"#,
        )
        .expect("write launcher manifest");
        fs::write(
            launcher.join("src/cli.js"),
            r"
const fs = require('node:fs');
const { execFileSync } = require('node:child_process');
const path = require('node:path');
const PACKAGES = {
  'darwin-arm64': '@ghusage/ghusage-darwin-arm64',
  'darwin-x64': '@ghusage/ghusage-darwin-x64',
  'linux-arm64': '@ghusage/ghusage-linux-arm64',
  'linux-x64': '@ghusage/ghusage-linux-x64',
  'win32-arm64': '@ghusage/ghusage-win32-arm64',
  'win32-x64': '@ghusage/ghusage-win32-x64',
};
function nativePackageName() {
  return PACKAGES[`${process.platform}-${process.arch}`];
}
const binary = path.join(
  path.dirname(require.resolve(`${nativePackageName()}/package.json`)),
  'bin',
  'ghusage',
);
if ((fs.statSync(binary).mode & 0o111) === 0) {
  fs.chmodSync(binary, 0o755);
}
process.stdout.write(execFileSync(binary, ['--version'], { encoding: 'utf8' }));
",
        )
        .expect("write launcher");

        let platform = root.join("node_modules").join(&package_name);
        fs::create_dir_all(platform.join("bin")).expect("create platform package");
        fs::write(
            platform.join("package.json"),
            format!(r#"{{"name":"{package_name}","version":"0.3.0"}}"#),
        )
        .expect("write platform manifest");
        let binary = platform.join("bin/ghusage");
        fs::write(&binary, "#!/bin/sh\nprintf 'ghusage %s\\n' \"$1\"\n")
            .expect("write platform binary");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))
            .expect("make platform binary executable");
        (entry, package_name)
    }

    #[cfg(target_os = "linux")]
    fn quickjs_runtime() -> PathBuf {
        let current_exe = std::env::current_exe().expect("test executable path");
        let test_target = current_exe
            .ancestors()
            .find(|dir| dir.file_name().is_some_and(|name| name == "debug"))
            .map(|dir| dir.join("thinpack-rt"));
        let env_target = std::env::var_os("CARGO_TARGET_DIR")
            .map(|dir| PathBuf::from(dir).join("debug/thinpack-rt"));
        let workspace_target =
            Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/thinpack-rt"));
        [test_target, env_target, workspace_target]
            .into_iter()
            .flatten()
            .find(|path| path.is_file())
            .expect("QuickJS runtime built by `cargo xtask lint`")
    }

    #[test]
    fn required_legacy_v8_addon_fails_pack_with_its_path() {
        let directory = TempDir::new("legacy-v8-addon");
        let (entry, root) = write_native_addon_fixture(
            &directory,
            "require('./build/Release/cpufeatures.node');\n",
        );
        let addon = root.join("build/Release/cpufeatures.node");
        fs::create_dir_all(addon.parent().expect("addon directory")).expect("create addon dir");
        fs::write(
            &addon,
            native_addon_object(&["addon_init"], &["node_module_register"]),
        )
        .expect("write legacy addon");
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "packed a legacy addon: {error}");
        assert!(
            error
                .replace('\\', "/")
                .contains("build/Release/cpufeatures.node"),
            "{error}"
        );
        assert!(error.contains("legacy V8/NAN"), "{error}");
        assert!(error.contains("node_module_register"), "{error}");
        assert!(error.contains("node:ffi"), "{error}");
        assert!(!output.exists(), "pack wrote an unsupported artifact");
    }

    #[test]
    fn guarded_legacy_addon_warns_and_is_omitted_from_payload() {
        let directory = TempDir::new("guarded-legacy-addon");
        let (entry, root) =
            write_native_addon_fixture(&directory, "try { require('./legacy.node'); } catch {}\n");
        let addon = native_addon_object(&["addon_init"], &["node_module_register"]);
        fs::write(root.join("legacy.node"), &addon).expect("write legacy addon");
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &root,
            &entry,
            &[
                "--strict",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed: {stderr}");
        assert!(stderr.contains("warning:"), "{stderr}");
        assert!(stderr.contains("legacy.node"), "{stderr}");
        assert!(stderr.contains("legacy V8/NAN"), "{stderr}");
        assert!(stderr.contains("node_module_register"), "{stderr}");
        assert!(stderr.contains("optional or guarded"), "{stderr}");
        assert!(stderr.contains("omitted from the payload"), "{stderr}");
        assert!(stderr.contains("catchable"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/legacy.node"),
            "guarded legacy addon must not be packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn explicitly_included_legacy_addon_fails_pack() {
        let directory = TempDir::new("included-legacy-addon");
        let (entry, root) = write_native_addon_fixture(&directory, "console.log('app');\n");
        fs::write(
            root.join("legacy.node"),
            native_addon_object(&["addon_init"], &["node_module_register"]),
        )
        .expect("write legacy addon");
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &root,
            &entry,
            &[
                "--include",
                "legacy.node",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success(),
            "packed an explicitly included legacy addon: {error}"
        );
        assert!(error.contains("legacy.node"), "{error}");
        assert!(error.contains("legacy V8/NAN"), "{error}");
        assert!(error.contains("node_module_register"), "{error}");
        assert!(!output.exists(), "pack wrote an unsupported artifact");
    }

    #[test]
    fn required_edge_promoted_legacy_addon_fails_pack() {
        let directory = TempDir::new("promoted-legacy-addon");
        let (entry, root) = write_native_addon_fixture(
            &directory,
            "try { require('./legacy.node'); } catch {}\nrequire('./other.cjs');\n",
        );
        fs::write(root.join("other.cjs"), "require('./legacy.node');\n").expect("write other");
        fs::write(
            root.join("legacy.node"),
            native_addon_object(&["addon_init"], &["node_module_register"]),
        )
        .expect("write legacy addon");
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success(),
            "packed a legacy addon promoted by a required edge: {error}"
        );
        assert!(error.replace('\\', "/").contains("legacy.node"), "{error}");
        assert!(error.contains("legacy V8/NAN"), "{error}");
        assert!(!output.exists(), "pack wrote an unsupported artifact");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn guarded_legacy_addon_omission_allows_catchable_fallback_in_packed_app() {
        let directory = TempDir::new("guarded-legacy-addon-runtime");
        let root = directory.path();
        let entry = root.join("main.cjs");
        fs::write(
            root.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "let addon = 'fallback';\n\
             try {\n\
               addon = require('./legacy.node');\n\
             } catch (error) {\n\
               if (error.code !== 'MODULE_NOT_FOUND') throw error;\n\
             }\n\
             console.log(addon);\n",
        )
        .expect("write entry");
        fs::write(
            root.join("legacy.node"),
            native_addon_object(&["addon_init"], &["node_module_register"]),
        )
        .expect("write legacy addon");
        let quickjs = quickjs_runtime();
        let cli = copy_cli(&directory);
        let kit = root.join("link-kit");
        fake_link_kit(&kit, env!("CARGO_PKG_VERSION"));
        fs::create_dir_all(kit.join("lib")).expect("create fake kit library directory");
        fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library")
            .expect("write fake WAMR library");
        let runtime_template = kit.join("runtime-template");
        fs::copy(&quickjs, &runtime_template).expect("install QuickJS runtime template");
        fs::set_permissions(
            &runtime_template,
            fs::metadata(&quickjs)
                .expect("QuickJS runtime metadata")
                .permissions(),
        )
        .expect("preserve QuickJS runtime permissions");
        let output = root.join("packed-app");
        let output_arg = output.to_str().expect("output path is UTF-8");
        let mut args = vec!["--output", output_arg];
        for module in all_capability_names() {
            args.push("--with");
            args.push(module);
        }

        let packed = run_pack_raw(&cli, root, &entry, &args);
        assert!(
            packed.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/legacy.node")
        );

        let mut command = Command::new(&output);
        command.current_dir(root);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "packed app failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stdout),
            "fallback\n",
            "require() must throw a catchable missing-module error"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn auto_included_platform_package_binary_runs_without_chmodding_payload() {
        let directory = TempDir::new("platform-package-binary");
        let root = directory.path();
        let (entry, package_name) = write_ghusage_fixture(root);
        let quickjs = quickjs_runtime();
        let cli = copy_cli(&directory);
        let kit = root.join("link-kit");
        fake_link_kit(&kit, env!("CARGO_PKG_VERSION"));
        fs::create_dir_all(kit.join("lib")).expect("create fake kit library directory");
        fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library")
            .expect("write fake WAMR library");
        let runtime_template = kit.join("runtime-template");
        fs::copy(&quickjs, &runtime_template).expect("install QuickJS runtime template");
        fs::set_permissions(
            &runtime_template,
            fs::metadata(&quickjs)
                .expect("QuickJS runtime metadata")
                .permissions(),
        )
        .expect("preserve QuickJS runtime permissions");

        let output = root.join("packed-app");
        let output_arg = output.to_str().expect("output path is UTF-8");
        let mut args = vec!["--output", output_arg];
        for module in all_capability_names() {
            args.push("--with");
            args.push(module);
        }
        let packed = run_pack_raw(&cli, root, &entry, &args);
        let stderr = String::from_utf8_lossy(&packed.stderr);
        assert!(packed.status.success(), "pack failed:\n{stderr}");
        assert!(
            stderr.contains(&format!(
                "including matching platform optional package(s) {package_name}"
            )),
            "{stderr}"
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let binary_path = format!("/app/node_modules/{package_name}/bin/ghusage");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == binary_path),
            "platform binary was not packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );

        let mut command = Command::new(&output);
        command.current_dir(root);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "packed app failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stdout),
            "ghusage --version\n"
        );
    }

    #[test]
    fn node_api_addon_using_napi_module_register_packs_without_warning() {
        let directory = TempDir::new("node-api-addon");
        let (entry, root) = write_native_addon_fixture(&directory, "require('./addon.node');\n");
        fs::write(
            root.join("addon.node"),
            native_addon_object(
                &[
                    "napi_register_module_v1",
                    "node_api_module_get_api_version_v1",
                ],
                &["napi_module_register", "napi_create_object"],
            ),
        )
        .expect("write Node-API addon");
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &root,
            &entry,
            &[
                "--strict",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed: {stderr}");
        assert!(!stderr.contains("legacy V8/NAN"), "{stderr}");
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/addon.node")
        );
    }

    #[test]
    fn pack_preserves_entry_at_same_output_path() {
        let directory = TempDir::new("entry-output-collision");
        let root = directory.path();
        let entry = root.join("app");
        let hard_link = root.join("hard-link");
        let symlink = root.join("symlink");
        let source = b"console.log('original');\n";
        fs::write(root.join("package.json"), br#"{"type":"commonjs"}"#).expect("write package");
        fs::write(&entry, source).expect("write entry");
        fs::hard_link(&entry, &hard_link).expect("hard link entry");
        std::os::unix::fs::symlink(&entry, &symlink).expect("symlink entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        for output in [None, Some(&hard_link), Some(&symlink)] {
            let output_arg = output.map(|p| p.to_str().expect("UTF-8 output path"));
            let args = output_arg.map_or_else(Vec::new, |path| vec!["-o", path]);
            let result = run_pack_raw(cli, root, &entry, &args);
            assert!(!result.status.success());
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("would overwrite the entry"),
                "{result:?}"
            );
            assert_eq!(fs::read(&entry).expect("read entry"), source);
        }
    }

    #[test]
    fn cjs_top_level_return_can_be_packed() {
        let directory = TempDir::new("cjs-top-level-return");
        let entry = directory.path().join("main.cjs");
        let output = directory.path().join("packed-app");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let source = "return;\nmodule.exports = 'after return';\n";
        fs::write(&entry, source).expect("write CJS entry");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/main.cjs");
        let entry = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path == "/app/main.cjs")
            .expect("packed CJS entry");
        assert_eq!(pack.slice_of(entry).as_deref(), Some(source.as_bytes()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn webassembly_apps_embed_the_kit_wamr_library() {
        let directory = TempDir::new("webassembly-wamr-asset");
        let root = directory.path();
        let cli = copy_cli(&directory);
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let entry = root.join("main.cjs");
        fs::write(
            &entry,
            "const module = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));\n",
        )
        .expect("write WebAssembly entry");
        let library = root.join("libiwasm.so");
        let library_bytes = b"pretend WAMR shared library";
        fs::write(&library, library_bytes).expect("write fake WAMR library");
        let output = root.join("app");
        let output_arg = output.to_string_lossy().into_owned();
        let args = ["--with", "wasm", "-o", output_arg.as_str()];
        preseed_selected_runtime(&cli, root, &entry, &args);

        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .env("THINPACK_WAMR_LIB", &library)
            .args(["pack", "main.cjs", "--with", "wasm", "-o"])
            .arg(&output);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .capabilities
                .iter()
                .any(|capability| capability == "wasm")
        );
        assert_eq!(
            pack.asset(thinpack_pack::WASM_LIBRARY_ASSET).as_deref(),
            Some(library_bytes.as_slice())
        );
        assert!(
            !pack
                .asset_keys()
                .any(|key| !key.starts_with(thinpack_pack::INTERNAL_ASSET_PREFIX))
        );

        // A plain app does not carry the WebAssembly runtime asset.
        let plain = root.join("plain.cjs");
        fs::write(&plain, "console.log('plain');\n").expect("write plain entry");
        let plain_output = root.join("plain");
        let plain_arg = plain_output.to_string_lossy().into_owned();
        preseed_selected_runtime(&cli, root, &plain, &["-o", plain_arg.as_str()]);
        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .env_remove("THINPACK_WAMR_LIB")
            .args(["pack", "plain.cjs", "-o"])
            .arg(&plain_output);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "plain pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&plain_output)
            .expect("read plain executable")
            .expect("packed payload");
        assert!(pack.asset(thinpack_pack::WASM_LIBRARY_ASSET).is_none());
        assert!(
            !pack
                .manifest
                .capabilities
                .iter()
                .any(|capability| capability == "wasm")
        );

        // Selecting WebAssembly without any WAMR library fails before writing an artifact.
        let missing = root.join("missing");
        let missing_arg = missing.to_string_lossy().into_owned();
        preseed_selected_runtime(&cli, root, &entry, &["-o", missing_arg.as_str()]);
        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .env_remove("THINPACK_WAMR_LIB")
            .args(["pack", "main.cjs", "-o"])
            .arg(&missing);
        let result = run_with_timeout(&mut command);
        assert!(!result.status.success());
        assert!(!missing.exists());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("WebAssembly"), "{stderr}");
        assert!(stderr.contains("WAMR"), "{stderr}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parallel_host_assets_pack_deterministically_and_run_in_quickjs() {
        const ASSET_COUNT: usize = 16;

        let directory = TempDir::new("parallel-host-assets");
        let root = directory.path();
        let (entry, expected_assets) = write_parallel_host_asset_project(root, ASSET_COUNT);

        let quickjs = quickjs_runtime();
        let cli = copy_cli(&directory);
        let kit = root.join("link-kit");
        fake_link_kit(&kit, env!("CARGO_PKG_VERSION"));
        // The fixture references every capability global, including
        // WebAssembly; give the fake kit a library for the packed payload.
        fs::create_dir_all(kit.join("lib")).expect("create fake kit library directory");
        fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library")
            .expect("write fake WAMR library");
        let runtime_template = root.join("link-kit/runtime-template");
        fs::copy(&quickjs, &runtime_template).expect("install QuickJS runtime template");
        fs::set_permissions(
            &runtime_template,
            fs::metadata(&quickjs)
                .expect("QuickJS runtime metadata")
                .permissions(),
        )
        .expect("preserve QuickJS runtime permissions");

        let output_a = root.join("packed-a");
        let output_b = root.join("packed-b");
        for output in [&output_a, &output_b] {
            let output_arg = output.to_str().expect("output path is UTF-8");
            let result = run_pack_raw(&cli, root, &entry, &["--output", output_arg]);
            assert!(
                result.status.success(),
                "pack failed:\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }

        let first_bytes = fs::read(&output_a).expect("read first packed artifact");
        assert_eq!(
            first_bytes,
            fs::read(&output_b).expect("read second packed artifact"),
            "repeated packs must produce identical executable bytes"
        );
        let pack = thinpack_pack::read_from_executable(&output_a)
            .expect("read packed artifact")
            .expect("packed payload");
        let assets: Vec<_> = pack
            .manifest
            .files
            .iter()
            .filter(|file| file.path.starts_with("/app/assets/"))
            .collect();
        assert_eq!(assets.len(), ASSET_COUNT, "all host assets must be packed");
        for (index, (file, expected)) in assets.iter().zip(&expected_assets).enumerate() {
            assert_eq!(file.path, format!("/app/assets/{index:02}.txt"));
            assert_eq!(
                pack.slice_of(file).as_deref(),
                Some(expected.as_bytes()),
                "host asset bytes or manifest order differ for {index:02}"
            );
            if let Some(previous) = index.checked_sub(1).map(|previous| assets[previous]) {
                assert!(
                    previous.offset + u64::from(previous.length) <= file.offset,
                    "asset payload offsets must preserve manifest order"
                );
            }
        }

        let mut command = Command::new(&output_a);
        command.current_dir(root);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "packed QuickJS artifact failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let expected_stdout = format!(
            "tier-zero|{}|{}\n",
            expected_assets[1],
            expected_assets.join("|")
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stdout),
            expected_stdout,
            "packed app should execute its ESM, stripped TypeScript, and host assets"
        );
    }

    #[cfg(target_os = "linux")]
    fn write_parallel_host_asset_project(
        root: &Path,
        asset_count: usize,
    ) -> (PathBuf, Vec<String>) {
        let assets_dir = root.join("assets");
        fs::create_dir(&assets_dir).expect("create asset directory");
        let expected_assets: Vec<_> = (0..asset_count)
            .map(|index| {
                let path = assets_dir.join(format!("{index:02}.txt"));
                let contents = format!("asset-{index:02}-{}", "x".repeat(index + 1));
                fs::write(path, &contents).expect("write host data asset");
                contents
            })
            .collect();
        let asset_reads = (0..asset_count)
            .map(|index| {
                format!(
                    "            fs.readFileSync(path.join(__dirname, \"assets/{index:02}.txt\"), \"utf8\").trim(),"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let builtin_loads: std::collections::BTreeSet<_> = thinpack_caps::MODULES
            .iter()
            .flat_map(|module| module.builtins.iter().copied())
            .filter(|builtin| !builtin.starts_with("thinpack/internal/"))
            .collect();
        let builtin_loads = builtin_loads
            .iter()
            .map(|builtin| format!("    r(\"node:{builtin}\");"))
            .collect::<Vec<_>>()
            .join("\n");
        let global_references: std::collections::BTreeSet<_> = thinpack_caps::MODULES
            .iter()
            .flat_map(|module| module.globals.iter().copied())
            .collect();
        let global_references = global_references
            .iter()
            .map(|global| format!("    typeof {global};"))
            .collect::<Vec<_>>()
            .join("\n");
        let entry = root.join("main.cjs");
        fs::write(
            &entry,
            format!(
                "const fs = require(\"node:fs\");\n\
                 const path = require(\"node:path\");\n\
                 const r = require;\n\
                 if (false) {{\n{builtin_loads}\n{global_references}\n    new TextDecoder(\"shift_jis\");\n                 }}\n\
                 (async () => {{\n\
                   const {{ marker }} = await import(\"./tier0.mjs\");\n\
                   const bridge = r(\"./bridge.ts\");\n\
                   const assets = [\n{asset_reads}\n                   ];\n\
                   console.log([marker, bridge, ...assets].join(\"|\"));\n\
                 }})().catch(error => {{ console.error(error); process.exitCode = 1; }});\n"
            ),
        )
        .expect("write project entry");
        fs::write(
            root.join("tier0.mjs"),
            "export const marker = \"tier-zero\";\n",
        )
        .expect("write Tier 0 ESM module");
        fs::write(
            root.join("config.cjs"),
            "exports.REL = \"assets/01.txt\";\n",
        )
        .expect("write path constants module");
        fs::write(
            root.join("bridge.ts"),
            "const cfg: { REL: string } = require(\"./config.cjs\");\n\
             const fs = require(\"node:fs\");\n\
             const path = require(\"node:path\");\n\
             module.exports = fs.readFileSync(path.join(__dirname, cfg.REL), \"utf8\").trim();\n",
        )
        .expect("write Tier 2 TypeScript module");
        (entry, expected_assets)
    }

    #[test]
    fn esm_syntax_in_an_explicit_commonjs_entry_fails_during_packing() {
        let directory = TempDir::new("esm-syntax-in-commonjs");
        let entry = directory.path().join("main.js");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "esm-bundle", "type": "commonjs" }"#,
        )
        .expect("write an explicit CommonJS package manifest");
        fs::write(
            &entry,
            "import { createRequire } from 'node:module';\n\
             const require = createRequire(import.meta.url);\n",
        )
        .expect("write ESM entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(
            !result.status.success(),
            "packed a CommonJS entry that uses ES module syntax"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("main.js: uses ES module syntax but is loaded as CommonJS"),
            "{error}"
        );
        assert!(error.contains("rename it to .mjs"), "{error}");
        assert!(error.contains("add \"type\": \"module\""), "{error}");
        assert!(
            error.contains("The analyzer does not run loader hooks"),
            "{error}"
        );
    }

    #[test]
    fn a_js_entry_in_a_module_package_analyzes_as_esm() {
        let directory = TempDir::new("esm-entry-in-module-package");
        let entry = directory.path().join("main.js");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { sep } from 'node:path';\nconsole.log(sep);\n",
        )
        .expect("write ESM entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(
            result.status.success(),
            "rejected a JS entry in a module package:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        assert!(
            listed.lines().any(|line| line.starts_with("path ")),
            "{listed}"
        );
    }

    #[test]
    fn a_dependency_resolved_above_the_project_root_fails_packing() {
        let directory = TempDir::new("hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('hoisted');\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            !result.status.success(),
            "packed a dependency the artifact cannot resolve"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");
        assert!(
            !output.exists(),
            "pack wrote an executable that cannot load its dependency"
        );
    }

    #[test]
    fn a_guarded_dependency_above_the_project_root_is_left_out() {
        let directory = TempDir::new("guarded-hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "try { require('hoisted'); } catch {}\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional module resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("hoisted")),
            "packed an unreachable optional module: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_optional_dependency_above_the_project_root_is_left_out() {
        let directory = TempDir::new("optional-hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "app", "optionalDependencies": { "hoisted": "1" } }"#,
        )
        .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('hoisted');\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional module resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("hoisted")),
            "packed an unreachable optional module: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_workspace_packs_a_hoisted_dependency() {
        let directory = TempDir::new("workspace-hoisted-dependency");
        let root = directory.path();
        fs::write(
            root.join("package.json"),
            r#"{ "private": true, "workspaces": ["packages/*"] }"#,
        )
        .expect("write workspace manifest");
        let package = root.join("packages/app");
        fs::create_dir_all(&package).expect("create workspace package");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = package.join("main.js");
        fs::write(&entry, "console.log(require('hoisted').value);\n").expect("write entry");
        let dependency = root.join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(
            dependency.join("package.json"),
            r#"{ "name": "hoisted", "version": "1.0.0" }"#,
        )
        .expect("write hoisted manifest");
        fs::write(
            dependency.join("index.js"),
            "module.exports = { value: 'hoisted' };\n",
        )
        .expect("write hoisted module");

        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/packages/app/main.js");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for expected in [
            "/app/package.json",
            "/app/packages/app/package.json",
            "/app/packages/app/main.js",
            "/app/node_modules/hoisted/package.json",
            "/app/node_modules/hoisted/index.js",
        ] {
            assert!(files.contains(&expected), "missing {expected}: {files:?}");
        }
    }

    #[test]
    fn a_pnpm_workspace_packs_a_hoisted_symlinked_dependency() {
        let directory = TempDir::new("pnpm-workspace-hoisted-dependency");
        let root = directory.path();
        fs::write(root.join("package.json"), r#"{ "private": true }"#)
            .expect("write workspace manifest");
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/*'\n",
        )
        .expect("write pnpm workspace");
        let package = root.join("packages/app");
        fs::create_dir_all(&package).expect("create workspace package");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = package.join("main.js");
        fs::write(&entry, "console.log(require('hoisted').value);\n").expect("write entry");
        let store = root.join("node_modules/.pnpm/hoisted@1.0.0/node_modules/hoisted");
        fs::create_dir_all(&store).expect("create pnpm store entry");
        fs::write(
            store.join("package.json"),
            r#"{ "name": "hoisted", "version": "1.0.0" }"#,
        )
        .expect("write hoisted manifest");
        fs::write(
            store.join("index.js"),
            "module.exports = { value: 'hoisted' };\n",
        )
        .expect("write hoisted module");
        std::os::unix::fs::symlink(
            ".pnpm/hoisted@1.0.0/node_modules/hoisted",
            root.join("node_modules/hoisted"),
        )
        .expect("link hoisted dependency");

        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/packages/app/main.js");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            files.contains(&"/app/node_modules/hoisted/index.js"),
            "{files:?}"
        );
        assert!(
            files.contains(&"/app/node_modules/hoisted/package.json"),
            "{files:?}"
        );
        assert!(
            files.iter().all(|path| !path.contains(".pnpm")),
            "packed the pnpm store path instead of the workspace symlink: {files:?}"
        );
    }

    #[test]
    fn an_explicit_root_packs_a_hoisted_dependency() {
        let directory = TempDir::new("explicit-project-root");
        let repo = directory.path().join("repo");
        let project = repo.join("project");
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "console.log(require('hoisted').value);\n").expect("write entry");
        let dependency = repo.join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(
            dependency.join("package.json"),
            r#"{ "name": "hoisted", "version": "1.0.0" }"#,
        )
        .expect("write hoisted manifest");
        fs::write(
            dependency.join("index.js"),
            "module.exports = { value: 'hoisted' };\n",
        )
        .expect("write hoisted module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let root_arg = repo.to_str().expect("root path is UTF-8");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--root",
                root_arg,
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/project/main.js");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            files.contains(&"/app/node_modules/hoisted/index.js"),
            "{files:?}"
        );
    }

    #[test]
    fn root_choice_cannot_escape_a_workspace_declaration_without_explicit_root() {
        let directory = TempDir::new("workspace-boundary");
        let root = directory.path();
        fs::write(
            root.join("package.json"),
            r#"{ "private": true, "workspaces": ["packages/*"] }"#,
        )
        .expect("write workspace manifest");
        let tool = root.join("tools/tool");
        fs::create_dir_all(&tool).expect("create tool directory");
        fs::write(tool.join("package.json"), r#"{ "name": "tool" }"#).expect("write tool manifest");
        let entry = tool.join("main.js");
        fs::write(&entry, "require('hoisted');\n").expect("write entry");
        let dependency = root.join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("package.json"), r#"{ "name": "hoisted" }"#)
            .expect("write hoisted manifest");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let output = root.join("packed-app");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let result = run_pack(
            cli,
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("--root <path>"), "{error}");
        assert!(!output.exists());

        let root_arg = root.to_str().expect("root path is UTF-8");
        let result = run_pack(
            cli,
            root,
            &entry,
            &[
                "--root",
                root_arg,
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack with explicit --root failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/tools/tool/main.js");
    }

    #[test]
    fn invalid_root_reports_a_clear_error() {
        let directory = TempDir::new("invalid-root");
        let root = directory.path();
        let project = root.join("project");
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let file = root.join("file");
        fs::write(&file, "not a directory").expect("write file");
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("create unrelated directory");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        for (root_arg, expected) in [
            (root.join("missing"), "cannot read directory"),
            (file, "is not a directory"),
            (elsewhere, "outside --root"),
        ] {
            let result = run_pack_raw(
                cli,
                root,
                &entry,
                &["--root", root_arg.to_str().expect("root path is UTF-8")],
            );
            assert!(!result.status.success(), "{root_arg:?} must fail");
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains("--root"), "{error}");
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn require_resolve_keeps_a_non_javascript_asset_without_parsing_it() {
        let directory = TempDir::new("resolve-only-asset");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "console.log(require.resolve('./tool').endsWith('/tool'));\n",
        )
        .expect("write entry");
        let tool = b"#!/usr/bin/env bash\nset -e\necho never-run\n";
        fs::write(directory.path().join("tool"), tool).expect("write shell asset");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let asset = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path == "/app/tool")
            .expect("the resolve-only target is in the payload");
        assert_eq!(pack.slice_of(asset).as_deref(), Some(tool.as_slice()));
    }

    #[test]
    fn requiring_a_resolve_only_asset_still_fails_during_packing() {
        let directory = TempDir::new("required-resolve-only-asset");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "console.log(require.resolve('./tool'));\nrequire('./tool');\n",
        )
        .expect("write entry");
        fs::write(
            directory.path().join("tool"),
            "#!/usr/bin/env bash\nset -e\necho never-run\n",
        )
        .expect("write shell asset");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            !result.status.success(),
            "packed a shell asset that the app requires"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("/tool:"), "{error}");
        assert!(!output.exists(), "pack wrote an executable it cannot run");
    }

    #[test]
    fn a_missing_resolve_only_target_packs_with_a_warning() {
        let directory = TempDir::new("missing-resolve-only-target");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(&entry, "console.log(require.resolve('./missing.js'));\n").expect("write entry");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("resolve-only target `./missing.js` is missing"),
            "{error}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/main.cjs"),
            "{:?}",
            pack.manifest.files
        );
        assert!(
            pack.manifest
                .files
                .iter()
                .all(|file| file.path != "/app/missing.js"),
            "{:?}",
            pack.manifest.files
        );
    }

    #[test]
    fn a_strict_pack_refuses_an_unproven_object_require_target() {
        for (name, source) in [
            (
                "constant-provenance-duplicate",
                "const paths = { entry: './old.cjs', entry: './needed.cjs' };\nconsole.log(require(paths.entry));\n",
            ),
            (
                "constant-provenance-alias",
                "const paths = { entry: './old.cjs' };\nconst alias = paths;\nalias.entry = './needed.cjs';\nconsole.log(require(paths.entry));\n",
            ),
        ] {
            let directory = TempDir::new(name);
            fs::write(
                directory.path().join("package.json"),
                r#"{ "name": "app", "type": "commonjs" }"#,
            )
            .expect("write package manifest");
            let entry = directory.path().join("main.cjs");
            fs::write(&entry, source).expect("write entry");
            fs::write(
                directory.path().join("old.cjs"),
                "module.exports = 'old';\n",
            )
            .expect("write old target");
            fs::write(
                directory.path().join("needed.cjs"),
                "module.exports = 'needed';\n",
            )
            .expect("write needed target");
            fake_link_kit(
                &directory.path().join("link-kit"),
                env!("CARGO_PKG_VERSION"),
            );
            let output = directory.path().join("packed-app");
            let result = run_pack(
                Path::new(env!("CARGO_BIN_EXE_thinpack")),
                directory.path(),
                &entry,
                &[
                    "--strict",
                    "--output",
                    output.to_str().expect("output path is UTF-8"),
                ],
            );
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{name} packed: {error}");
            assert!(error.contains("non-literal argument"), "{name}: {error}");
            assert!(!output.exists(), "{name} wrote an unprovable pack");
        }
    }

    #[test]
    fn a_missing_dependency_manifest_is_metadata_not_a_pack_failure() {
        let directory = TempDir::new("dependency-manifest");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "try { throw new Error('config'); } catch { const pkg = require('missing-peer/package.json'); console.log(pkg.version); }\n",
        )
        .expect("write entry");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional dependency `missing-peer/package.json` is missing"),
            "{error}"
        );

        fs::write(&entry, "require('./missing.json');\n").expect("write relative entry");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[],
        );
        assert!(
            !result.status.success(),
            "a missing relative manifest was treated as optional"
        );
    }

    #[test]
    fn a_resolved_package_manifest_packs_its_declared_bin() {
        let directory = TempDir::new("package-bin");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const path = require('node:path');\n             const cli = { package: 'tool', binName: 'tool' };\n             const run = (options) => {\n               const manifest = require.resolve(`${options.package}/package.json`);\n               const pkg = require(manifest);\n               require(path.resolve(path.dirname(manifest), pkg.bin[options.binName]));\n             };\n             run(cli);\n",
        )
        .expect("write launcher entry");
        let package = directory.path().join("node_modules/tool");
        fs::create_dir_all(package.join("bin")).expect("create dependency");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "bin": { "tool": "./bin/tool.js", "other": "./bin/other.js" } }"#,
        )
        .expect("write dependency manifest");
        fs::write(
            package.join("bin/tool.js"),
            "module.exports = require('./helper');\n",
        )
        .expect("write declared bin");
        fs::write(package.join("bin/helper.js"), "module.exports = 42;\n")
            .expect("write bin dependency");
        fs::write(package.join("bin/other.js"), "module.exports = 'other';\n")
            .expect("write unselected bin");
        fs::write(package.join("unused.js"), "module.exports = 0;\n")
            .expect("write unused package file");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for expected in [
            "/app/node_modules/tool/package.json",
            "/app/node_modules/tool/bin/tool.js",
            "/app/node_modules/tool/bin/helper.js",
        ] {
            assert!(files.contains(&expected), "missing {expected}: {files:?}");
        }
        assert!(
            !files.contains(&"/app/node_modules/tool/bin/other.js"),
            "packed an unselected bin: {files:?}"
        );
        assert!(
            !files.contains(&"/app/node_modules/tool/unused.js"),
            "packed an undeclared package file: {files:?}"
        );
    }

    #[test]
    fn a_node_modules_package_bin_packs_with_its_package_as_project_root() {
        let directory = TempDir::new("node-modules-package-root");
        let root = directory.path();
        let package = root.join("node_modules/tool");
        fs::create_dir_all(package.join("bin")).expect("create package bin directory");
        fs::create_dir_all(package.join("lib")).expect("create package lib directory");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "bin": { "tool": "./bin/tool.js" } }"#,
        )
        .expect("write package manifest");
        let entry = package.join("bin/tool.js");
        fs::write(
            &entry,
            "const value = require('../lib/x.js');\nconsole.log(value);\n",
        )
        .expect("write package bin");
        fs::write(package.join("lib/x.js"), "module.exports = 'from-lib';\n")
            .expect("write package library module");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/bin/tool.js");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(files.contains(&"/app/bin/tool.js"), "{files:?}");
        assert!(files.contains(&"/app/lib/x.js"), "{files:?}");
    }

    #[test]
    fn a_package_manifest_resolved_for_its_version_packs_no_bins() {
        let directory = TempDir::new("manifest-version");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst manifest = require.resolve('tool/package.json');\nconsole.log(JSON.parse(fs.readFileSync(manifest, 'utf8')).version);\n",
        )
        .expect("write entry");
        let package = directory.path().join("node_modules/tool");
        fs::create_dir_all(package.join("bin")).expect("create dependency");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "version": "1.2.3", "bin": { "tool": "./bin/tool.js" } }"#,
        )
        .expect("write dependency manifest");
        fs::write(package.join("bin/tool.js"), "module.exports = 42;\n")
            .expect("write declared bin");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .all(|file| !file.path.starts_with("/app/node_modules/tool/bin/")),
            "packed a bin for a version-only manifest resolve: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_typeless_js_file_with_esm_syntax_is_packed_as_esm() {
        let directory = TempDir::new("detect-module");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "export const answer = 42;\nconsole.log(answer);\n")
            .expect("write ESM entry without a package type");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("without \"type\""), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let format = pack
            .manifest
            .formats
            .iter()
            .find(|record| record.path == "/app/main.js")
            .expect("the detected format is recorded");
        assert_eq!(format.format, thinpack_resolve::Format::Esm);
    }

    #[test]
    fn typescript_is_stripped_into_the_payload() {
        let directory = TempDir::new("typescript");
        let entry = directory.path().join("main.ts");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { greet } from './helper.ts';\n\
             const name: string = 'world';\n\
             console.log(greet(name));\n",
        )
        .expect("write TypeScript entry");
        fs::write(
            directory.path().join("helper.ts"),
            "export function greet(name: string): string {\n\
             \x20 return `hello ${name}`;\n\
             }\n",
        )
        .expect("write TypeScript helper");
        fs::write(
            directory.path().join("types.d.ts"),
            "declare const answer: number;\n",
        )
        .expect("write declaration file");
        fs::create_dir_all(directory.path().join("node_modules/pkg"))
            .expect("create installed package");
        fs::write(
            directory.path().join("node_modules/pkg/types.d.ts"),
            "declare const installed: number;\n",
        )
        .expect("write installed declaration file");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--include",
                "types.d.ts",
                "--include",
                "node_modules/pkg/types.d.ts",
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let contents = |path: &str| {
            let file = pack
                .manifest
                .files
                .iter()
                .find(|file| file.path == path)
                .unwrap_or_else(|| panic!("{path} is packed"));
            String::from_utf8(
                pack.slice_of(file)
                    .expect("the file has contents")
                    .into_owned(),
            )
            .expect("packed JavaScript is UTF-8")
        };

        assert_eq!(pack.manifest.entry, "/app/main.ts");
        assert!(!contents("/app/main.ts").contains(": string"));
        assert!(contents("/app/main.ts").contains("greet(name)"));
        assert!(!contents("/app/helper.ts").contains(": string"));
        assert!(contents("/app/helper.ts").contains("return `hello ${name}`;"));
        // Declaration files are data the app may read, not modules: keep them
        // byte for byte even though their last extension is TypeScript.
        assert_eq!(
            contents("/app/types.d.ts"),
            "declare const answer: number;\n"
        );
        assert_eq!(
            contents("/app/node_modules/pkg/types.d.ts"),
            "declare const installed: number;\n"
        );
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/package.json"),
            "the package scope is packed"
        );
    }

    #[test]
    fn overlapping_include_roots_keep_the_entry_capabilities() {
        let directory = TempDir::new("overlapping-includes");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "try { require('./src/shared.js'); } catch {}\nrequire('./src/app.js');\n",
        )
        .expect("write entry");
        let source = directory.path().join("src");
        fs::create_dir(&source).expect("create include directory");
        fs::write(
            source.join("shared.js"),
            "module.exports = require('node:path');\n",
        )
        .expect("write shared module");
        fs::write(
            source.join("app.js"),
            "module.exports = require('node:fs');\n",
        )
        .expect("write app module");
        fs::write(source.join("notes.txt"), "payload data\n").expect("write data file");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let entry_only = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
        assert!(
            entry_only.status.success(),
            "entry-only analysis failed:\n{}",
            String::from_utf8_lossy(&entry_only.stderr)
        );
        let included = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--list-capabilities", "--include", "src"],
        );
        assert!(
            included.status.success(),
            "analysis with overlapping include roots failed:\n{}",
            String::from_utf8_lossy(&included.stderr)
        );
        assert_eq!(entry_only.stdout, included.stdout);
    }

    #[test]
    fn typescript_in_node_modules_fails_packing() {
        let directory = TempDir::new("typescript-node-modules");
        let entry = directory.path().join("main.ts");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { greet } from 'dep';\nconsole.log(greet('world'));\n",
        )
        .expect("write TypeScript entry");
        let dependency = directory.path().join("node_modules/dep");
        fs::create_dir_all(&dependency).expect("create installed dependency");
        fs::write(
            dependency.join("package.json"),
            r#"{ "name": "dep", "type": "module", "exports": "./index.ts" }"#,
        )
        .expect("write dependency manifest");
        fs::write(
            dependency.join("index.ts"),
            "export const greet = (name: string): string => `hello ${name}`;\n",
        )
        .expect("write dependency source");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            !result.status.success(),
            "packed TypeScript from node_modules"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("node_modules/dep/index.ts"), "{error}");
        assert!(
            error.contains("ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING"),
            "{error}"
        );
        assert!(
            !output.exists(),
            "pack wrote an executable from TypeScript under node_modules"
        );
    }

    #[test]
    fn typescript_transform_only_syntax_fails_packing() {
        let directory = TempDir::new("typescript-enum");
        let entry = directory.path().join("main.ts");
        fs::write(&entry, "enum Mode { A }\nconsole.log(Mode.A);\n").expect("write TS entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(!result.status.success(), "packed a TypeScript enum");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("main.ts: 1:1: TypeScript enum is not supported in strip-only mode"),
            "{error}"
        );
    }

    #[test]
    fn an_allowed_missing_package_packs_with_a_warning() {
        let directory = TempDir::new("allow-missing");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "require('spdy');\n").expect("write entry requiring a missing package");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let blocked = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(!blocked.status.success(), "packed an unresolved package");
        let error = String::from_utf8_lossy(&blocked.stderr);
        assert!(
            error.contains("--allow-missing spdy"),
            "missing allow-missing hint: {error}"
        );

        let allowed = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--allow-missing",
                "spdy",
            ],
        );
        assert!(
            allowed.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        let error = String::from_utf8_lossy(&allowed.stderr);
        assert!(error.contains("excluded by --allow-missing"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("spdy")),
            "packed an excluded package"
        );
    }

    #[test]
    fn a_guarded_import_with_a_missing_static_dependency_packs() {
        let directory = TempDir::new("guarded-missing-dependency");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "optional-feature", "type": "module" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(
            &entry,
            "try {\n  await import('./feature.mjs');\n} catch (error) {\n  if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error;\n  console.log('optional feature unavailable');\n}\n",
        )
        .expect("write entry importing an optional feature");
        fs::write(
            directory.path().join("feature.mjs"),
            "import 'optional-package-not-installed';\n",
        )
        .expect("write feature with a missing static dependency");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional dependency `optional-package-not-installed` is missing"),
            "{error}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/feature.mjs"),
            "left out the handled feature: {:?}",
            pack.manifest.files
        );
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("optional-package-not-installed")),
            "packed the missing package"
        );
    }

    #[test]
    fn a_dirname_relative_asset_is_packed() {
        let directory = TempDir::new("static-asset");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, 'data.css'), 'utf8');\n",
        )
        .expect("write entry reading a sibling asset");
        fs::write(directory.path().join("data.css"), "body {}\n").expect("write the asset");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/data.css"),
            "asset was not packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn rooted_assets_are_packed_and_cwd_relative_assets_warn() {
        let directory = TempDir::new("cwd-relative-assets");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("src")).expect("create source directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "cwd-relative-assets", "type": "commonjs" }"#,
        )
        .expect("write project manifest");
        let entry = project.join("src/main.js");
        fs::write(
            &entry,
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             fs.readFileSync('data.txt');\n\
             fs.readFileSync(path.resolve('other.txt'));\n\
             fs.readFileSync(path.join(__dirname, 'rooted.txt'));\n",
        )
        .expect("write entry reading rooted and cwd-relative assets");
        for (path, contents) in [
            ("data.txt", "root-data\n"),
            ("other.txt", "root-other\n"),
            ("src/data.txt", "module-data\n"),
            ("src/other.txt", "module-other\n"),
            ("src/rooted.txt", "rooted\n"),
        ] {
            fs::write(project.join(path), contents).expect("write asset");
        }

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("relative to the process working directory (cwd)"),
            "{stderr}"
        );
        assert!(stderr.contains("data.txt"), "{stderr}");
        assert!(stderr.contains("other.txt"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert!(
            files.contains(&"/app/src/rooted.txt"),
            "rooted asset was not packed: {files:?}"
        );
        for omitted in [
            "/app/data.txt",
            "/app/other.txt",
            "/app/src/data.txt",
            "/app/src/other.txt",
        ] {
            assert!(
                !files.contains(&omitted),
                "cwd-relative asset {omitted} was packed: {files:?}"
            );
        }
    }

    #[test]
    fn unrelated_call_arguments_do_not_emit_static_asset_warnings() {
        let directory = TempDir::new("unrelated-call-arguments");
        let root = directory.path();
        fs::write(
            root.join("package.json"),
            r#"{ "name": "unrelated-call-arguments", "type": "commonjs" }"#,
        )
        .expect("write project manifest");
        let entry = root.join("warn.js");
        fs::write(
            &entry,
            "console.log(__dirname);\n\
             const rsZWJ = 'x';\n\
             const re = RegExp('[' + rsZWJ + ']');\n\
             console.log(re.source);\n\
             console.log(Promise.resolve());\n\
             console.log(['fill', 'padding'].join(' '));\n",
        )
        .expect("write entry with unrelated calls");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("static asset path"), "{stderr}");
        assert!(
            !stderr.contains("process working directory (cwd)"),
            "{stderr}"
        );
    }

    #[test]
    fn environment_fallback_assets_in_a_dependency_entry_are_packed() {
        let directory = TempDir::new("dependency-env-fallback-assets");
        let root = directory.path();
        fs::write(root.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let package = root.join("node_modules/@unblockneteasemusic/server");
        let entry = package.join("precompiled/app.js");
        fs::create_dir_all(entry.parent().unwrap()).expect("create entry directory");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "@unblockneteasemusic/server", "version": "0.30.0", "main": "precompiled/app.js" }"#,
        )
        .expect("write dependency manifest");
        fs::write(
            &entry,
            r#"const n = r(9896), o = r(6928);
const cert = process.env.SIGN_CERT || o.join(__dirname, "..", "server.crt");
const key = process.env.SIGN_KEY || o.join(__dirname, "..", "server.key");
const credentials = { key: n.readFileSync(key), cert: n.readFileSync(cert) };
console.log(credentials);
"#,
        )
        .expect("write dependency entry");
        fs::write(package.join("server.key"), "key\n").expect("write key");
        fs::write(package.join("server.crt"), "cert\n").expect("write cert");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for expected in [
            "/app/node_modules/@unblockneteasemusic/server/server.key",
            "/app/node_modules/@unblockneteasemusic/server/server.crt",
        ] {
            assert!(files.contains(&expected), "missing {expected}: {files:?}");
        }
    }

    #[test]
    fn relative_module_url_assets_are_packed() {
        let directory = TempDir::new("module-url-assets");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "module-url-assets", "type": "module" }"#,
        )
        .expect("write package manifest");
        let cases = directory.path().join("cases");
        fs::create_dir(&cases).expect("create cases directory");
        let entry = cases.join("url.mjs");
        fs::write(
            &entry,
            r"
import fs, { readFileSync as read } from 'node:fs';

fs.readFileSync(new URL('./direct.json', import.meta.url), 'utf8');
const aliased = new URL('./aliased.json', import.meta.url);
read(aliased, 'utf8');
const stored = {
  direct: new URL('./stored.json', import.meta.url),
};
const plain = new URL('./plain.json', import.meta.url);
console.log(stored.direct, plain);
",
        )
        .expect("write entry reading module URL assets");
        fs::write(cases.join("direct.json"), "{\"direct\":true}\n").expect("write direct asset");
        fs::write(cases.join("aliased.json"), "{\"aliased\":true}\n").expect("write aliased asset");
        fs::write(cases.join("stored.json"), "{\"stored\":true}\n").expect("write stored asset");
        fs::write(cases.join("plain.json"), "{\"plain\":true}\n").expect("write plain asset");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        for expected in [
            "/app/cases/direct.json",
            "/app/cases/aliased.json",
            "/app/cases/stored.json",
            "/app/cases/plain.json",
        ] {
            assert!(files.contains(&expected), "{expected} missing: {files:?}");
        }
    }

    #[test]
    fn chained_create_require_resolve_and_typescript_comma_paths_are_packed() {
        let directory = TempDir::new("chained-resolve-ts-paths");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "chained-resolve-ts-paths", "type": "module" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(
            &entry,
            r"
import { createRequire } from 'node:module';
import 'pkg/lib/load.js';
console.log(createRequire(import.meta.url).resolve('skills/bin/cli.mjs'));
",
        )
        .expect("write entry");
        fs::create_dir_all(directory.path().join("node_modules/pkg/lib"))
            .expect("create package lib");
        fs::write(
            directory.path().join("node_modules/pkg/package.json"),
            r#"{ "name": "pkg", "type": "commonjs" }"#,
        )
        .expect("write pkg manifest");
        fs::write(
            directory.path().join("node_modules/pkg/lib/load.js"),
            r#""use strict";
const fs_1 = __importDefault(require("fs"));
const path_1 = require("path");
function __importDefault(mod) { return mod && mod.__esModule ? mod : { default: mod }; }
const FN = 'data.json';
console.log(fs_1.default.readFileSync((0, path_1.join)(__dirname, '..', FN), 'utf8').trim());
"#,
        )
        .expect("write TypeScript-compiled loader");
        fs::write(directory.path().join("node_modules/pkg/data.json"), "{}\n")
            .expect("write joined asset");
        fs::create_dir_all(directory.path().join("node_modules/skills/bin"))
            .expect("create skills bin");
        fs::write(
            directory.path().join("node_modules/skills/package.json"),
            r#"{ "name": "skills" }"#,
        )
        .expect("write skills manifest");
        fs::write(
            directory.path().join("node_modules/skills/bin/cli.mjs"),
            "export const cli = 1;\n",
        )
        .expect("write resolved cli target");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        for expected in [
            "/app/node_modules/pkg/data.json",
            "/app/node_modules/skills/bin/cli.mjs",
        ] {
            assert!(files.contains(&expected), "{expected} missing: {files:?}");
        }
    }

    #[test]
    fn a_named_worker_url_packs_the_worker_and_ignores_a_writable_url() {
        let directory = TempDir::new("named-worker-url");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "worker-app", "private": true }"#,
        )
        .expect("write project manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(
            &entry,
            r"
import { Worker } from 'node:worker_threads';
import { URL } from 'node:url';

new Worker(new URL('./worker.mjs', import.meta.url), { type: 'module' });
new Worker(new URL('./eval.mjs', import.meta.url), { eval: true });
",
        )
        .expect("write entry starting workers");
        fs::write(
            directory.path().join("control.mjs"),
            r"
import { Worker } from 'node:worker_threads';

globalThis.URL = function (_, base) { return base; };
new Worker(new URL('./not-used.mjs', import.meta.url));
",
        )
        .expect("write the writable-URL control");
        fs::write(
            directory.path().join("worker.mjs"),
            "import { helper } from './helper.mjs';\nconsole.log(helper);\n",
        )
        .expect("write the worker");
        fs::write(
            directory.path().join("helper.mjs"),
            "export const helper = 1;\n",
        )
        .expect("write the worker dependency");
        fs::write(
            directory.path().join("eval.mjs"),
            "export const evaluated = 1;\n",
        )
        .expect("write the eval decoy");
        // Only a followed worker file would be parsed; this one must stay unread.
        fs::write(
            directory.path().join("not-used.mjs"),
            "this is not JavaScript\n",
        )
        .expect("write the malformed decoy");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--strict",
                "--include",
                "control.mjs",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        for expected in [
            "/app/main.mjs",
            "/app/control.mjs",
            "/app/worker.mjs",
            "/app/helper.mjs",
        ] {
            assert!(files.contains(&expected), "{expected} missing: {files:?}");
        }
        for decoy in ["/app/eval.mjs", "/app/not-used.mjs"] {
            assert!(!files.contains(&decoy), "{decoy} packed: {files:?}");
        }
    }

    #[test]
    fn a_resolved_require_and_bounded_command_directory_are_packed() {
        let directory = TempDir::new("resolved-require");
        let entry = directory.path().join("bin/main.js");
        fs::create_dir_all(directory.path().join("bin")).expect("create bin directory");
        fs::create_dir_all(directory.path().join("lib/cli")).expect("create cli directory");
        fs::create_dir_all(directory.path().join("lib/commands"))
            .expect("create commands directory");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "private": true }"#,
        )
        .expect("write project manifest");
        fs::write(&entry, "require('../lib/cli.js')(process.argv[2]);\n").expect("write entry");
        fs::write(
            directory.path().join("lib/cli.js"),
            "const path = require('node:path');\nconst entry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = (command) => require(entry)(command);\n",
        )
        .expect("write the resolved require");
        fs::write(
            directory.path().join("lib/cli/entry.js"),
            "module.exports = (command) => require('../npm.js').run(command);\n",
        )
        .expect("write the resolved target");
        fs::write(
            directory.path().join("lib/npm.js"),
            "module.exports.run = (command) => require(`./commands/${command}.js`)();\n",
        )
        .expect("write the bounded dispatcher");
        fs::write(
            directory.path().join("lib/commands/pkg.js"),
            "module.exports = () => console.log('pkg');\n",
        )
        .expect("write the pkg command");
        fs::write(
            directory.path().join("lib/commands/get.js"),
            "module.exports = () => console.log('get');\n",
        )
        .expect("write the get command");
        fs::write(
            directory.path().join("lib/commands/README.md"),
            "not a command module\n",
        )
        .expect("write a non-matching sibling");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("non-literal"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        for path in [
            "/app/lib/cli/entry.js",
            "/app/lib/commands/pkg.js",
            "/app/lib/commands/get.js",
        ] {
            assert!(
                pack.manifest.files.iter().any(|file| file.path == path),
                "{path} was not packed: {:?}",
                pack.manifest
                    .files
                    .iter()
                    .map(|file| &file.path)
                    .collect::<Vec<_>>()
            );
        }
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/commands/README.md"),
            "packed a file outside the literal suffix"
        );
    }

    #[test]
    fn a_joined_asset_with_a_leading_slash_stays_under_dirname() {
        let directory = TempDir::new("leading-slash-asset");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("nested/public")).expect("create nested project");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("nested/main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst path = require('node:path');\nconsole.log(fs.readFileSync(path.join(__dirname, '/public/style.css'), 'utf8').trim());\n",
        )
        .expect("write entry reading a nested asset");
        fs::write(project.join("nested/public/style.css"), "body {}\n").expect("write the asset");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("static asset"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/nested/public/style.css"),
            "asset was not packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_dirname_scanned_directory_is_packed() {
        let directory = TempDir::new("scanned-directory");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "scanned-directory" }"#,
        )
        .expect("write the project manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst dir = __dirname + '/plugins';\nconsole.log(fs.readdirSync(dir).map(file => require(dir + '/' + file))[0]);\n",
        )
        .expect("write entry scanning a sibling directory");
        fs::create_dir_all(directory.path().join("plugins/nested"))
            .expect("create the scanned directory");
        fs::create_dir_all(directory.path().join("extra")).expect("create the second directory");
        fs::write(
            directory.path().join("plugins/plugin.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = path.join(__dirname, '../extra');\nmodule.exports = fs.readdirSync(dir).map(file => require(dir + '/' + file))[0];\n",
        )
        .expect("write a plugin module that scans another directory");
        fs::write(
            directory.path().join("plugins/nested/helper.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write a nested plugin module");
        fs::write(
            directory.path().join("extra/helper.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write a module in the second scanned directory");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(paths.contains(&"/app/plugins/plugin.cjs"), "{paths:?}");
        assert!(
            paths.contains(&"/app/plugins/nested/helper.cjs"),
            "{paths:?}"
        );
        assert!(paths.contains(&"/app/extra/helper.cjs"), "{paths:?}");
    }

    #[test]
    fn a_scanned_dependency_template_is_packed_as_data() {
        let directory = TempDir::new("scanned-dependency-data");
        let project = directory.path().join("project");
        let package = project.join("node_modules/dep");
        fs::create_dir_all(package.join("templates/starter"))
            .expect("create the template directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('dep');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "dep", "main": "index.cjs" }"#,
        )
        .expect("write the dependency manifest");
        fs::write(
            package.join("index.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nmodule.exports = fs.readdirSync(path.join(__dirname, 'templates'));\n",
        )
        .expect("write the dependency entry");
        fs::write(
            package.join("templates/starter/package.json"),
            r#"{ "name": "starter" }"#,
        )
        .expect("write the template manifest");
        let template_source = "require('template-only-package');\n";
        fs::write(package.join("templates/starter/index.cjs"), template_source)
            .expect("write the template module");
        fs::write(package.join("templates/starter/README.md"), "template\n")
            .expect("write the template readme");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("template-only-package"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for path in [
            "/app/node_modules/dep/templates/starter/index.cjs",
            "/app/node_modules/dep/templates/starter/package.json",
            "/app/node_modules/dep/templates/starter/README.md",
        ] {
            assert!(paths.contains(&path), "{path} was not packed: {paths:?}");
        }
        let data = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path.ends_with("/templates/starter/index.cjs"))
            .expect("the template module is packed");
        assert_eq!(
            pack.slice_of(data).as_deref(),
            Some(template_source.as_bytes())
        );
    }

    #[test]
    fn a_scanned_dependency_plugin_is_still_analyzed() {
        let directory = TempDir::new("scanned-dependency-module");
        let project = directory.path().join("project");
        let package = project.join("node_modules/dep");
        fs::create_dir_all(package.join("plugins/starter")).expect("create the plugin directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('dep');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "dep", "main": "index.cjs" }"#,
        )
        .expect("write the dependency manifest");
        fs::write(
            package.join("index.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = path.join(__dirname, 'plugins');\nfor (const name of fs.readdirSync(dir)) require(dir + '/' + name);\n",
        )
        .expect("write the dependency entry");
        fs::write(
            package.join("plugins/starter/package.json"),
            r#"{ "name": "starter" }"#,
        )
        .expect("write the plugin manifest");
        fs::write(
            package.join("plugins/starter/index.cjs"),
            "require('template-only-package');\n",
        )
        .expect("write the plugin module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "pack succeeded:\n{stderr}");
        assert!(stderr.contains("template-only-package"), "{stderr}");
        assert!(stderr.contains("cannot resolve"), "{stderr}");
    }

    #[test]
    fn an_unanalyzed_dependency_dynamic_load_includes_package_runtime_files() {
        let directory = TempDir::new("package-runtime-fallback");
        let project = directory.path().join("project");
        let package = project.join("node_modules/widget");
        fs::create_dir_all(package.join("rules/one")).expect("create rule directory");
        fs::create_dir_all(package.join("tests")).expect("create test directory");
        fs::create_dir_all(package.join("docs")).expect("create docs directory");
        fs::create_dir_all(package.join("types")).expect("create types directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('widget');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "widget", "main": "index.cjs" }"#,
        )
        .expect("write the package manifest");
        fs::write(
            package.join("index.cjs"),
            "const name = process.argv[2];\nmodule.exports = () => import(`./rules/${name}/index.mjs`);\n",
        )
        .expect("write the package entry");
        fs::write(
            package.join("rules/one/index.mjs"),
            "import { helper } from './helper.mjs';\nexport default helper;\n",
        )
        .expect("write the dynamically loaded rule");
        fs::write(
            package.join("rules/one/helper.mjs"),
            "export const helper = 1;\n",
        )
        .expect("write the rule helper");
        fs::write(package.join("rules/one/README.md"), "docs\n").expect("write rule docs");
        fs::write(
            package.join("tests/rule.test.cjs"),
            "require('missing-test-package');\n",
        )
        .expect("write the package test");
        fs::write(
            package.join("docs/example.mjs"),
            "import 'missing-doc-package';\n",
        )
        .expect("write the package docs");
        fs::write(
            package.join("types/index.d.ts"),
            "export type Rule = string;\n",
        )
        .expect("write package declarations");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(
            stderr.contains("including the runtime files of package"),
            "{stderr}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for path in [
            "/app/node_modules/widget/rules/one/index.mjs",
            "/app/node_modules/widget/rules/one/helper.mjs",
        ] {
            assert!(paths.contains(&path), "{path} was not packed: {paths:?}");
        }
        for path in [
            "/app/node_modules/widget/tests/rule.test.cjs",
            "/app/node_modules/widget/docs/example.mjs",
            "/app/node_modules/widget/rules/one/README.md",
            "/app/node_modules/widget/types/index.d.ts",
        ] {
            assert!(!paths.contains(&path), "{path} was packed: {paths:?}");
        }
    }

    #[test]
    fn a_package_fallback_file_with_a_missing_dependency_warns_instead_of_failing() {
        let directory = TempDir::new("package-runtime-fallback-missing-dep");
        let project = directory.path().join("project");
        let package = project.join("node_modules/widget");
        fs::create_dir_all(&package).expect("create package directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('widget');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "widget", "main": "index.cjs" }"#,
        )
        .expect("write the package manifest");
        fs::write(
            package.join("index.cjs"),
            "const name = process.argv[2];\nmodule.exports = () => require('./rules/' + name + '.cjs');\n",
        )
        .expect("write the package entry");
        fs::write(
            package.join("unused.cjs"),
            "module.exports = require('missing-dep');\n",
        )
        .expect("write an unused package file with a missing dependency");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(
            stderr.contains("optional dependency `missing-dep` is missing"),
            "{stderr}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/widget/unused.cjs")
        );
    }

    #[test]
    fn yargs_command_dir_is_packed_without_include() {
        let directory = TempDir::new("yargs-command-dir");
        let project = directory.path().join("project");
        let package = project.join("node_modules/tool");
        fs::create_dir_all(package.join("commands")).expect("create tool commands directory");
        fs::create_dir_all(project.join("node_modules/yargs")).expect("create yargs directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('tool');\n").expect("write entry");
        fs::write(
            project.join("node_modules/yargs/package.json"),
            r#"{ "name": "yargs", "main": "index.js" }"#,
        )
        .expect("write yargs manifest");
        fs::write(
            project.join("node_modules/yargs/index.js"),
            "module.exports = { commandDir() {} };\n",
        )
        .expect("write yargs stub");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "main": "cli.js" }"#,
        )
        .expect("write tool manifest");
        fs::write(
            package.join("cli.js"),
            "const yargs = require('yargs');\nyargs.commandDir('commands');\n",
        )
        .expect("write tool entry");
        fs::write(
            package.join("commands/list.js"),
            "module.exports = { command: 'list' };\n",
        )
        .expect("write command module");
        fs::write(package.join("commands/NOTES.md"), "docs\n").expect("write command notes");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            paths.contains(&"/app/node_modules/tool/commands/list.js"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"/app/node_modules/tool/commands/NOTES.md"),
            "{paths:?}"
        );
    }

    #[test]
    fn node_gyp_build_packs_only_the_matching_prebuild_tuple() {
        let directory = TempDir::new("node-gyp-build-prebuild");
        let project = directory.path().join("project");
        let package = project.join("node_modules/widget");
        let platform = if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(target_os = "windows") {
            "win32"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "x86_64") {
            "x64"
        } else if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            panic!("unsupported test architecture");
        };
        let matching = package.join(format!("prebuilds/{platform}-{arch}"));
        let other = package.join(format!(
            "prebuilds/{}-{arch}",
            if platform == "win32" {
                "linux"
            } else {
                "win32"
            }
        ));
        fs::create_dir_all(&matching).expect("create matching prebuild directory");
        fs::create_dir_all(&other).expect("create other prebuild directory");
        fs::create_dir_all(project.join("node_modules/node-gyp-build"))
            .expect("create node-gyp-build directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('widget');\n").expect("write entry");
        fs::write(
            project.join("node_modules/node-gyp-build/package.json"),
            r#"{ "name": "node-gyp-build", "main": "index.js" }"#,
        )
        .expect("write node-gyp-build manifest");
        fs::write(
            project.join("node_modules/node-gyp-build/index.js"),
            "module.exports = (dir) => dir;\n",
        )
        .expect("write node-gyp-build stub");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "widget", "main": "index.cjs" }"#,
        )
        .expect("write widget manifest");
        fs::write(
            package.join("index.cjs"),
            "module.exports = require('node-gyp-build')(__dirname);\n",
        )
        .expect("write widget entry");
        fs::write(matching.join("node.napi.node"), b"matching prebuild")
            .expect("write matching prebuild");
        fs::write(other.join("node.napi.node"), b"other prebuild").expect("write other prebuild");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("node-gyp-build"), "{stderr}");
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        let expected =
            format!("/app/node_modules/widget/prebuilds/{platform}-{arch}/node.napi.node");
        assert!(paths.contains(&expected.as_str()), "{paths:?}");
        assert!(
            !paths
                .iter()
                .any(|path| path.contains("win32-") && platform != "win32")
                && !paths
                    .iter()
                    .any(|path| path.contains("linux-") && platform != "linux"),
            "{paths:?}"
        );
    }

    #[test]
    fn a_type_script_umd_factory_wrapper_packs_its_factory_requires() {
        let directory = TempDir::new("typescript-umd-factory");
        let project = directory.path().join("project");
        let package = project.join("node_modules/jsonc-parser");
        fs::create_dir_all(package.join("lib/umd/impl")).expect("create package directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "console.log(require('jsonc-parser').format('{}'));\n",
        )
        .expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "jsonc-parser", "main": "lib/umd/main.js" }"#,
        )
        .expect("write the package manifest");
        fs::write(
            package.join("lib/umd/main.js"),
            "(function (factory) {\n\
               if (typeof module === 'object' && typeof module.exports === 'object') {\n\
                 var v = factory(require, exports);\n\
                 if (v !== undefined) module.exports = v;\n\
               } else if (typeof define === 'function' && define.amd) {\n\
                 define(['require', 'exports', './impl/format', './impl/edit'], factory);\n\
               }\n\
             })(function (require, exports) {\n\
               'use strict';\n\
               const formatter = require('./impl/format');\n\
               const edit = require('./impl/edit');\n\
               exports.format = formatter.format;\n\
               exports.edit = edit;\n\
             });\n",
        )
        .expect("write the UMD package entry");
        fs::write(
            package.join("lib/umd/impl/format.js"),
            "exports.format = (value) => value;\n",
        )
        .expect("write the formatter");
        fs::write(
            package.join("lib/umd/impl/edit.js"),
            "exports.edit = () => {};\n",
        )
        .expect("write the editor");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("non-literal"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for path in [
            "/app/node_modules/jsonc-parser/lib/umd/impl/format.js",
            "/app/node_modules/jsonc-parser/lib/umd/impl/edit.js",
        ] {
            assert!(paths.contains(&path), "{path} was not packed: {paths:?}");
        }
    }

    #[test]
    fn a_bare_repl_require_selects_the_repl_builtin() {
        let directory = TempDir::new("bare-repl-builtin");
        let project = directory.path().join("project");
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "module.exports = require('repl');\n").expect("write entry");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest.capabilities.iter().any(|name| name == "repl"),
            "{:?}",
            pack.manifest.capabilities
        );
    }

    #[test]
    fn a_bare_http_common_require_selects_the_http_builtin() {
        let directory = TempDir::new("bare-http-common-builtin");
        let project = directory.path().join("project");
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "const common = require('_http_common');\n\
             const nodeCommon = require('node:_http_common');\n\
             module.exports = [common, nodeCommon];\n",
        )
        .expect("write entry");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest.capabilities.iter().any(|name| name == "http"),
            "{:?}",
            pack.manifest.capabilities
        );
    }

    #[test]
    fn a_bare_unsupported_node_builtin_does_not_suggest_allow_missing() {
        let directory = TempDir::new("bare-unsupported-builtin");
        let project = directory.path().join("project");
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('wasi');\n").expect("write entry");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{stderr}");
        assert!(
            stderr.contains("unsupported Node.js builtin `wasi`"),
            "{stderr}"
        );
        assert!(!stderr.contains("--allow-missing"), "{stderr}");
    }

    #[test]
    fn a_computed_module_load_packs_only_its_literal_extension() {
        let directory = TempDir::new("computed-module-directory");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("lib/formatters")).expect("create formatter directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(
            &entry,
            "const path = require('node:path');\n\
             const { pathToFileURL } = require('node:url');\n\
             async function load(name) {\n\
               let formatterPath = path.resolve(process.cwd(), name);\n\
               formatterPath = path.resolve(__dirname, 'lib', 'formatters', `${name}.js`);\n\
               return import(pathToFileURL(formatterPath));\n\
             }\n\
             console.log(load);\n",
        )
        .expect("write entry loading a computed formatter path");
        fs::write(
            project.join("lib/formatters/stylish.js"),
            "module.exports = () => '';\n",
        )
        .expect("write shipped formatter");
        fs::write(project.join("lib/formatters/meta.json"), "[]\n")
            .expect("write formatter metadata");
        fs::write(project.join("lib/formatters/notes.txt"), "not a module\n")
            .expect("write unrelated file");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("non-literal argument"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            paths.contains(&"/app/lib/formatters/stylish.js"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"/app/lib/formatters/meta.json"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"/app/lib/formatters/notes.txt"),
            "{paths:?}"
        );
    }

    #[test]
    fn a_scanned_directory_above_the_project_root_is_left_out() {
        let directory = TempDir::new("scanned-outside");
        let project = directory.path().join("project");
        fs::create_dir_all(&project).expect("create the project");
        fs::create_dir(directory.path().join("external")).expect("create the outside directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "scanned-outside" }"#,
        )
        .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconsole.log(fs.readdirSync(__dirname + '/../external'));\n",
        )
        .expect("write entry scanning an outside directory");
        fs::write(
            directory.path().join("external/plugin.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write the outside module");

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("is outside the project root"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("external")),
            "outside module was packed"
        );
    }

    #[test]
    fn a_scanned_root_or_unrelated_readdir_is_left_out() {
        let directory = TempDir::new("scanned-bounded");
        let project = directory.path().join("project");
        for path in ["plugins", "lookalike", "vendor", "node_modules/dep"] {
            fs::create_dir_all(project.join(path)).expect("create fixture directory");
        }
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\n\
             const scanner = { readdirSync: () => [] };\n\
             scanner.readdirSync(__dirname + '/lookalike');\n\
             fs.readdirSync(__dirname);\n\
             fs.readdirSync(__dirname + '/node_modules');\n\
             fs.readdirSync(__dirname + '/vendor');\n\
             console.log(fs.readdirSync(__dirname + '/plugins'));\n",
        )
        .expect("write entry scanning several directories");
        for (path, source) in [
            ("plugins/plugin.cjs", "module.exports = 42;\n"),
            ("root-only.cjs", "module.exports = 'root';\n"),
            ("lookalike/lookalike.cjs", "module.exports = 'lookalike';\n"),
            ("vendor/package.json", r#"{ "name": "vendor" }"#),
            ("vendor/extra.cjs", "module.exports = 'vendor';\n"),
            ("node_modules/dep/index.js", "module.exports = 'dep';\n"),
        ] {
            fs::write(project.join(path), source).expect("write fixture file");
        }

        fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("is the project root, a package root, node_modules, or a symlink"),
            "{stderr}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(paths.contains(&"/app/plugins/plugin.cjs"), "{paths:?}");
        for path in [
            "/app/root-only.cjs",
            "/app/lookalike/lookalike.cjs",
            "/app/vendor/extra.cjs",
            "/app/node_modules/dep/index.js",
        ] {
            assert!(!paths.contains(&path), "{path} was packed: {paths:?}");
        }
    }

    #[test]
    fn custom_conditions_select_the_export_target() {
        let directory = TempDir::new("custom-conditions");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("node_modules/pkg")).expect("create package");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('pkg');\n").expect("write entry");
        fs::write(
            project.join("node_modules/pkg/package.json"),
            r#"{ "exports": { ".": { "custom": "./custom.js", "default": "./default.js" } } }"#,
        )
        .expect("write package exports");
        fs::write(
            project.join("node_modules/pkg/custom.js"),
            "module.exports = 'custom';\n",
        )
        .expect("write custom target");
        fs::write(
            project.join("node_modules/pkg/default.js"),
            "module.exports = 'default';\n",
        )
        .expect("write default target");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--conditions",
                "custom",
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.conditions, vec!["custom".to_owned()]);
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/pkg/custom.js"),
            "{:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/pkg/default.js"),
            "packed the default condition"
        );
    }

    #[test]
    fn a_symlinked_package_manifest_is_packed() {
        let directory = TempDir::new("symlinked-package-manifest");
        let project = directory.path().join("project");
        let package = directory.path().join("packages/linked");
        fs::create_dir_all(&project).expect("create project directory");
        fs::create_dir_all(&package).expect("create linked package");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.mjs");
        fs::write(&entry, "import 'linked';\n").expect("write ESM entry");
        fs::write(package.join("package.json"), r#"{ "type": "module" }"#)
            .expect("write linked manifest");
        fs::write(package.join("index.js"), "export const value = 1;\n")
            .expect("write linked module");
        fs::create_dir(project.join("node_modules")).expect("create node_modules");
        std::os::unix::fs::symlink(&package, project.join("node_modules/linked"))
            .expect("link the package into node_modules");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/linked/package.json"),
            "missing linked manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_directory_manifest_with_an_escaping_main_is_packed() {
        let directory = TempDir::new("escaping-directory-main");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "require('./lib');\n").expect("write entry");
        fs::create_dir(directory.path().join("lib")).expect("create lib");
        fs::write(
            directory.path().join("lib/package.json"),
            r#"{ "main": "../shared/entry.js" }"#,
        )
        .expect("write directory manifest");
        fs::create_dir(directory.path().join("shared")).expect("create shared");
        fs::write(
            directory.path().join("shared/entry.js"),
            "module.exports = 1;\n",
        )
        .expect("write main module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/package.json"),
            "missing directory manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_nested_target_manifest_is_packed() {
        let directory = TempDir::new("nested-target-manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(&entry, "import './lib/target/x.js';\n").expect("write ESM entry");
        let nested = directory.path().join("lib/target");
        fs::create_dir_all(&nested).expect("create nested target directory");
        fs::write(nested.join("package.json"), r#"{ "type": "module" }"#)
            .expect("write nested manifest");
        fs::write(nested.join("x.js"), "export const x = 1;\n").expect("write ESM module");

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/target/package.json"),
            "missing nested manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn finite_conditional_require_is_complete_in_strict_mode() {
        let directory = TempDir::new("finite-conditional-require");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            r"
const loadBuiltin = require;
const networkModule = 'node:dns';
module.exports = function loadSystemModule(networkEnabled) {
  var selected = networkEnabled ? networkModule : 'node:os';
  return loadBuiltin(selected);
};
",
        )
        .expect("write conditional require entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities", "--strict"],
        );
        assert!(
            result.status.success(),
            "strict capability listing failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        assert!(
            listed.lines().any(|line| line.starts_with("dns ")),
            "{listed}"
        );
        assert!(
            listed.lines().any(|line| line.starts_with("os ")),
            "{listed}"
        );
        assert!(
            !String::from_utf8_lossy(&result.stderr).contains("non-literal argument"),
            "unexpected warning: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn truly_dynamic_require_remains_a_strict_error() {
        let directory = TempDir::new("dynamic-require-strict");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const selected = process.argv[2];\nrequire(selected);\n",
        )
        .expect("write dynamic require entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities", "--strict"],
        );
        assert!(
            !result.status.success(),
            "dynamic require passed strict mode"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("non-literal argument cannot be analyzed"),
            "{error}"
        );
        assert!(
            error.contains("--strict turns this warning into an error"),
            "{error}"
        );
    }

    #[test]
    fn dgram_is_a_selectable_capability() {
        let directory = TempDir::new("dgram-capability");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const dgram = require('dgram');\nconsole.log(typeof dgram.createSocket);\n",
        )
        .expect("write entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let listed = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
        assert!(
            listed.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let output = String::from_utf8_lossy(&listed.stdout);
        assert!(
            output.lines().any(|line| line.starts_with("dgram ")),
            "missing dgram:\n{output}"
        );
        assert!(
            output.lines().any(|line| line.starts_with("events ")),
            "missing dgram's events dependency:\n{output}"
        );

        let removed = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--list-capabilities", "--without", "dgram"],
        );
        assert!(removed.status.success(), "{removed:?}");
        let output = String::from_utf8_lossy(&removed.stdout);
        assert!(!output.lines().any(|line| line.starts_with("dgram ")));
        assert!(
            !output.lines().any(|line| line.starts_with("events ")),
            "kept dgram's otherwise-unused dependency:\n{output}"
        );

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let packed_output = directory.path().join("without-dgram");
        let packed_output_arg = packed_output.to_str().expect("packed output path is UTF-8");
        let packed = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--without", "dgram", "--output", packed_output_arg],
        );
        assert!(
            packed.status.success(),
            "pack with --without dgram failed:\n{}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&packed_output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.capabilities, capability_names(&removed));
        assert!(
            !pack
                .manifest
                .capabilities
                .iter()
                .any(|name| name == "dgram")
        );
        assert!(
            !pack
                .manifest
                .capabilities
                .iter()
                .any(|name| name == "events")
        );
    }

    #[test]
    fn events_and_stream_capabilities_omit_public_async_hooks() {
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        for (name, source) in [
            (
                "events",
                "const { EventEmitterAsyncResource } = require('events');\n\
                 new EventEmitterAsyncResource('test');\n",
            ),
            (
                "stream",
                "const { Readable, finished } = require('stream');\n\
                 finished(Readable.from(['ok']), () => {});\n",
            ),
        ] {
            let directory = TempDir::new(&format!("{name}-async-hooks-capability"));
            let entry = directory.path().join("main.js");
            fs::write(&entry, source).expect("write entry");

            let listed = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
            assert!(
                listed.status.success(),
                "{name}: capability listing failed:\n{}",
                String::from_utf8_lossy(&listed.stderr)
            );
            let output = String::from_utf8_lossy(&listed.stdout);
            assert!(
                !output.lines().any(|line| line.starts_with("async_hooks ")),
                "{name}: closure pulled public async_hooks:\n{output}"
            );

            fake_link_kit(
                &directory.path().join("link-kit"),
                env!("CARGO_PKG_VERSION"),
            );
            let packed_output = directory.path().join("packed");
            let packed_output_arg = packed_output.to_str().expect("output path is UTF-8");
            let packed = run_pack(
                cli,
                directory.path(),
                &entry,
                &["--output", packed_output_arg],
            );
            assert!(
                packed.status.success(),
                "{name}: packing failed:\n{}",
                String::from_utf8_lossy(&packed.stderr)
            );
            let pack = thinpack_pack::read_from_executable(&packed_output)
                .expect("read packed executable")
                .expect("packed payload");
            assert!(
                !pack
                    .manifest
                    .capabilities
                    .iter()
                    .any(|capability| capability == "async_hooks"),
                "{name}: manifest pulled public async_hooks: {:?}",
                pack.manifest.capabilities
            );
        }
    }

    #[test]
    fn auto_detected_globals_are_listed_and_packed() {
        let directory = TempDir::new("auto-detected-globals");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let cases = [
            (
                "performance",
                "console.log(performance.now() >= 0 ? 'performance-ok' : 'bad');\n",
                "perf_hooks",
            ),
            (
                "crypto",
                "console.log(crypto.randomUUID().length === 36 ? 'crypto-ok' : 'bad');\n",
                "crypto",
            ),
            (
                "readable-stream",
                "const stream = new ReadableStream({ start(controller) { controller.close(); } });\n\
                 console.log(stream.locked ? 'bad' : 'stream-ok');\n",
                "stream",
            ),
            (
                "message-channel",
                "const channel = new MessageChannel();\n\
                 channel.port1.close();\n\
                 channel.port2.close();\n\
                 console.log('message-channel-ok');\n",
                "worker_threads",
            ),
            (
                "buffer",
                "console.log(Buffer.from('ok').toString());\n",
                "buffer",
            ),
        ];

        for (name, source, capability) in cases {
            let app = directory.path().join(name);
            fs::create_dir(&app).expect("create app directory");
            let entry = app.join("main.js");
            let output = app.join("packed-app");
            fake_link_kit(&app.join("link-kit"), env!("CARGO_PKG_VERSION"));
            fs::write(&entry, source).expect("write app entry");

            let listed = run_pack(cli, &app, &entry, &["--list-capabilities"]);
            assert!(
                listed.status.success(),
                "{name}: capability listing failed:\n{}",
                String::from_utf8_lossy(&listed.stderr)
            );
            let listed_names = capability_names(&listed);
            assert!(
                listed_names.iter().any(|module| module == capability),
                "{name}: missing {capability}: {listed_names:?}"
            );

            let output_arg = output.to_str().expect("packed output path is UTF-8");
            let packed = run_pack(cli, &app, &entry, &["--output", output_arg]);
            assert!(
                packed.status.success(),
                "{name}: packing failed:\n{}",
                String::from_utf8_lossy(&packed.stderr)
            );
            let pack = thinpack_pack::read_from_executable(&output)
                .expect("read packed executable")
                .expect("packed payload");
            assert!(
                pack.manifest
                    .capabilities
                    .iter()
                    .any(|module| module == capability),
                "{name}: manifest is missing {capability}: {:?}",
                pack.manifest.capabilities
            );
        }
    }

    #[test]
    fn compression_modes_pack_and_decode() {
        let directory = TempDir::new("compression-modes");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "console.log('compression-ok');\n").expect("write app entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let output_arg = output.to_str().expect("packed output path is UTF-8");

        for (mode, expected_compression) in [
            ("fast", thinpack_pack::Compression::ChunkedBrotli as u8),
            ("balanced", thinpack_pack::Compression::ChunkedBrotli as u8),
            ("max", thinpack_pack::Compression::Brotli as u8),
        ] {
            let packed = run_pack(
                cli,
                directory.path(),
                &entry,
                &["--compression", mode, "--output", output_arg],
            );
            assert!(
                packed.status.success(),
                "--compression {mode} failed:\n{}",
                String::from_utf8_lossy(&packed.stderr)
            );
            assert_eq!(
                executable_compression(&output),
                expected_compression,
                "{mode}"
            );

            let pack = thinpack_pack::read_from_executable(&output)
                .expect("decode packed executable")
                .expect("packed payload");
            let packed_entry = pack
                .manifest
                .files
                .iter()
                .find(|file| file.path == "/app/main.js")
                .expect("packed entry");
            assert_eq!(
                pack.slice_of(packed_entry).as_deref(),
                Some(b"console.log('compression-ok');\n".as_slice()),
                "{mode}"
            );
        }

        let invalid_output = directory.path().join("invalid-compression");
        let invalid_output_arg = invalid_output
            .to_str()
            .expect("packed output path is UTF-8");
        let invalid = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--compression", "invalid", "--output", invalid_output_arg],
        );
        assert_eq!(invalid.status.code(), Some(2));
        let error = String::from_utf8_lossy(&invalid.stderr);
        assert!(
            error.contains("invalid value 'invalid' for '--compression"),
            "{error}"
        );
        assert!(!invalid_output.exists());
    }

    #[test]
    fn oversized_payloads_are_rejected_before_compression_in_every_mode() {
        let directory = TempDir::new("oversized-payload");
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write app entry");
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let output = root.join("packed-app");
        let output_arg = output.to_str().expect("packed output path is UTF-8");

        let cases = [
            ("fast", thinpack_pack::MAX_CHUNKED_BLOB_LEN, "1 GiB"),
            ("balanced", thinpack_pack::MAX_CHUNKED_BLOB_LEN, "1 GiB"),
            ("max", thinpack_pack::MAX_BLOB_LEN, "256 MiB"),
        ];
        for (mode, limit, label) in cases {
            let oversized_len = limit + 1;
            let asset = root.join(format!("oversized-{mode}.bin"));
            let file = fs::File::create(&asset).expect("create sparse asset");
            file.set_len(oversized_len).expect("size sparse asset");
            drop(file);
            let asset_arg = format!("oversized=oversized-{mode}.bin");
            let packed = run_pack(
                cli,
                root,
                &entry,
                &[
                    "--compression",
                    mode,
                    "--asset",
                    &asset_arg,
                    "--output",
                    output_arg,
                ],
            );
            let stderr = String::from_utf8_lossy(&packed.stderr);
            assert!(
                !packed.status.success(),
                "{mode}: packed oversized payload: {stderr}"
            );
            assert!(stderr.contains("payload blob length"), "{mode}: {stderr}");
            assert!(
                stderr.contains(&format!(
                    "payload blob length {oversized_len} exceeds the {limit} byte ({label}) limit"
                )),
                "{mode}: {stderr}"
            );
            assert!(
                !stderr.contains("compressing"),
                "{mode}: compressed before rejecting: {stderr}"
            );
            assert!(!output.exists(), "{mode}: wrote broken output");
        }
    }

    #[test]
    fn minimal_esm_is_packed_without_node_module() {
        let directory = TempDir::new("esm-without-node-module");
        let entry = directory.path().join("main.mjs");
        let output = directory.path().join("packed-esm");
        fs::write(
            &entry,
            "export const answer = 42;\n\
             console.log(answer === 42 ? 'esm-ok' : 'bad');\n",
        )
        .expect("write ESM entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let listed = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
        assert!(
            listed.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        assert!(
            !capability_names(&listed)
                .iter()
                .any(|module| module == "module"),
            "node:module was selected without an import:\n{}",
            String::from_utf8_lossy(&listed.stdout)
        );

        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output_arg = output.to_str().expect("packed output path is UTF-8");
        let packed = run_pack(cli, directory.path(), &entry, &["--output", output_arg]);
        assert!(
            packed.status.success(),
            "packing failed:\n{}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .capabilities
                .iter()
                .any(|module| module == "module"),
            "node:module was included: {:?}",
            pack.manifest.capabilities
        );
    }

    #[test]
    fn comma_delimited_with_accumulates_capabilities() {
        let directory = TempDir::new("comma-with");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--with",
                "zlib,os",
                "--with",
                "vm,worker_threads",
                "--with",
                "async_hooks",
            ],
        );
        assert!(
            result.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        for module in ["zlib", "os", "vm", "worker_threads", "async_hooks"] {
            assert!(
                listed
                    .lines()
                    .any(|line| line.starts_with(&format!("{module} "))),
                "missing {module}:\n{listed}"
            );
        }
    }

    #[test]
    fn comma_delimited_overrides_report_unknown_and_empty_names() {
        let directory = TempDir::new("comma-override-diagnostics");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let unknown_with = run_pack(
            cli,
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--with",
                "dns,unknown_with_module",
                "--with",
                "os",
            ],
        );
        assert!(!unknown_with.status.success());
        let error = String::from_utf8_lossy(&unknown_with.stderr);
        assert!(
            error.contains("unknown module") && error.contains("unknown_with_module"),
            "{error}"
        );
        assert!(!error.contains("dns,unknown_with_module"), "{error}");
        assert!(error.contains("thinpack capabilities"), "{error}");

        let unknown_without = run_pack(
            cli,
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--without",
                "unknown_without_module,dns",
                "--without",
                "os,ffi",
            ],
        );
        assert!(!unknown_without.status.success());
        let error = String::from_utf8_lossy(&unknown_without.stderr);
        assert!(
            error.contains("unknown module") && error.contains("unknown_without_module"),
            "{error}"
        );
        assert!(!error.contains("unknown_without_module,dns"), "{error}");
        assert!(error.contains("thinpack capabilities"), "{error}");

        for (option, value) in [("--with", "dns,,os"), ("--without", ",dns")] {
            let result = run_pack(
                cli,
                directory.path(),
                &entry,
                &["--list-capabilities", option, value],
            );
            assert!(
                !result.status.success(),
                "accepted empty item in {option} {value}"
            );
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains(option), "{error}");
            assert!(error.contains("empty module name"), "{error}");
            assert!(error.contains(value), "{error}");
        }
    }

    #[test]
    fn capabilities_command_lists_the_cli_catalog() {
        let directory = TempDir::new("capabilities-catalog");
        let result = run_cli(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &["capabilities"],
        );
        assert!(result.status.success());
        let listed = String::from_utf8_lossy(&result.stdout);
        let names: Vec<_> = listed.lines().collect();
        let expected: Vec<_> = thinpack_caps::MODULES
            .iter()
            .map(|module| module.name)
            .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn help_documents_module_overrides_and_allow_missing() {
        let directory = TempDir::new("help");
        let result = run_cli(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &["--help"],
        );
        assert!(result.status.success(), "{result:?}");
        let help = String::from_utf8_lossy(&result.stdout);
        assert!(
            help.contains("`--with` adds built-in capability modules and `--without` removes them"),
            "{help}"
        );
        assert!(
            help.contains("`--allow-missing` packs without the named missing packages"),
            "{help}"
        );
        assert!(
            help.contains("`--root <path>` selects the project root explicitly"),
            "{help}"
        );
    }

    #[test]
    fn pack_output_stays_quiet_with_the_adjacent_link_kit() {
        let directory = TempDir::new("pack-output");
        let entry = directory.path().join("main.js");
        let output = directory.path().join("packed-app");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(result.status.success(), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        if cfg!(target_os = "macos") {
            assert!(
                stderr.starts_with("thinpack: linking executable for"),
                "{stderr}"
            );
        } else {
            assert!(stderr.is_empty(), "{result:?}");
        }
    }

    #[test]
    fn pack_reports_large_payload_progress_on_stderr_only() {
        let directory = TempDir::new("pack-progress");
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").unwrap();
        fs::write(root.join("asset.bin"), vec![0; 1024 * 1024]).unwrap();
        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--asset", "large=asset.bin", "-o", "packed-app"],
        );
        assert!(result.status.success(), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.starts_with("thinpack: compressing "), "{stderr}");
        assert!(stderr.contains("thinpack: compressed "), "{stderr}");
        assert!(stderr.contains(" bytes in "), "{stderr}");
        if cfg!(target_os = "macos") {
            assert!(
                stderr.contains("thinpack: linking executable for"),
                "{stderr}"
            );
        } else {
            assert!(!stderr.contains("linking"), "{stderr}");
        }
    }

    #[test]
    fn pack_explains_a_runtime_cache_miss_and_reports_link_time() {
        if cfg!(target_os = "macos") {
            return;
        }
        let directory = TempDir::new("runtime-cache-miss");
        let root = directory.path();
        let cli = copy_cli(&directory);
        let entry = root.join("main.js");
        let output = root.join("packed-app");
        let roots = thinpack_caps::baseline()
            .map(|module| module.name.to_owned())
            .collect::<Vec<_>>();
        let mut modules =
            thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
        modules.sort_unstable_by_key(|module| module.registration_order);
        let capabilities: Vec<&str> = modules.into_iter().map(|module| module.name).collect();
        fake_link_kit_with(
            &root.join("link-kit"),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &capabilities,
            true,
        );
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack_raw(
            &cli,
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(result.status.success(), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("thinpack: runtime cache miss for "),
            "{stderr}"
        );
        assert!(
            stderr.contains("-capability closure; linking runtime for "),
            "{stderr}"
        );
        assert!(stderr.contains("thinpack: linked runtime for "), "{stderr}");
        assert!(stderr.contains(" in "), "{stderr}");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn pack_reuses_cached_runtime_when_linker_outputs_writable_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = TempDir::new("runtime-cache-permissive-mode");
        let root = directory.path();
        let cli = copy_cli(&directory);
        let entry = root.join("main.js");
        let output = root.join("packed-app");
        let roots = thinpack_caps::baseline()
            .map(|module| module.name.to_owned())
            .collect::<Vec<_>>();
        let mut modules =
            thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
        modules.sort_unstable_by_key(|module| module.registration_order);
        let capabilities: Vec<&str> = modules.into_iter().map(|module| module.name).collect();
        let hash = thinpack_caps::capabilities_hash(&capabilities);
        fake_link_kit_with(
            &root.join("link-kit"),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &capabilities,
            true,
        );
        // Simulate a linker running under a permissive umask (0002 / 0000).
        write_executable_fixture(
            &root.join("host/bin/lld"),
            r#"#!/bin/sh
set -eu
kit=$PWD
output=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      output=$2
      shift 2
      ;;
    *) shift ;;
  esac
done
[ -n "$output" ] || exit 4
printf 'bare\n' >> "$kit/link.log"
/bin/cp "$kit/runtime-template" "$output"
/bin/chmod 777 "$output"
"#,
        );
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let args = ["--output", output.to_str().expect("output path is UTF-8")];

        let first = run_pack_raw(&cli, root, &entry, &args);
        assert!(first.status.success(), "{first:?}");
        let first_stderr = String::from_utf8_lossy(&first.stderr);
        assert!(
            first_stderr.contains("thinpack: runtime cache miss for "),
            "{first_stderr}"
        );

        let cached = selected_runtime_path(&root.join("cache"), &"a".repeat(64), hash);
        assert_eq!(
            fs::symlink_metadata(&cached)
                .expect("cached runtime metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(cached.with_file_name("runtime.lock"))
                .expect("runtime lock metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let second = run_pack_raw(&cli, root, &entry, &args);
        assert!(second.status.success(), "{second:?}");
        let second_stderr = String::from_utf8_lossy(&second.stderr);
        assert!(
            !second_stderr.contains("runtime cache miss")
                && !second_stderr.contains("linking runtime"),
            "{second_stderr}"
        );
        assert_eq!(
            fs::read_to_string(root.join("link-kit/link.log")).expect("linker log"),
            "bare\n"
        );
    }

    #[test]
    fn pack_does_not_fall_back_to_a_sibling_runtime() {
        let directory = TempDir::new("pack-no-sibling-runtime-fallback");
        let root = directory.path();
        let cli = copy_cli(&directory);
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let modules = all_capability_names()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let names = modules.iter().map(String::as_str).collect::<Vec<_>>();
        fake_runtime(
            &cli.with_file_name("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &modules,
            thinpack_caps::capabilities_hash(&names),
            thinpack_pack::TEMPLATE_API,
        );
        let result = run_pack_raw(&cli, root, &entry, &[]);
        assert!(!result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cannot open link kit"));
    }

    #[test]
    fn cross_pack_uses_an_explicit_target_kit_and_host_linker() {
        let directory = TempDir::new("cross-pack-explicit-kit");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("macos-kit");
        write_fake_kit_manifest(
            &kit,
            &"c".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            "aarch64-apple-darwin",
        );
        let output = root.join("packed-macos");
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--target",
                "aarch64-apple-darwin",
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "cross pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(output.is_file(), "cross pack wrote no executable");
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "payload\n"
        );
    }

    #[test]
    fn cross_pack_infers_the_target_from_an_explicit_kit() {
        let directory = TempDir::new("cross-pack-inferred-target");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("macos-kit");
        write_fake_kit_manifest(
            &kit,
            &"d".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            "aarch64-apple-darwin",
        );
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
                "--output",
                "packed-macos",
            ],
        );
        assert!(
            result.status.success(),
            "cross pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "payload\n"
        );
    }

    #[test]
    fn cross_pack_caches_a_target_runtime_without_executing_it() {
        let directory = TempDir::new("cross-pack-cached-target");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("arm-kit");
        let kit_id = "2".repeat(64);
        let (target, architecture) = cross_elf_target();
        write_fake_kit_manifest(
            &kit,
            &kit_id,
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            target,
        );
        let runtime = elf_object(architecture);
        fs::write(kit.join("runtime-template"), &runtime).expect("write synthetic runtime");
        let args = [
            "--target",
            target,
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            "packed-arm",
        ];
        let result = run_pack(&cli, root, &entry, &args);
        assert!(
            result.status.success(),
            "cross pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = root.join("packed-arm");
        let manifest = thinpack_pack::read_manifest_from_executable(&output)
            .expect("read cross artifact")
            .expect("cross artifact carries a payload");
        assert_eq!(manifest.entry, "/app/main.js");
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "bare\n"
        );
        let cache = root.join("cache");
        let [cached] = fs::read_dir(cache.join("link-kits").join(&kit_id))
            .expect("kit cache directory")
            .map(|entry| entry.expect("cache entry").path().join("thinpack-rt"))
            .collect::<Vec<_>>()
            .try_into()
            .expect("one cached target runtime");
        assert!(cached.is_file(), "{}", cached.display());
        let metadata: serde_json::Value = serde_json::from_slice(
            &fs::read(cached.with_file_name("meta.json")).expect("read cache metadata"),
        )
        .expect("decode cache metadata");
        assert_eq!(metadata["target"], target);

        let second = run_pack(&cli, root, &entry, &args);
        assert!(
            second.status.success(),
            "cached cross pack failed: {}",
            String::from_utf8_lossy(&second.stderr)
        );
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "bare\n",
            "a cached cross runtime must not invoke the host linker again"
        );
    }

    #[test]
    fn cross_pack_musl_kit_falls_back_to_host_lld() {
        let directory = TempDir::new("cross-pack-musl-fallback");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("musl-kit");
        let (target, architecture) = cross_musl_target();
        write_fake_kit_manifest_with_linker(
            &kit,
            &"3".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            target,
            "gnu-ld",
        );
        fs::write(kit.join("runtime-template"), elf_object(architecture))
            .expect("write synthetic runtime");
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--target",
                target,
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
                "--output",
                "packed-musl",
            ],
        );
        assert!(
            result.status.success(),
            "cross musl pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "bare\n"
        );
    }

    #[test]
    fn cross_pack_finds_a_target_kit_in_link_kits() {
        let directory = TempDir::new("cross-pack-sibling-kits");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let target = cross_darwin_target();
        let kit = root.join("link-kits").join(target);
        write_fake_kit_manifest(
            &kit,
            &"e".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            target,
        );
        let result = run_pack(
            &cli,
            root,
            &entry,
            &["--target", target, "--output", "packed-macos"],
        );
        assert!(
            result.status.success(),
            "cross pack failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            fs::read_to_string(kit.join("link.log")).expect("linker log"),
            "payload\n"
        );
    }

    #[test]
    fn cross_pack_rejects_malformed_macho_output() {
        let directory = TempDir::new("cross-pack-malformed-macho");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("macos-kit");
        write_fake_kit_manifest(
            &kit,
            &"7".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            "aarch64-apple-darwin",
        );
        fs::remove_file(kit.join("macho-header")).expect("remove fake Mach-O header");
        let output = root.join("packed-macos");
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--target",
                "aarch64-apple-darwin",
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("cannot parse linked binary"), "{stderr}");
        assert!(!output.exists(), "wrote an unvalidated cross artifact");
    }

    #[test]
    fn cross_pack_rejects_a_kit_for_another_target() {
        let directory = TempDir::new("cross-pack-target-mismatch");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        write_fake_host_linker(root);
        let kit = root.join("macos-kit");
        write_fake_kit_manifest(
            &kit,
            &"f".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            "aarch64-apple-darwin",
        );
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--target",
                "x86_64-unknown-linux-gnu",
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
            ],
        );
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("unsupported link kit target"), "{stderr}");
        assert!(!kit.join("link.log").exists(), "linked with mismatched kit");
    }

    #[test]
    fn cross_pack_explains_a_missing_host_linker() {
        let directory = TempDir::new("cross-pack-missing-host-linker");
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let kit = root.join("macos-kit");
        write_fake_kit_manifest(
            &kit,
            &"1".repeat(64),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            true,
            "aarch64-apple-darwin",
        );
        let result = run_pack(
            &cli,
            root,
            &entry,
            &[
                "--target",
                "aarch64-apple-darwin",
                "--link-kit",
                kit.to_str().expect("kit path is UTF-8"),
            ],
        );
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("cannot open host linker tool"), "{stderr}");
    }

    #[test]
    fn removed_pack_overrides_are_rejected() {
        let directory = TempDir::new("pack-template-option-rejected");
        let cli = copy_cli(&directory);
        let entry = directory.path().join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let legacy_runtime = directory.path().join("thinpack-rt");
        fs::write(&legacy_runtime, "legacy runtime\n").expect("write legacy runtime");
        let result = run_pack(
            &cli,
            directory.path(),
            &entry,
            &["--template", legacy_runtime.to_str().unwrap()],
        );
        assert_eq!(result.status.code(), Some(2), "accepted --template");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("unexpected argument '--template'"),
            "unexpected --template error: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let entry_arg = entry.to_str().unwrap();
        for subcommand in [
            vec!["run", entry_arg, "--link-kit", "unused"],
            vec!["warm-cache", entry_arg, "--link-kit", "unused"],
            vec!["run", entry_arg, "--target", "unused"],
            vec!["warm-cache", entry_arg, "--target", "unused"],
        ] {
            let result = run_cli(&cli, directory.path(), &subcommand);
            assert_eq!(result.status.code(), Some(2), "accepted {subcommand:?}");
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(stderr.contains("unexpected argument"), "{stderr}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quickjs_darwin_distribution_pack_links_only_the_payload() {
        let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-pack");
        assert_eq!(
            fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log"),
            "payload\n",
            "cold QuickJS pack should invoke the linker once with a payload"
        );
        assert!(
            !fixture.link_cache().exists(),
            "cold distribution pack populated the link cache"
        );

        let observed = fs::read(fixture.kit.join("observed-payload"))
            .expect("read payload passed to fake linker");
        let artifact = fs::read(&fixture.output).expect("read fake linker output");
        let trailer = &artifact[artifact.len() - thinpack_pack::TRAILER_LEN..];
        let payload_len = u64::from_le_bytes(trailer[..8].try_into().expect("payload length"));
        assert_eq!(usize::try_from(payload_len).unwrap(), observed.len());
        let payload_start = artifact.len() - thinpack_pack::TRAILER_LEN - observed.len();
        assert_eq!(
            &artifact[payload_start..payload_start + observed.len()],
            observed,
            "fake linker altered the exact payload"
        );
        let payload = thinpack_pack::Pack::read(&observed).expect("decode payload");
        assert_eq!(payload.manifest.entry, "/app/main.cjs");
        assert_eq!(
            payload.manifest.template.capabilities_hash,
            fixture.capabilities_hash
        );
        assert_eq!(
            payload.manifest.template.backend,
            thinpack_pack::Backend::QuickJs
        );
        let artifact_pack = thinpack_pack::read_from_executable(&fixture.output)
            .expect("read fake Mach-O artifact")
            .expect("trailer-bearing artifact payload");
        assert_eq!(artifact_pack.manifest.entry, payload.manifest.entry);
        assert_eq!(
            artifact_pack.read_range(0..artifact_pack.blob_len()),
            payload.read_range(0..payload.blob_len()),
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quickjs_darwin_distribution_warm_cache_makes_one_deferred_bare_link() {
        let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-warm-cache");
        fixture.assert_warm_cache();
        assert_eq!(
            fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log after warm"),
            "payload\nbare\n",
            "warm-cache should make one deferred bare link"
        );
        assert!(
            fixture.link_cache().join("thinpack-rt").is_file(),
            "warm-cache did not store the standalone runtime"
        );
        fs::remove_dir_all(&fixture.kit).expect("remove distribution kit after warming");
        fixture.assert_warm_cache();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_darwin_kit_does_not_invoke_its_linker() {
        let directory = TempDir::new("darwin-invalid-kit");
        let entry = directory.path().join("main.cjs");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let kit = directory.path().join("link-kit");
        write_fake_darwin_kit_for_target(
            &kit,
            &"e".repeat(64),
            &all_capability_names(),
            0,
            "unsupported-darwin-target",
        );
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[],
        );
        assert!(
            !result.status.success(),
            "accepted an invalid link-kit target"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("unsupported link kit target"),
            "unexpected invalid-kit error: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            !kit.join("link.log").exists(),
            "invalid kit invoked its linker"
        );
    }

    #[test]
    fn adjacent_link_kit_backend_must_match_request() {
        let directory = TempDir::new("adjacent-link-kit-backend");
        let entry = directory.path().join("main.js");
        fake_link_kit(
            &directory.path().join("link-kit"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--backend",
                "jsc",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("unknown backend `jsc`; expected quickjs"),
            "{error}"
        );
        assert!(!output.exists(), "wrote a pack for an unknown backend");
    }

    #[test]
    fn selected_runtime_cache_rejects_mismatched_metadata() {
        for (name, version, backend, api, hash_delta, omit_crypto) in [
            (
                "cache-wrong-version",
                "0.0.0",
                "quickjs",
                thinpack_pack::TEMPLATE_API,
                0,
                false,
            ),
            (
                "cache-wrong-api",
                env!("CARGO_PKG_VERSION"),
                "quickjs",
                "legacy",
                0,
                false,
            ),
            (
                "cache-wrong-capabilities",
                env!("CARGO_PKG_VERSION"),
                "quickjs",
                thinpack_pack::TEMPLATE_API,
                1,
                false,
            ),
            (
                "cache-wrong-backend",
                env!("CARGO_PKG_VERSION"),
                "jsc",
                thinpack_pack::TEMPLATE_API,
                0,
                false,
            ),
            (
                "cache-missing-required-capability",
                env!("CARGO_PKG_VERSION"),
                "quickjs",
                thinpack_pack::TEMPLATE_API,
                0,
                true,
            ),
        ] {
            let fixture = packed_runtime_fixture(name, "a", "require('node:crypto');\n");
            let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
                .expect("read packed manifest")
                .expect("packed artifact manifest");
            let expected_hash = manifest.template.capabilities_hash;
            let path = selected_runtime_path(&fixture.cache, &fixture.kit_id, expected_hash);
            let mut capabilities = manifest.capabilities;
            if omit_crypto {
                capabilities.retain(|name| name != "crypto");
            }
            let selected_hash = expected_hash.wrapping_add(hash_delta);
            fake_runtime(&path, version, backend, &capabilities, selected_hash, api);

            let warm_log = fixture.directory.path().join("warm-cache.log");
            let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
            let result = run_warm(
                &fixture.cli,
                fixture.directory.path(),
                &fixture.cache,
                &warm_log,
                &[packed_arg],
            );
            assert!(
                result.status.success(),
                "default adjacent kit did not replace {name}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(
                fs::read_to_string(&warm_log)
                    .expect("read warm-cache runtime log")
                    .contains("--warm-cache"),
                "fallback runtime did not warm after rejecting {name}"
            );
            let repaired = fs::read_to_string(path).expect("read rebuilt cache runtime");
            assert!(
                repaired.contains(&format!("version {}", manifest.template.version)),
                "cache kept the wrong version after rejecting {name}"
            );
            assert!(
                repaired.contains(&format!("backend {}", manifest.template.backend.name())),
                "cache kept the wrong backend after rejecting {name}"
            );
            assert!(
                repaired.contains(&format!("capabilities-hash 0x{expected_hash:016x}")),
                "cache kept the wrong capability hash after rejecting {name}"
            );
            assert!(
                repaired.contains(&format!("template-api {}", thinpack_pack::TEMPLATE_API)),
                "cache kept the wrong template API after rejecting {name}"
            );
            if omit_crypto {
                assert!(
                    repaired.contains("printf 'module crypto\\n'"),
                    "cache kept the runtime without its required crypto capability"
                );
            }
        }
    }

    #[test]
    fn warm_cache_requires_the_exact_artifact_capabilities_hash() {
        let fixture = packed_runtime_fixture("warm-cache-exact-hash", "a", "module.exports = 1;\n");
        let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
            .expect("read packed manifest")
            .expect("packed artifact manifest");
        let expected_hash = manifest.template.capabilities_hash;
        let exact = selected_runtime_path(&fixture.cache, &fixture.kit_id, expected_hash);
        fs::remove_file(&exact).expect("remove the exact selected runtime");
        let wrong_hash = expected_hash.wrapping_add(1);
        let wrong_path = selected_runtime_path(&fixture.cache, &fixture.kit_id, wrong_hash);
        fake_runtime(
            &wrong_path,
            &manifest.template.version,
            manifest.template.backend.name(),
            &manifest.capabilities,
            expected_hash,
            thinpack_pack::TEMPLATE_API,
        );

        let warm_log = fixture.directory.path().join("warm-cache.log");
        let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
        let result = run_warm(
            &fixture.cli,
            fixture.directory.path(),
            &fixture.cache,
            &warm_log,
            &[packed_arg],
        );
        assert!(
            result.status.success(),
            "default adjacent kit did not rebuild the exact-hash runtime: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(warm_log.exists(), "default adjacent runtime did not warm");
        let rebuilt = fs::read_to_string(&exact).expect("read exact-hash runtime");
        assert!(
            rebuilt.contains(&format!("capabilities-hash 0x{expected_hash:016x}")),
            "rebuilt cache runtime has the wrong capabilities hash"
        );
        assert!(wrong_path.exists(), "wrong-hash cache entry was removed");
    }

    #[test]
    fn warm_cache_prefers_matching_cache_then_uses_the_adjacent_kit() {
        let fixture = packed_runtime_fixture(
            "warm-cache-selected-kit",
            "a",
            "require('node:fs').writeFileSync('app-ran', 'yes');\n",
        );
        let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
        let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
            .expect("read packed manifest")
            .expect("packed artifact manifest");
        let selected = selected_runtime_path(
            &fixture.cache,
            &fixture.kit_id,
            manifest.template.capabilities_hash,
        );
        assert!(
            selected.is_file(),
            "fixture did not seed the matching runtime"
        );
        let link_log = fixture.directory.path().join("link-kit/link.log");
        let links_before_warm = fs::read_to_string(&link_log).unwrap_or_default();
        let default_log = fixture.directory.path().join("warm-default.log");
        let default = run_warm(
            &fixture.cli,
            fixture.directory.path(),
            &fixture.cache,
            &default_log,
            &[packed_arg],
        );
        assert!(
            default.status.success(),
            "default warm failed:\n{}",
            String::from_utf8_lossy(&default.stderr)
        );
        assert_eq!(
            fs::read_to_string(default_log).expect("read default warm log"),
            format!("--warm-cache\n{packed_arg}\n")
        );
        assert_eq!(
            fs::read_to_string(&link_log).unwrap_or_default(),
            links_before_warm,
            "warm-cache did not use the matching cached runtime first"
        );
        assert!(
            !fixture.directory.path().join("app-ran").exists(),
            "warm-cache ran the artifact"
        );

        fs::remove_file(&selected).expect("remove matching cached runtime");
        let fallback_log = fixture.directory.path().join("warm-fallback.log");
        let fallback = run_warm(
            &fixture.cli,
            fixture.directory.path(),
            &fixture.cache,
            &fallback_log,
            &[packed_arg],
        );
        assert!(
            fallback.status.success(),
            "fallback warm failed:\n{}",
            String::from_utf8_lossy(&fallback.stderr)
        );
        assert_eq!(
            fs::read_to_string(fallback_log).expect("read fallback warm log"),
            format!("--warm-cache\n{packed_arg}\n")
        );
        assert!(
            selected.is_file(),
            "adjacent kit did not populate the matching cache entry"
        );
        assert!(
            fs::read_to_string(&link_log)
                .unwrap_or_default()
                .ends_with("bare\n"),
            "adjacent kit was not used after the matching cache entry was removed"
        );
    }

    #[test]
    fn a_dependency_package_root_scan_is_packed_without_an_include() {
        let directory = TempDir::new("dependency-package-scan");
        let root = directory.path();
        fs::write(
            root.join("package.json"),
            r#"{ "name": "package-scan-app" }"#,
        )
        .expect("write project manifest");
        let entry = root.join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             exports.packageDir = path.dirname(require.resolve('widget'));\n\
             console.log(fs.readdirSync(path.join(exports.packageDir, 'examples')));\n",
        )
        .expect("write entry");
        let package = root.join("node_modules/widget");
        fs::create_dir_all(package.join("examples")).expect("create examples directory");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "widget", "main": "index.cjs" }"#,
        )
        .expect("write widget manifest");
        fs::write(package.join("index.cjs"), "module.exports = 1;\n").expect("write widget entry");
        fs::write(
            package.join("examples/demo.cjs"),
            "module.exports = 'demo';\n",
        )
        .expect("write example");

        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            paths.contains(&"/app/node_modules/widget/examples/demo.cjs"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"/app/node_modules/widget/package.json"),
            "{paths:?}"
        );
    }

    #[test]
    fn a_babel_config_preset_is_packed_without_an_include() {
        let directory = TempDir::new("babel-config-preset");
        let root = directory.path();
        fs::write(root.join("package.json"), r#"{ "name": "babel-app" }"#)
            .expect("write project manifest");
        fs::write(
            root.join(".babelrc"),
            r#"{ "presets": ["@babel/preset-typescript"] }"#,
        )
        .expect("write babel config");
        let tool = root.join("node_modules/@babel/cli");
        let preset = root.join("node_modules/@babel/preset-typescript");
        let plugin = root.join("node_modules/@babel/plugin-transform-typescript");
        for directory in [&tool, &preset, &plugin] {
            fs::create_dir_all(directory).expect("create package directory");
        }
        fs::write(
            tool.join("package.json"),
            r#"{ "name": "@babel/cli", "bin": "bin/babel.js" }"#,
        )
        .expect("write tool manifest");
        fs::create_dir_all(tool.join("bin")).expect("create bin directory");
        let entry = tool.join("bin/babel.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write tool entry");
        fs::write(
            preset.join("package.json"),
            r#"{ "name": "@babel/preset-typescript", "main": "lib/index.js" }"#,
        )
        .expect("write preset manifest");
        fs::create_dir_all(preset.join("lib")).expect("create preset lib");
        fs::write(
            preset.join("lib/index.js"),
            "module.exports = require('@babel/plugin-transform-typescript');\n",
        )
        .expect("write preset entry");
        fs::write(
            plugin.join("package.json"),
            r#"{ "name": "@babel/plugin-transform-typescript", "main": "index.js" }"#,
        )
        .expect("write plugin manifest");
        fs::write(plugin.join("index.js"), "module.exports = 1;\n").expect("write plugin entry");

        fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
        let output = root.join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &["--output", output.to_str().expect("output path is UTF-8")],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            paths.contains(&"/app/node_modules/@babel/preset-typescript/lib/index.js"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"/app/node_modules/@babel/plugin-transform-typescript/index.js"),
            "{paths:?}"
        );
    }

    struct PackedRuntimeFixture {
        directory: TempDir,
        cli: PathBuf,
        kit_id: String,
        packed: PathBuf,
        cache: PathBuf,
    }

    fn packed_runtime_fixture(name: &str, kit_prefix: &str, source: &str) -> PackedRuntimeFixture {
        let directory = TempDir::new(name);
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.js");
        let packed = root.join("packed-app");
        let kit = root.join("link-kit");
        let kit_id = kit_prefix.repeat(64);
        fs::write(&entry, source).expect("write fixture entry");
        let listed = run_pack_raw(&cli, root, &entry, &["--list-capabilities"]);
        assert!(
            listed.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let listing = String::from_utf8_lossy(&listed.stdout);
        let capabilities: Vec<_> = listing
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next())
            .filter_map(|name| thinpack_caps::module(name).map(|module| module.name))
            .collect();
        write_fake_link_kit(
            &kit,
            &kit_id,
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &capabilities,
            true,
        );
        let output_arg = packed.to_str().expect("packed path is UTF-8");
        let result = run_pack(&cli, root, &entry, &["--output", output_arg]);
        assert!(
            result.status.success(),
            "fixture pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let cache = root.join("cache");
        PackedRuntimeFixture {
            directory,
            cli,
            kit_id,
            packed,
            cache,
        }
    }

    fn selected_runtime_path(cache: &Path, kit_id: &str, hash: u64) -> PathBuf {
        cache
            .join("link-kits")
            .join(kit_id)
            .join(format!("{hash:016x}"))
            .join("thinpack-rt")
    }

    fn fake_link_kit(path: &Path, version: &str) {
        let capabilities = all_capability_names();
        fake_link_kit_with(path, version, "quickjs", &capabilities, true);
    }

    fn fake_link_kit_with(
        path: &Path,
        version: &str,
        backend: &str,
        capabilities: &[&str],
        template_api: bool,
    ) {
        let id = "a".repeat(64);
        write_fake_link_kit(path, &id, version, backend, capabilities, template_api);
    }

    fn write_fake_link_kit(
        path: &Path,
        id: &str,
        version: &str,
        backend: &str,
        capabilities: &[&str],
        template_api: bool,
    ) {
        write_fake_kit_manifest(path, id, version, backend, template_api, current_target());
        let mut modules = capabilities
            .iter()
            .map(|module| (*module).to_owned())
            .collect::<Vec<_>>();
        modules.sort_unstable_by_key(|name| {
            thinpack_caps::module(name)
                .expect("fake runtime module exists in the capability table")
                .registration_order
        });
        let names = modules.iter().map(String::as_str).collect::<Vec<_>>();
        let hash = thinpack_caps::capabilities_hash(&names);
        let api = if template_api {
            thinpack_pack::TEMPLATE_API
        } else {
            "legacy"
        };
        fake_runtime(
            &path.join("runtime-template"),
            version,
            backend,
            &modules,
            hash,
            api,
        );
        write_fake_host_linker(path.parent().expect("kit has a parent directory"));
    }

    fn write_fake_kit_manifest(
        path: &Path,
        id: &str,
        version: &str,
        backend: &str,
        template_api: bool,
        target: &str,
    ) {
        write_fake_kit_manifest_with_linker(
            path,
            id,
            version,
            backend,
            template_api,
            target,
            "lld",
        );
    }

    fn write_fake_kit_manifest_with_linker(
        path: &Path,
        id: &str,
        version: &str,
        backend: &str,
        template_api: bool,
        target: &str,
        linker: &str,
    ) {
        fs::create_dir_all(path).expect("create fake link kit directory");
        fs::write(path.join("link.args"), "").expect("write fake link arguments");
        let manifest_modules = all_capability_names()
            .iter()
            .map(|module| format!("\"{module}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let api = if template_api {
            thinpack_pack::TEMPLATE_API
        } else {
            "legacy"
        };
        let abi = abi_for(target);
        let manifest = format!(
            "{{\n  \"format\": 3,\n  \"target\": \"{target}\",\n  \"abi\": \"{abi}\",\n  \"backend\": \"{backend}\",\n  \"version\": \"{version}\",\n  \"template_api\": \"{api}\",\n  \"id\": \"{id}\",\n  \"modules\": [{manifest_modules}],\n  \"linker\": \"{linker}\"\n}}\n"
        );
        fs::write(path.join("kit.json"), manifest).expect("write fake kit manifest");
        if let Some(header) = macho_header(target) {
            fs::write(path.join("macho-header"), header).expect("write fake Mach-O header");
        }
    }

    fn write_fake_host_linker(cli_directory: &Path) {
        let host = cli_directory.join("host");
        fs::create_dir_all(host.join("bin")).expect("create fake host linker directory");
        write_executable_fixture(&host.join("bin/lld"), &fake_linker_script());
    }

    fn fake_runtime(
        path: &Path,
        version: &str,
        backend: &str,
        capabilities: &[String],
        capabilities_hash: u64,
        template_api: &str,
    ) {
        let mut module_output = String::new();
        for module in capabilities {
            writeln!(module_output, "    printf 'module {module}\\n'")
                .expect("writing to a String cannot fail");
        }
        fs::create_dir_all(path.parent().expect("runtime fixture directory"))
            .expect("create runtime fixture directory");
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --template-info)\n    printf 'version {version}\\nbackend {backend}\\ntemplate-api {template_api}\\ncapabilities-hash 0x{capabilities_hash:016x}\\n'\n    ;;\n  --capabilities)\n{module_output}    ;;\n  --warm-cache)\n    if [ -z \"$THINPACK_TEST_WARM_LOG\" ]; then exit 2; fi\n    printf '%s\\n' \"$@\" > \"$THINPACK_TEST_WARM_LOG\"\n    printf 'warmed 0 modules\\n'\n    ;;\n  *)\n    if [ -n \"$THINPACK_TEST_RUNTIME_LOG\" ]; then printf '%s\\n' \"$@\" >> \"$THINPACK_TEST_RUNTIME_LOG\"; fi\n    exit 0\n    ;;\nesac\n"
        );
        write_executable_fixture(path, &script);
    }

    fn fake_linker_script() -> String {
        if cfg!(target_os = "macos") {
            // This trailer lets projection tests inspect the payload; distribution
            // acceptance still checks the real Mach-O section payload.
            r#"#!/bin/sh
set -eu
kit=$PWD
payload=
output=
codesign=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    -sectcreate)
      [ "$2" = "__DATA_CONST" ] && [ "$3" = "__thinpack" ] || exit 3
      payload=$4
      shift 4
      ;;
    -adhoc_codesign)
      codesign=true
      shift
      ;;
    -o)
      output=$2
      shift 2
      ;;
    *) shift ;;
  esac
done
[ -n "$output" ] || exit 4
if [ -n "$payload" ]; then
  [ "$codesign" = true ] || exit 4
  printf 'payload\n' >> "$kit/link.log"
  /bin/cat "$payload" > "$kit/observed-payload"
  payload_size=$(/usr/bin/wc -c < "$payload")
  {
    if [ -f "$kit/macho-header" ]; then
      /bin/cat "$kit/macho-header"
    else
      printf 'fake Mach-O image'
    fi
    /bin/cat "$payload"
    printf '%b' "$(printf '\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o' \
      "$((payload_size & 255))" "$(((payload_size >> 8) & 255))" \
      "$(((payload_size >> 16) & 255))" "$(((payload_size >> 24) & 255))" \
      "$(((payload_size >> 32) & 255))" "$(((payload_size >> 40) & 255))" \
      "$(((payload_size >> 48) & 255))" "$(((payload_size >> 56) & 255))")"
    printf 'THINPACK'
    printf '\006\000\000\000\000\000\000\000'
  } > "$output"
else
  printf 'bare\n' >> "$kit/link.log"
  /bin/cp "$kit/runtime-template" "$output"
  /bin/chmod 755 "$output"
fi
"#
            .to_owned()
        } else {
            r#"#!/bin/sh
set -eu
kit=$PWD
payload=
output=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      output=$2
      shift 2
      ;;
    -sectcreate)
      payload=$4
      shift 4
      ;;
    *) shift ;;
  esac
done
[ -n "$output" ] || exit 4
if [ -n "$payload" ]; then
  printf 'payload\n' >> "$kit/link.log"
  if [ -f "$kit/macho-header" ]; then
    /bin/cat "$kit/macho-header" > "$output"
  else
    /bin/cat "$payload" > "$output"
  fi
else
  printf 'bare\n' >> "$kit/link.log"
  /bin/cp "$kit/runtime-template" "$output"
  /bin/chmod 755 "$output"
fi
"#
            .to_owned()
        }
    }

    fn elf_object(architecture: object::Architecture) -> Vec<u8> {
        use object::write::{Object, StandardSection};
        use object::{BinaryFormat, Endianness};

        let mut object = Object::new(BinaryFormat::Elf, architecture, Endianness::Little);
        let text = object.section_id(StandardSection::Text);
        object.append_section_data(text, &[0xc3], 1);
        object.write().expect("write synthetic ELF")
    }

    fn macho_header(target: &str) -> Option<Vec<u8>> {
        let cputype: u32 = match target {
            "x86_64-apple-darwin" => 0x0100_0007,
            "aarch64-apple-darwin" => 0x0100_000C,
            _ => return None,
        };
        let mut header = Vec::with_capacity(32);
        header.extend_from_slice(&0xfeed_facfu32.to_le_bytes());
        header.extend_from_slice(&cputype.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&2u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        Some(header)
    }

    fn cross_elf_target() -> (&'static str, object::Architecture) {
        if thinpack_link::Target::current().map(|target| target.triple)
            == Some("aarch64-unknown-linux-gnu")
        {
            ("x86_64-unknown-linux-gnu", object::Architecture::X86_64)
        } else {
            ("aarch64-unknown-linux-gnu", object::Architecture::Aarch64)
        }
    }

    fn cross_musl_target() -> (&'static str, object::Architecture) {
        if thinpack_link::Target::current().map(|target| target.triple)
            == Some("x86_64-unknown-linux-musl")
        {
            ("aarch64-unknown-linux-musl", object::Architecture::Aarch64)
        } else {
            ("x86_64-unknown-linux-musl", object::Architecture::X86_64)
        }
    }

    fn cross_darwin_target() -> &'static str {
        if thinpack_link::Target::current().map(|target| target.triple)
            == Some("aarch64-apple-darwin")
        {
            "x86_64-apple-darwin"
        } else {
            "aarch64-apple-darwin"
        }
    }

    fn current_target() -> &'static str {
        thinpack_link::Target::current()
            .expect("link-kit test target is supported")
            .triple
    }

    fn abi_for(target: &str) -> &'static str {
        match thinpack_link::Target::parse(target).map(|target| target.platform) {
            Some(thinpack_link::Platform::Musl) => "musl-static",
            Some(thinpack_link::Platform::Darwin) => "darwin",
            Some(thinpack_link::Platform::GnuPe) => "gnu-pe-ucrt",
            _ => "glibc-2.17",
        }
    }

    fn write_executable_fixture(path: &Path, contents: &str) {
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        fs::write(path, contents).expect("write executable fixture");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make fixture executable");
    }

    #[cfg(target_os = "macos")]
    struct DarwinPackFixture {
        directory: TempDir,
        cli: PathBuf,
        kit: PathBuf,
        output: PathBuf,
        cache: PathBuf,
        kit_id: String,
        capabilities_hash: u64,
    }

    #[cfg(target_os = "macos")]
    impl DarwinPackFixture {
        fn link_cache(&self) -> PathBuf {
            self.cache
                .join("link-kits")
                .join(&self.kit_id)
                .join(format!("{:016x}", self.capabilities_hash))
        }

        fn assert_warm_cache(&self) {
            let packed = self.output.with_file_name("warm-app");
            fs::copy(&self.output, &packed).expect("copy trailer-bearing artifact fixture");

            let warm_log = self.directory.path().join("warm-cache.log");
            let packed_arg = packed.to_str().expect("packed path is UTF-8");
            let warm = run_warm(
                &self.cli,
                self.directory.path(),
                &self.cache,
                &warm_log,
                &[packed_arg],
            );
            assert!(
                warm.status.success(),
                "warm-cache failed:\n{}",
                String::from_utf8_lossy(&warm.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&warm.stdout), "warmed 0 modules\n");
            assert_eq!(
                fs::read_to_string(warm_log).expect("read warm-cache runtime log"),
                format!("--warm-cache\n{packed_arg}\n")
            );
        }
    }

    #[cfg(target_os = "macos")]
    fn quickjs_darwin_pack_fixture(name: &str) -> DarwinPackFixture {
        let directory = TempDir::new(name);
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.cjs");
        let output = root.join("packed-app");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let capabilities = darwin_ambient_capabilities();
        let capabilities_hash = thinpack_caps::capabilities_hash(&capabilities);
        let kit_id = "d".repeat(64);
        let kit = root.join("link-kit");
        write_fake_darwin_kit(&kit, &kit_id, &capabilities, capabilities_hash);

        let output_arg = output.to_str().expect("output path is UTF-8");
        let result = run_pack_raw(&cli, root, &entry, &["--output", output_arg]);
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let cache = root.join("cache");
        DarwinPackFixture {
            directory,
            cli,
            kit,
            output,
            cache,
            kit_id,
            capabilities_hash,
        }
    }

    #[cfg(target_os = "macos")]
    fn darwin_ambient_capabilities() -> Vec<&'static str> {
        let roots = thinpack_caps::baseline()
            .map(|module| module.name.to_owned())
            .collect::<Vec<_>>();
        let mut modules =
            thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
        modules.sort_unstable_by_key(|module| module.registration_order);
        modules.into_iter().map(|module| module.name).collect()
    }

    #[cfg(target_os = "macos")]
    fn write_fake_darwin_kit(path: &Path, id: &str, capabilities: &[&str], capabilities_hash: u64) {
        let target = if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        };
        write_fake_darwin_kit_for_target(path, id, capabilities, capabilities_hash, target);
    }

    #[cfg(target_os = "macos")]
    fn write_fake_darwin_kit_for_target(
        path: &Path,
        id: &str,
        capabilities: &[&str],
        capabilities_hash: u64,
        target: &str,
    ) {
        fs::create_dir_all(path).expect("create fake link kit directory");
        fs::write(path.join("link.args"), "").expect("write fake link arguments");
        let manifest_modules = all_capability_names()
            .iter()
            .map(|module| format!("\"{module}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest = format!(
            "{{\n  \"format\": 3,\n  \"target\": \"{target}\",\n  \"abi\": \"darwin\",\n  \"backend\": \"quickjs\",\n  \"version\": \"{}\",\n  \"template_api\": \"{}\",\n  \"id\": \"{id}\",\n  \"modules\": [{manifest_modules}],\n  \"linker\": \"lld\"\n}}\n",
            env!("CARGO_PKG_VERSION"),
            thinpack_pack::TEMPLATE_API
        );
        fs::write(path.join("kit.json"), manifest).expect("write fake kit manifest");

        let mut module_lines = String::new();
        for module in capabilities {
            writeln!(module_lines, "    printf 'module {module}\\n'")
                .expect("writing to a String cannot fail");
        }
        let runtime = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --template-info)\n    printf 'version {}\nbackend quickjs\ntemplate-api {}\ncapabilities-hash 0x{capabilities_hash:016x}\n'\n    ;;\n  --capabilities)\n{module_lines}    ;;\n  --warm-cache)\n    printf '%s\\n' \"$@\" > \"$THINPACK_TEST_WARM_LOG\"\n    printf 'warmed 0 modules\\n'\n    ;;\n  *) exit 2 ;;\nesac\n",
            env!("CARGO_PKG_VERSION"),
            thinpack_pack::TEMPLATE_API,
        );
        write_executable_fixture(&path.join("runtime-template"), &runtime);
        if let Some(header) = macho_header(target) {
            fs::write(path.join("macho-header"), header).expect("write fake Mach-O header");
        }
        write_fake_host_linker(path.parent().expect("kit has a parent directory"));
    }

    fn all_capability_names() -> Vec<&'static str> {
        thinpack_caps::MODULES
            .iter()
            .map(|module| module.name)
            .collect()
    }

    fn capability_names(output: &Output) -> Vec<String> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_owned)
            .collect()
    }

    fn executable_compression(path: &Path) -> u8 {
        let executable = fs::read(path).expect("read packed executable");
        let trailer_start = executable
            .len()
            .checked_sub(thinpack_pack::TRAILER_LEN)
            .expect("packed executable has a trailer");
        let trailer = &executable[trailer_start..];
        assert_eq!(
            u64::from_le_bytes(trailer[8..16].try_into().expect("trailer magic")),
            thinpack_pack::MAGIC
        );
        let payload_len = usize::try_from(u64::from_le_bytes(
            trailer[..8].try_into().expect("payload length"),
        ))
        .expect("payload length fits this platform");
        let payload_start = trailer_start
            .checked_sub(payload_len)
            .expect("payload fits before trailer");
        *executable
            .get(payload_start)
            .expect("packed payload has a compression header")
    }

    fn run_pack(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) -> Output {
        let cli = stage_cli(cli, directory);
        preseed_selected_runtime(&cli, directory, entry, args);
        run_pack_raw(&cli, directory, entry, args)
    }

    fn run_pack_raw(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", directory.join("cache"))
            .args(["pack"])
            .arg(entry)
            .args(args);
        let output = run_with_timeout(&mut command);
        if output.status.success() {
            remember_capabilities(cli, directory, entry, args, &output.stdout);
        }
        output
    }

    fn preseed_selected_runtime(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) {
        let Some(invocation) = analysis_invocation(args) else {
            return;
        };
        // `--list-capabilities` exits before runtime selection, so it never
        // reads the seeded runtime.
        if invocation.lists_capabilities {
            return;
        }

        let kit = cli.with_file_name("link-kit");
        let Ok(manifest_bytes) = fs::read(kit.join("kit.json")) else {
            return;
        };
        let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&manifest_bytes) else {
            return;
        };
        let Some(id) = manifest.get("id").and_then(serde_json::Value::as_str) else {
            return;
        };
        let Some(version) = manifest.get("version").and_then(serde_json::Value::as_str) else {
            return;
        };
        let Some(backend) = manifest.get("backend").and_then(serde_json::Value::as_str) else {
            return;
        };
        let Some(template_api) = manifest
            .get("template_api")
            .and_then(serde_json::Value::as_str)
        else {
            return;
        };

        let key = preseed_key(cli, directory, entry, &invocation);
        let cached = key.as_ref().and_then(|key| {
            PRESEED_CACHE
                .lock()
                .expect("preseed cache lock")
                .get(key)
                .cloned()
        });
        let capabilities = if let Some(capabilities) = cached {
            capabilities
        } else {
            let mut listing_args = args.to_vec();
            listing_args.push("--list-capabilities");
            let listed = run_pack_raw(cli, directory, entry, &listing_args);
            if !listed.status.success() {
                return;
            }
            let capabilities = listed_capabilities(&listed.stdout);
            if let Some(key) = key {
                PRESEED_CACHE
                    .lock()
                    .expect("preseed cache lock")
                    .insert(key, capabilities.clone());
            }
            capabilities
        };
        let names: Vec<_> = capabilities.iter().map(String::as_str).collect();
        let hash = thinpack_caps::capabilities_hash(&names);
        let runtime = directory
            .join("cache")
            .join("link-kits")
            .join(id)
            .join(format!("{hash:016x}"))
            .join("thinpack-rt");
        fake_runtime(
            &runtime,
            version,
            backend,
            &capabilities,
            hash,
            template_api,
        );
    }

    // `--list-capabilities` analyzes the fixture's source graph, so cache the
    // result per fixture and capability-affecting invocation. Each test owns a
    // unique temporary directory; the project content fingerprint also prevents
    // reuse after a test edits its sources between commands.
    static PRESEED_CACHE: LazyLock<Mutex<HashMap<PreseedKey, Vec<String>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct PreseedKey {
        cli: PathBuf,
        directory: PathBuf,
        entry: PathBuf,
        arguments: Vec<String>,
        project: u64,
    }

    struct AnalysisInvocation {
        arguments: Vec<String>,
        output: Option<PathBuf>,
        lists_capabilities: bool,
    }

    fn analysis_invocation(args: &[&str]) -> Option<AnalysisInvocation> {
        let mut arguments = Vec::new();
        let mut output = None;
        let mut lists_capabilities = false;
        let mut args = args.iter();
        while let Some(&arg) = args.next() {
            match arg {
                "--list-capabilities" => lists_capabilities = true,
                "-o" | "--output" => output = Some(PathBuf::from(args.next()?)),
                "--compression" => {
                    let value = *args.next()?;
                    if !matches!(value, "fast" | "balanced" | "max") {
                        return None;
                    }
                }
                "--asset" | "--with" | "--without" | "--allow-missing" | "--conditions"
                | "--include" | "--backend" | "--root" | "--target" | "--link-kit" => {
                    arguments.push(arg.to_owned());
                    arguments.push((*args.next()?).to_owned());
                }
                "-h" | "--help" => return None,
                other => arguments.push(other.to_owned()),
            }
        }
        Some(AnalysisInvocation {
            arguments,
            output,
            lists_capabilities,
        })
    }

    fn listed_capabilities(output: &[u8]) -> Vec<String> {
        let mut capabilities: Vec<_> = String::from_utf8_lossy(output)
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next())
            .filter_map(|name| thinpack_caps::module(name).map(|module| module.name))
            .map(str::to_owned)
            .collect();
        capabilities.sort_unstable_by_key(|name| {
            thinpack_caps::module(name)
                .expect("listed module exists in the capability table")
                .registration_order
        });
        capabilities
    }

    fn remember_capabilities(
        cli: &Path,
        directory: &Path,
        entry: &Path,
        args: &[&str],
        stdout: &[u8],
    ) {
        if !args.contains(&"--list-capabilities") {
            return;
        }
        let Some(invocation) = analysis_invocation(args) else {
            return;
        };
        if !invocation.lists_capabilities {
            return;
        }
        let Some(key) = preseed_key(cli, directory, entry, &invocation) else {
            return;
        };
        PRESEED_CACHE
            .lock()
            .expect("preseed cache lock")
            .insert(key, listed_capabilities(stdout));
    }

    fn preseed_key(
        cli: &Path,
        directory: &Path,
        entry: &Path,
        invocation: &AnalysisInvocation,
    ) -> Option<PreseedKey> {
        let skipped = skipped_fixture_paths(cli, directory, entry, invocation);
        let project = project_fingerprint(directory, &skipped)?;
        Some(PreseedKey {
            cli: cli.to_owned(),
            directory: directory.to_owned(),
            entry: entry.to_owned(),
            arguments: invocation.arguments.clone(),
            project,
        })
    }

    fn skipped_fixture_paths(
        cli: &Path,
        directory: &Path,
        entry: &Path,
        invocation: &AnalysisInvocation,
    ) -> Vec<PathBuf> {
        let mut skipped = vec![
            cli.to_owned(),
            directory.join("cache"),
            directory.join("link-kit"),
        ];
        let output = invocation.output.clone().unwrap_or_else(|| {
            let name = entry.file_stem().map_or_else(
                || "app".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            PathBuf::from(name)
        });
        skipped.push(if output.is_absolute() {
            output
        } else {
            directory.join(output)
        });
        skipped
    }

    fn project_fingerprint(directory: &Path, skipped: &[PathBuf]) -> Option<u64> {
        fn visit(
            root: &Path,
            directory: &Path,
            skipped: &[PathBuf],
            hasher: &mut DefaultHasher,
        ) -> Option<()> {
            let mut entries: Vec<_> = fs::read_dir(directory)
                .ok()?
                .filter_map(Result::ok)
                .collect();
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let path = entry.path();
                if skipped
                    .iter()
                    .any(|skipped| path == *skipped || path.starts_with(skipped))
                {
                    continue;
                }
                path.strip_prefix(root).ok()?.hash(hasher);
                let metadata = fs::symlink_metadata(&path).ok()?;
                let file_type = metadata.file_type();
                if file_type.is_symlink() {
                    fs::read_link(&path).ok()?.hash(hasher);
                } else if file_type.is_dir() {
                    visit(root, &path, skipped, hasher)?;
                } else if file_type.is_file() {
                    fs::read(&path).ok()?.hash(hasher);
                } else {
                    metadata.len().hash(hasher);
                }
            }
            Some(())
        }

        let mut hasher = DefaultHasher::new();
        visit(directory, directory, skipped, &mut hasher)?;
        Some(hasher.finish())
    }

    fn run_cli(cli: &Path, directory: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command.current_dir(directory).args(args);
        run_with_timeout(&mut command)
    }

    fn run_warm(cli: &Path, directory: &Path, cache: &Path, log: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", cache)
            .env("THINPACK_TEST_WARM_LOG", log)
            .arg("warm-cache")
            .args(args);
        run_with_timeout(&mut command)
    }

    fn copy_cli(directory: &TempDir) -> PathBuf {
        let source = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        stage_cli(source, directory.path())
    }

    fn stage_cli(source: &Path, directory: &Path) -> PathBuf {
        let destination = directory.join("thinpack");
        if source == destination || destination.exists() {
            return destination;
        }
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        if fs::hard_link(source, &destination).is_err() {
            fs::copy(source, &destination).expect("stage thinpack CLI into isolated directory");
            fs::set_permissions(
                &destination,
                fs::metadata(source).expect("CLI metadata").permissions(),
            )
            .expect("preserve CLI executable permissions");
        }
        destination
    }

    fn run_with_timeout(command: &mut Command) -> Output {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = {
            let _guard = EXECUTABLE_FIXTURES
                .lock()
                .expect("lock executable fixtures");
            command.spawn().expect("spawn thinpack CLI")
        };
        let stdout = child.stdout.take().expect("capture CLI stdout");
        let stderr = child.stderr.take().expect("capture CLI stderr");
        let stdout = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut stdout = stdout;
            stdout.read_to_end(&mut bytes).expect("read CLI stdout");
            bytes
        });
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut stderr = stderr;
            stderr.read_to_end(&mut bytes).expect("read CLI stderr");
            bytes
        });

        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let mut poll_delay = POLL_START;
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for thinpack CLI") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = join_output(stdout, "stdout");
                let stderr = join_output(stderr, "stderr");
                panic!(
                    "thinpack CLI timed out after {} ms\nstdout: {}\nstderr: {}",
                    COMMAND_TIMEOUT.as_millis(),
                    String::from_utf8_lossy(&stdout),
                    String::from_utf8_lossy(&stderr),
                );
            }
            thread::sleep(poll_delay);
            poll_delay = (poll_delay * 2).min(POLL_LIMIT);
        };

        Output {
            status,
            stdout: join_output(stdout, "stdout"),
            stderr: join_output(stderr, "stderr"),
        }
    }

    fn join_output(reader: thread::JoinHandle<Vec<u8>>, stream: &str) -> Vec<u8> {
        reader
            .join()
            .unwrap_or_else(|_| panic!("{stream} reader panicked"))
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "thinpack-cli-{name}-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create temporary test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
