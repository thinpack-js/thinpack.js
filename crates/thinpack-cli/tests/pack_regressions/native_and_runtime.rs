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
pub(super) fn install_quickjs_link_kit(root: &Path) {
    let quickjs = quickjs_runtime();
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
}

#[cfg(target_os = "linux")]
fn pack_with_all_capabilities(
    cli: &Path,
    root: &Path,
    entry: &Path,
    output: &Path,
) -> std::process::Output {
    let output_arg = output.to_str().expect("output path is UTF-8");
    let mut args = vec!["--output", output_arg];
    for module in all_capability_names() {
        args.push("--with");
        args.push(module);
    }
    run_pack_raw(cli, root, entry, &args)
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
        .map(|global| format!("    void {global};"))
        .collect::<Vec<_>>()
        .join("\n");
    let entry = root.join("main.cjs");
    fs::write(
        &entry,
        format!(
            "const fs = require(\"node:fs\");\n\
                 const path = require(\"node:path\");\n\
                 const r = require;\n\
                 if (process.env.THINPACK_PULL_ALL) {{\n{builtin_loads}\n{global_references}\n    new TextDecoder(\"shift_jis\");\n    process.dlopen(module, \"./unused.node\");\n                 }}\n\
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
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);
    let output = root.join("packed-app");
    let packed = pack_with_all_capabilities(&cli, root, &entry, &output);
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
            .any(|file| file.path == "/__thinpack__/legacy.node")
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
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let output = root.join("packed-app");
    let packed = pack_with_all_capabilities(&cli, root, &entry, &output);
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
    let binary_path = format!("/__thinpack__/node_modules/{package_name}/bin/ghusage");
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
fn static_wamr_kit_skips_embedding_wamr_library() {
    let directory = TempDir::new("webassembly-static-wamr");
    let root = directory.path();
    let cli = copy_cli(&directory);
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
    let kit_inputs = root.join("link-kit/inputs");
    fs::create_dir_all(&kit_inputs).expect("create fake kit inputs dir");
    fs::write(kit_inputs.join("libiwasm.a"), b"!<arch>\n").expect("write fake static libiwasm.a");

    let entry = root.join("main.cjs");
    fs::write(
        &entry,
        "const module = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));\n",
    )
    .expect("write WebAssembly entry");
    let static_output = root.join("static-wasm");
    let static_arg = static_output.to_string_lossy().into_owned();
    preseed_selected_runtime(&cli, root, &entry, &["-o", static_arg.as_str()]);

    let mut command = Command::new(&cli);
    command
        .current_dir(root)
        .env("THINPACK_CACHE", root.join("cache"))
        .env_remove("THINPACK_WAMR_LIB")
        .args(["pack", "main.cjs", "-o"])
        .arg(&static_output);
    let result = run_with_timeout(&mut command);
    assert!(
        result.status.success(),
        "static-WAMR pack failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pack = thinpack_pack::read_from_executable(&static_output)
        .expect("read static-WAMR executable")
        .expect("packed payload");
    assert!(
        pack.manifest
            .capabilities
            .iter()
            .any(|capability| capability == "wasm")
    );
    assert!(
        pack.asset(thinpack_pack::WASM_LIBRARY_ASSET).is_none(),
        "static-WAMR kit must not embed __thinpack/wasm/wamr into payload"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn napi_capability_is_listed_only_when_addons_or_dlopen_are_used() {
    let directory = TempDir::new("napi-list-capabilities");
    let root = directory.path();
    let cli = copy_cli(&directory);
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));

    let plain = root.join("plain.cjs");
    fs::write(&plain, "console.log('hi');\n").expect("write plain entry");
    let plain_out = run_pack_raw(&cli, root, &plain, &["--list-capabilities"]);
    assert!(plain_out.status.success());
    let plain_text = String::from_utf8_lossy(&plain_out.stdout);
    assert!(
        !plain_text.lines().any(|line| line.starts_with("napi ")),
        "plain app must not select napi:\n{plain_text}"
    );

    let dlopen_entry = root.join("dlopen.cjs");
    fs::write(&dlopen_entry, "process.dlopen(module, './x.node');\n").expect("write dlopen entry");
    let dlopen_out = run_pack_raw(&cli, root, &dlopen_entry, &["--list-capabilities"]);
    assert!(dlopen_out.status.success());
    let dlopen_text = String::from_utf8_lossy(&dlopen_out.stdout);
    assert!(
        dlopen_text
            .lines()
            .any(|line| line.starts_with("napi ") && line.contains("native addon (dlopen.cjs)")),
        "expected native addon (dlopen.cjs) provenance:\n{dlopen_text}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn parallel_host_assets_pack_deterministically_and_run_in_quickjs() {
    const ASSET_COUNT: usize = 16;

    let directory = TempDir::new("parallel-host-assets");
    let root = directory.path();
    let (entry, expected_assets) = write_parallel_host_asset_project(root, ASSET_COUNT);

    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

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
        .filter(|file| file.path.starts_with("/__thinpack__/assets/"))
        .collect();
    assert_eq!(assets.len(), ASSET_COUNT, "all host assets must be packed");
    for (index, (file, expected)) in assets.iter().zip(&expected_assets).enumerate() {
        assert_eq!(file.path, format!("/__thinpack__/assets/{index:02}.txt"));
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
#[test]
fn run_passes_custom_conditions_to_host_runtime() {
    let directory = TempDir::new("run-custom-conditions");
    let root = directory.path();
    let project = root.join("project");
    fs::create_dir_all(project.join("node_modules/pkg")).expect("create package directory");
    fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
        .expect("write project manifest");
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
    let cjs_entry = project.join("main.cjs");
    fs::write(
        &cjs_entry,
        "console.log(require('pkg'), 'THINPACK_INTERNAL_CONDITIONS' in process.env);\n",
    )
    .expect("write CJS entry");
    let esm_entry = project.join("main.mjs");
    fs::write(
        &esm_entry,
        "import value from 'pkg';\nconsole.log(value);\n",
    )
    .expect("write ESM entry");

    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let run = |entry: &Path, conditions: Option<&str>| {
        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .arg("run");
        for module in all_capability_names() {
            command.args(["--with", module]);
        }
        if let Some(conditions) = conditions {
            command.args(["--conditions", conditions]);
        }
        command.arg(entry);
        run_with_timeout(&mut command)
    };

    let custom_cjs = run(&cjs_entry, Some("custom"));
    assert!(
        custom_cjs.status.success(),
        "thinpack run --conditions custom (CJS) failed:\n{}",
        String::from_utf8_lossy(&custom_cjs.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&custom_cjs.stdout),
        "custom false\n"
    );

    let default_cjs = run(&cjs_entry, None);
    assert!(
        default_cjs.status.success(),
        "thinpack run (CJS default) failed:\n{}",
        String::from_utf8_lossy(&default_cjs.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&default_cjs.stdout),
        "default false\n"
    );

    let custom_esm = run(&esm_entry, Some("custom"));
    assert!(
        custom_esm.status.success(),
        "thinpack run --conditions custom (ESM) failed:\n{}",
        String::from_utf8_lossy(&custom_esm.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&custom_esm.stdout), "custom\n");
}

#[cfg(target_os = "linux")]
fn write_conditions_compat_project(project: &Path) -> (PathBuf, PathBuf) {
    fs::create_dir_all(project.join("node_modules/pkg")).expect("create package directory");
    fs::write(
        project.join("package.json"),
        r##"{"name":"app","imports":{"#imp":{"b":"./imp-b.cjs","a":"./imp-a.cjs","custom":"./imp-custom.cjs","default":"./imp-default.cjs"}}}"##,
    )
    .expect("write project manifest");
    fs::write(
        project.join("node_modules/pkg/package.json"),
        r#"{"name":"pkg","exports":{".":{"b":"./b.cjs","a":"./a.cjs","custom":"./custom.cjs","default":"./default.cjs"}}}"#,
    )
    .expect("write package exports");
    for name in ["a", "b", "custom", "default"] {
        fs::write(
            project.join(format!("imp-{name}.cjs")),
            format!("module.exports = 'imp-{name}';\n"),
        )
        .expect("write subpath import target");
        fs::write(
            project.join(format!("node_modules/pkg/{name}.cjs")),
            format!("module.exports = '{name}';\n"),
        )
        .expect("write package export target");
    }

    let check_entry = project.join("check.cjs");
    fs::write(
        &check_entry,
        "console.log([require('pkg'), require('#imp'), 'THINPACK_INTERNAL_CONDITIONS' in process.env].join('|'));\n",
    )
    .expect("write check entry");
    fs::write(
        project.join("child.cjs"),
        "process.send({ pkg: require('pkg'), imp: require('#imp'), leaked: 'THINPACK_INTERNAL_CONDITIONS' in process.env, customEnv: process.env.CUSTOM_ENV ?? null });\n",
    )
    .expect("write fork child");
    fs::write(
        project.join("worker.cjs"),
        "const { parentPort } = require('node:worker_threads');\n\
         parentPort.postMessage({ pkg: require('pkg'), imp: require('#imp'), leaked: 'THINPACK_INTERNAL_CONDITIONS' in process.env });\n",
    )
    .expect("write CJS worker");
    fs::write(
        project.join("worker.mjs"),
        "import { parentPort } from 'node:worker_threads';\n\
         import pkg from 'pkg';\n\
         import imp from '#imp';\n\
         parentPort.postMessage({ pkg, imp, leaked: 'THINPACK_INTERNAL_CONDITIONS' in process.env });\n",
    )
    .expect("write ESM worker");

    let parent_entry = project.join("parent.cjs");
    fs::write(
        &parent_entry,
        "const { fork, spawnSync } = require('node:child_process');\n\
         const { Worker } = require('node:worker_threads');\n\
         const path = require('node:path');\n\
         const onceMessage = (emitter) => new Promise((resolve, reject) => {\n\
           emitter.once('message', resolve);\n\
           emitter.once('error', reject);\n\
         });\n\
         (async () => {\n\
           const forkDefault = await onceMessage(fork(path.join(__dirname, 'child.cjs')));\n\
           const forkCustomEnv = await onceMessage(fork(path.join(__dirname, 'child.cjs'), [], { env: { CUSTOM_ENV: 'ok' } }));\n\
           const cjsWorker = await onceMessage(new Worker(path.join(__dirname, 'worker.cjs')));\n\
           const esmWorker = await onceMessage(new Worker(path.join(__dirname, 'worker.mjs')));\n\
           const selfSpawn = spawnSync(process.execPath, [path.join(__dirname, 'check.cjs')], { encoding: 'utf8' });\n\
           const external = spawnSync('/bin/sh', ['-c', 'printf %s \"${THINPACK_INTERNAL_CONDITIONS-unset}\"'], { encoding: 'utf8' });\n\
           console.log(JSON.stringify({\n\
             parent: { pkg: require('pkg'), imp: require('#imp'), leaked: 'THINPACK_INTERNAL_CONDITIONS' in process.env },\n\
             forkDefault, forkCustomEnv, cjsWorker, esmWorker,\n\
             selfSpawn: selfSpawn.stdout.trim(), external: external.stdout,\n\
           }));\n\
         })().catch((error) => { console.error(error); process.exitCode = 1; });\n",
    )
    .expect("write parent entry");
    (check_entry, parent_entry)
}

#[cfg(target_os = "linux")]
#[test]
fn run_conditions_align_with_node_short_flag_imports_fork_and_workers() {
    let directory = TempDir::new("run-conditions-node-compat");
    let root = directory.path();
    let (check_entry, parent_entry) = write_conditions_compat_project(&root.join("project"));

    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let run = |entry: &Path, extra_args: &[&str], ambient_conditions: Option<&str>| {
        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .arg("run");
        for module in all_capability_names() {
            command.args(["--with", module]);
        }
        command.args(extra_args).arg(entry);
        if let Some(value) = ambient_conditions {
            command.env("THINPACK_INTERNAL_CONDITIONS", value);
        }
        run_with_timeout(&mut command)
    };

    // Short flag `-C` matches Node.js `--conditions` for both `exports` and `#imports`.
    let short_flag = run(&check_entry, &["-C", "custom"], None);
    assert!(
        short_flag.status.success(),
        "thinpack run -C custom failed:\n{}",
        String::from_utf8_lossy(&short_flag.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&short_flag.stdout),
        "custom|imp-custom|false\n"
    );

    // Repeatable `-C` / `--conditions` follows package.json declaration order (`b` before `a`).
    for flags in [
        &["-C", "a", "-C", "b"][..],
        &["--conditions=a", "--conditions=b"][..],
        &["--conditions", "b", "--conditions", "a"][..],
    ] {
        let output = run(&check_entry, flags, None);
        assert!(
            output.status.success(),
            "thinpack run {flags:?} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "b|imp-b|false\n",
            "flags {flags:?} must follow package.json key order"
        );
    }

    // Ambient `THINPACK_INTERNAL_CONDITIONS` must not leak when `--conditions` is omitted.
    let no_flag = run(&check_entry, &[], Some("custom"));
    assert!(
        no_flag.status.success(),
        "thinpack run without --conditions failed:\n{}",
        String::from_utf8_lossy(&no_flag.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&no_flag.stdout),
        "default|imp-default|false\n"
    );

    // `child_process.fork()`, self-exec, and `worker_threads` inherit `-C custom`
    // without exposing `THINPACK_INTERNAL_CONDITIONS` to JS or external processes.
    let inheritance = run(&parent_entry, &["-C", "custom"], None);
    assert!(
        inheritance.status.success(),
        "thinpack run -C custom parent.cjs failed:\n{}",
        String::from_utf8_lossy(&inheritance.stderr)
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&inheritance.stdout).expect("parse inheritance JSON");
    assert_eq!(
        summary,
        serde_json::json!({
            "parent": { "pkg": "custom", "imp": "imp-custom", "leaked": false },
            "forkDefault": { "pkg": "custom", "imp": "imp-custom", "leaked": false, "customEnv": null },
            "forkCustomEnv": { "pkg": "custom", "imp": "imp-custom", "leaked": false, "customEnv": "ok" },
            "cjsWorker": { "pkg": "custom", "imp": "imp-custom", "leaked": false },
            "esmWorker": { "pkg": "custom", "imp": "imp-custom", "leaked": false },
            "selfSpawn": "custom|imp-custom|false",
            "external": "unset",
        })
    );
}

#[cfg(target_os = "linux")]
fn count_qbc_files(root: &Path) -> usize {
    fn visit(dir: &Path, count: &mut usize) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, count);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("qbc") {
                *count += 1;
            }
        }
    }
    let mut count = 0;
    visit(root, &mut count);
    count
}

#[cfg(target_os = "linux")]
fn run_packed_with_cache(binary: &Path, cwd: &Path, cache: &Path) -> std::process::Output {
    fs::create_dir_all(cache).expect("create runtime cache directory");
    let mut command = Command::new(binary);
    command
        .current_dir(cwd)
        .env("THINPACK_CACHE", cache)
        .env_remove("THINPACK_BC_CACHE_DIR")
        .env_remove("THINPACK_NO_BC_CACHE");
    run_with_timeout(&mut command)
}

#[cfg(target_os = "linux")]
pub(super) fn pack_all_caps(
    cli: &Path,
    root: &Path,
    entry: &Path,
    output: &Path,
    extra_args: &[&str],
) {
    let output_arg = output.to_str().expect("output path is UTF-8");
    let mut args = vec!["--output", output_arg];
    args.extend_from_slice(extra_args);
    for module in all_capability_names() {
        args.push("--with");
        args.push(module);
    }
    let packed = run_pack_raw(cli, root, entry, &args);
    assert!(
        packed.status.success(),
        "pack {extra_args:?} failed:\n{}",
        String::from_utf8_lossy(&packed.stderr)
    );
}

#[cfg(target_os = "linux")]
fn assert_packed_run(binary: &Path, root: &Path, cache_dir: &Path, expected_stdout: &str) {
    let run = run_packed_with_cache(binary, root, cache_dir);
    assert!(
        run.status.success(),
        "{} failed:\n{}",
        binary.display(),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected_stdout);
}

#[cfg(target_os = "linux")]
#[test]
fn pack_no_bytecode_cache_disables_runtime_cache_creation() {
    let directory = TempDir::new("pack-no-bytecode-cache-e2e");
    let root = directory.path();
    fs::write(root.join("package.json"), r#"{ "name": "bc-cache-e2e" }"#)
        .expect("write project manifest");
    let entry = root.join("main.cjs");
    fs::write(
        &entry,
        "const { calc, boom } = require('./dep.cjs');\n\
         let stackLine = '';\n\
         try { boom(); } catch (e) { stackLine = String(e.stack); }\n\
         console.log(JSON.stringify({\n\
           val: calc(20, 22),\n\
           src: calc.toString().includes('return a + b'),\n\
           line: stackLine.includes('dep.cjs:5'),\n\
         }));\n",
    )
    .expect("write entry");
    fs::write(
        root.join("dep.cjs"),
        "function calc(a, b) {\n\
           return a + b;\n\
         }\n\
         function boom() {\n\
           throw new Error('trace-check');\n\
         }\n\
         module.exports = { calc, boom };\n",
    )
    .expect("write dependency");

    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);
    // Both default `--precompile` and `--no-precompile` preserve full
    // `Function.prototype.toString()` source text and exact stack line/column locations.
    let expected_source = "{\"val\":42,\"src\":true,\"line\":true}\n";
    let read_manifest = |path: &Path| {
        thinpack_pack::read_manifest_from_executable(path)
            .expect("read packed manifest")
            .expect("packed payload")
    };

    // 1. Default pack disables on-disk cache AND embeds precompiled bytecode with source text.
    let default_output = root.join("app-default");
    pack_all_caps(&cli, root, &entry, &default_output, &[]);
    let default_manifest = read_manifest(&default_output);
    assert!(!default_manifest.bytecode_cache);
    assert_eq!(default_manifest.bytecode.len(), 2);
    let default_cache = root.join("runtime-cache-default");
    assert_packed_run(&default_output, root, &default_cache, expected_source);
    assert_eq!(count_qbc_files(&default_cache), 0);

    // 2. `--no-bytecode-cache` remains accepted for backward compatibility.
    let no_cache_output = root.join("app-no-cache");
    pack_all_caps(
        &cli,
        root,
        &entry,
        &no_cache_output,
        &["--no-bytecode-cache"],
    );
    assert!(!read_manifest(&no_cache_output).bytecode_cache);
    let disabled_cache = root.join("runtime-cache-disabled");
    assert_packed_run(&no_cache_output, root, &disabled_cache, expected_source);
    assert_eq!(count_qbc_files(&disabled_cache), 0);

    // 3. `--bytecode-cache` opts into on-disk `.qbc` caching; pair with `--no-precompile`
    // so user modules exercise the disk cache (builtins are precompiled at build time).
    let opt_in_output = root.join("app-opt-in-cache");
    pack_all_caps(
        &cli,
        root,
        &entry,
        &opt_in_output,
        &["--bytecode-cache", "--no-precompile"],
    );
    assert!(read_manifest(&opt_in_output).bytecode_cache);
    let enabled_cache = root.join("runtime-cache-enabled");
    assert_packed_run(&opt_in_output, root, &enabled_cache, expected_source);
    assert!(count_qbc_files(&enabled_cache) > 0);

    // 4. `--compression max` omits bytecode unless `--precompile` is set; `--no-precompile` skips it.
    let max_output = root.join("app-max");
    pack_all_caps(&cli, root, &entry, &max_output, &["--compression", "max"]);
    assert_eq!(read_manifest(&max_output).bytecode, []);

    let max_precompiled = root.join("app-max-precompile");
    pack_all_caps(
        &cli,
        root,
        &entry,
        &max_precompiled,
        &["--compression", "max", "--precompile"],
    );
    assert_eq!(read_manifest(&max_precompiled).bytecode.len(), 2);

    let no_precompile = root.join("app-no-precompile");
    pack_all_caps(&cli, root, &entry, &no_precompile, &["--no-precompile"]);
    assert_eq!(read_manifest(&no_precompile).bytecode, []);
    let no_precompile_cache = root.join("runtime-cache-no-precompile");
    assert_packed_run(&no_precompile, root, &no_precompile_cache, expected_source);
    assert_eq!(count_qbc_files(&no_precompile_cache), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn pack_precompiles_esm_with_cycles_import_attributes_and_zero_disk_writes() {
    let directory = TempDir::new("pack-precompile-esm-e2e");
    let root = directory.path();
    let files = [
        (
            "package.json",
            r#"{ "name": "esm-precompile-e2e", "type": "module" }"#,
        ),
        (
            "main.mjs",
            "import { readCycle } from './cycle_a.mjs';\n\
             import { attrVal } from './with_attr.mjs';\n\
             import cjs from './helper.cjs';\n\
             console.log(JSON.stringify({\n\
               cycle: readCycle(),\n\
               attr: attrVal,\n\
               cjs: cjs.double(21),\n\
               cjsName: cjs.double.name,\n\
               cjsSrc: cjs.double.toString().includes('x * 2'),\n\
               metaMain: import.meta.main,\n\
             }));\n",
        ),
        (
            "cycle_a.mjs",
            "import { labelB } from './cycle_b.mjs';\n\
             export const labelA = 'A';\n\
             export function readCycle() { return `${labelA}->${labelB()}`; }\n",
        ),
        (
            "cycle_b.mjs",
            "import { labelA } from './cycle_a.mjs';\n\
             export function labelB() { return `B(${labelA})`; }\n",
        ),
        (
            "with_attr.mjs",
            "import cfg from './cfg.json' with { type: 'json' };\n\
             export const attrVal = `${cfg.name}:${cfg.n}`;\n",
        ),
        ("cfg.json", r#"{"name":"ok","n":9}"#),
        (
            "helper.cjs",
            "exports.double = function double(x) { return x * 2; };\n",
        ),
    ];
    for (name, body) in files {
        fs::write(root.join(name), body).expect("write fixture file");
    }

    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);
    let output = root.join("esm-app");
    pack_all_caps(&cli, root, &root.join("main.mjs"), &output, &[]);

    let manifest = thinpack_pack::read_manifest_from_executable(&output)
        .expect("read ESM manifest")
        .expect("packed ESM manifest");
    assert!(!manifest.bytecode_cache);
    let bc_paths: Vec<(&str, thinpack_pack::BytecodeKind)> = manifest
        .bytecode
        .iter()
        .map(|r| (r.path.as_str(), r.kind))
        .collect();
    for expected in [
        (
            "/__thinpack__/main.mjs",
            thinpack_pack::BytecodeKind::Module,
        ),
        (
            "/__thinpack__/cycle_a.mjs",
            thinpack_pack::BytecodeKind::Module,
        ),
        (
            "/__thinpack__/cycle_b.mjs",
            thinpack_pack::BytecodeKind::Module,
        ),
        (
            "/__thinpack__/helper.cjs",
            thinpack_pack::BytecodeKind::Script,
        ),
    ] {
        assert!(bc_paths.contains(&expected), "{bc_paths:?}");
    }
    assert!(
        !bc_paths
            .iter()
            .any(|(path, _)| *path == "/__thinpack__/with_attr.mjs"
                || *path == "/__thinpack__/cfg.json"),
        "{bc_paths:?}"
    );

    let cache_dir = root.join("fresh-cache");
    assert_packed_run(
        &output,
        root,
        &cache_dir,
        "{\"cycle\":\"A->B(A)\",\"attr\":\"ok:9\",\"cjs\":42,\"cjsName\":\"double\",\"cjsSrc\":true,\"metaMain\":true}\n",
    );
    assert_eq!(count_qbc_files(&cache_dir), 0);
}

#[cfg(target_os = "linux")]
fn write_bytecode_proof_variant(
    template: &Path,
    donor: &thinpack_pack::Manifest,
    output: &Path,
    esm_bytes: &[u8],
    cjs_bytes: &[u8],
) {
    use std::os::unix::fs::PermissionsExt as _;

    let mut blob = Vec::new();
    let mut files = Vec::new();
    for (path, data) in [
        (
            "/__thinpack__/package.json",
            &br#"{ "name": "proof", "type": "module" }"#[..],
        ),
        (
            "/__thinpack__/main.mjs",
            &b"import { esmOrigin } from './esm_mod.mjs';\n\
               import cjs from './cjs_mod.cjs';\n\
               console.log(JSON.stringify({ esm: esmOrigin, cjs }));\n"[..],
        ),
        (
            "/__thinpack__/esm_mod.mjs",
            &b"export const esmOrigin = 'from-source';\n"[..],
        ),
        (
            "/__thinpack__/cjs_mod.cjs",
            &b"module.exports = 'from-source';\n"[..],
        ),
    ] {
        let offset = u64::try_from(blob.len()).unwrap();
        let length = u32::try_from(data.len()).unwrap();
        blob.extend_from_slice(data);
        files.push(thinpack_pack::FileRecord {
            path: path.to_owned(),
            offset,
            length,
        });
    }

    let mut bytecode = Vec::new();
    for (path, kind, data) in [
        (
            "/__thinpack__/esm_mod.mjs",
            thinpack_pack::BytecodeKind::Module,
            esm_bytes,
        ),
        (
            "/__thinpack__/cjs_mod.cjs",
            thinpack_pack::BytecodeKind::Script,
            cjs_bytes,
        ),
    ] {
        let offset = u64::try_from(blob.len()).unwrap();
        let length = u32::try_from(data.len()).unwrap();
        blob.extend_from_slice(data);
        bytecode.push(thinpack_pack::BytecodeRecord {
            path: path.to_owned(),
            kind,
            offset,
            length,
        });
    }

    let manifest = thinpack_pack::Manifest {
        entry: "/__thinpack__/main.mjs".to_owned(),
        capabilities: donor.capabilities.clone(),
        conditions: Vec::new(),
        template: donor.template.clone(),
        files,
        formats: Vec::new(),
        assets: Vec::new(),
        symlinks: Vec::new(),
        bytecode,
        bytecode_cache: false,
    };
    thinpack_pack::write_artifact(
        template,
        &manifest,
        &blob,
        thinpack_pack::Compression::None,
        output,
    )
    .expect("write variant artifact");
    fs::set_permissions(output, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[cfg(target_os = "linux")]
#[test]
fn packed_runtime_executes_embedded_cjs_and_esm_bytecode_and_recovers_on_corruption() {
    let directory = TempDir::new("pack-bytecode-execution-proof");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let donor_dir = root.join("donor");
    fs::create_dir_all(&donor_dir).expect("create donor dir");
    for (name, body) in [
        ("package.json", r#"{ "name": "donor", "type": "module" }"#),
        (
            "main.mjs",
            "import { esmOrigin } from './esm_mod.mjs';\n\
             import cjs from './cjs_mod.cjs';\n\
             console.log(JSON.stringify({ esm: esmOrigin, cjs }));\n",
        ),
        ("esm_mod.mjs", "export const esmOrigin = 'from-bytecode';\n"),
        ("cjs_mod.cjs", "module.exports = 'from-bytecode';\n"),
    ] {
        fs::write(donor_dir.join(name), body).expect("write donor file");
    }

    let donor_bin = root.join("donor-bin");
    pack_all_caps(
        &cli,
        &donor_dir,
        &donor_dir.join("main.mjs"),
        &donor_bin,
        &[],
    );

    let donor_pack = thinpack_pack::read_from_executable(&donor_bin)
        .expect("read donor pack")
        .expect("donor payload");
    let esm_bc = donor_pack
        .manifest
        .bytecode
        .iter()
        .find(|r| r.path == "/__thinpack__/esm_mod.mjs")
        .and_then(|r| donor_pack.bytecode_slice(r))
        .expect("donor ESM bytecode")
        .into_owned();
    let cjs_bc = donor_pack
        .manifest
        .bytecode
        .iter()
        .find(|r| r.path == "/__thinpack__/cjs_mod.cjs")
        .and_then(|r| donor_pack.bytecode_slice(r))
        .expect("donor CJS bytecode")
        .into_owned();

    let template = root.join("link-kit/runtime-template");
    let valid_bin = root.join("proof-valid");
    write_bytecode_proof_variant(
        &template,
        &donor_pack.manifest,
        &valid_bin,
        &esm_bc,
        &cjs_bc,
    );
    let valid_cache = root.join("proof-valid-cache");
    assert_packed_run(
        &valid_bin,
        root,
        &valid_cache,
        "{\"esm\":\"from-bytecode\",\"cjs\":\"from-bytecode\"}\n",
    );
    assert_eq!(count_qbc_files(&valid_cache), 0);

    let mut bad_cjs = cjs_bc;
    bad_cjs[1..5].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    let corrupt_bin = root.join("proof-corrupt");
    write_bytecode_proof_variant(
        &template,
        &donor_pack.manifest,
        &corrupt_bin,
        b"corrupt-esm-bytes",
        &bad_cjs,
    );
    let corrupt_cache = root.join("proof-corrupt-cache");
    assert_packed_run(
        &corrupt_bin,
        root,
        &corrupt_cache,
        "{\"esm\":\"from-source\",\"cjs\":\"from-source\"}\n",
    );
    assert_eq!(count_qbc_files(&corrupt_cache), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn packed_payload_temp_dirs_cleaned_on_process_exit_and_exit_code() {
    let directory = TempDir::new("pack-temp-cleanup");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    fs::create_dir_all(app_dir.join("bin")).expect("create app/bin");
    fs::write(
        app_dir.join("package.json"),
        r#"{ "name": "cleanup-app", "type": "commonjs" }"#,
    )
    .expect("write manifest");
    let helper = app_dir.join("bin/helper.sh");
    fs::write(&helper, "#!/bin/sh\necho helper-ok\n").expect("write helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
    let entry = app_dir.join("main.cjs");
    fs::write(
        &entry,
        r"
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const out = execFileSync(path.join(__dirname, 'bin', 'helper.sh'), [], { encoding: 'utf8' });
process.stdout.write(out);
if (process.argv[2] === 'exit') {
  process.exit(0);
} else {
  process.exitCode = 7;
}
",
    )
    .expect("write entry");

    let binary = root.join("cleanup-app-bin");
    pack_all_caps(
        &cli,
        &app_dir,
        &entry,
        &binary,
        &["--include", "bin/helper.sh"],
    );

    let private_tmp = root.join("private-tmp");
    fs::create_dir_all(&private_tmp).expect("create private tmp");

    let count_staged_dirs = || {
        fs::read_dir(&private_tmp)
            .expect("read private tmp")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("thinpack-exec-")
            })
            .count()
    };

    // 1. Explicit `process.exit(0)` must clean staged payload temp dirs.
    let mut cmd_exit = Command::new(&binary);
    cmd_exit
        .arg("exit")
        .env("TMPDIR", &private_tmp)
        .env("THINPACK_CACHE", root.join("cache"));
    let out_exit = run_with_timeout(&mut cmd_exit);
    assert!(out_exit.status.success(), "{out_exit:?}");
    assert_eq!(String::from_utf8_lossy(&out_exit.stdout), "helper-ok\n");
    assert_eq!(
        count_staged_dirs(),
        0,
        "process.exit(0) leaked thinpack-exec-* temp dir"
    );

    // 2. Setting `process.exitCode = 7` and returning cleanly must preserve exit
    //    code 7 AND clean staged payload temp dirs via Rust Drop.
    let mut cmd_code = Command::new(&binary);
    cmd_code
        .arg("code")
        .env("TMPDIR", &private_tmp)
        .env("THINPACK_CACHE", root.join("cache"));
    let out_code = run_with_timeout(&mut cmd_code);
    assert_eq!(out_code.status.code(), Some(7), "{out_code:?}");
    assert_eq!(String::from_utf8_lossy(&out_code.stdout), "helper-ok\n");
    assert_eq!(
        count_staged_dirs(),
        0,
        "process.exitCode leaked thinpack-exec-* temp dir"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn packed_default_precompile_and_full_preserve_function_to_string() {
    let directory = TempDir::new("pack-fn-to-string");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    fs::create_dir_all(&app_dir).expect("create app dir");
    fs::write(app_dir.join("package.json"), r#"{ "name": "fn-str" }"#).expect("write manifest");
    let entry = app_dir.join("main.js");
    fs::write(
        &entry,
        r"
const assert = require('node:assert/strict');
class Foo { bar(a, b) { return a + b; } }
const add = (x, y) => x + y;
assert.ok(/^class Foo\b/.test(Foo.toString()), `bad class toString: ${Foo.toString()}`);
assert.ok(Foo.toString().includes('return a + b'), `missing body: ${Foo.toString()}`);
assert.ok(add.toString().includes('x + y'), `bad arrow toString: ${add.toString()}`);
assert.ok(!Foo.toString().includes('[native code]'));
assert.ok(!add.toString().includes('[native code]'));
console.log('fn.toString ok');
",
    )
    .expect("write entry");

    for (label, extra_args) in [("default", &[][..]), ("full", &["--full"][..])] {
        let bin = root.join(format!("app-{label}"));
        if extra_args.is_empty() {
            pack_all_caps(&cli, &app_dir, &entry, &bin, &[]);
        } else {
            let output_arg = bin.to_str().expect("output path");
            let mut args = vec!["--output", output_arg];
            args.extend_from_slice(extra_args);
            let res = run_pack_raw(&cli, &app_dir, &entry, &args);
            assert!(
                res.status.success(),
                "pack {label} failed:\n{}",
                String::from_utf8_lossy(&res.stderr)
            );
        }
        assert_packed_run(
            &bin,
            root,
            &root.join(format!("cache-{label}")),
            "fn.toString ok\n",
        );
    }
}
