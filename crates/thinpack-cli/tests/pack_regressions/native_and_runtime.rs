use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;

use super::support::{TempDir, fake_link_kit, run_pack};
#[cfg(target_os = "linux")]
use super::support::{
    all_capability_names, copy_cli, preseed_selected_runtime, run_pack_raw, run_with_timeout,
};

fn native_addon_object(defined: &[&str], imported: &[&str]) -> Vec<u8> {
    use object::write::{Object, StandardSection, Symbol, SymbolSection};
    use object::{Architecture, BinaryFormat, Endianness, SymbolFlags, SymbolKind, SymbolScope};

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

#[cfg(target_os = "linux")]
fn write_parallel_host_asset_project(root: &Path, asset_count: usize) -> (PathBuf, Vec<String>) {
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
fn required_legacy_v8_addon_fails_pack_with_its_path() {
    let directory = TempDir::new("legacy-v8-addon");
    let (entry, root) =
        write_native_addon_fixture(&directory, "require('./build/Release/cpufeatures.node');\n");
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
    fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library").expect("write fake WAMR library");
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
    fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library").expect("write fake WAMR library");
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
    fs::write(kit.join("lib/libiwasm.so"), b"fake WAMR library").expect("write fake WAMR library");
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
