use std::path::{Path, PathBuf};

use crate::{TargetPlatform, analyze};

use super::{MemoryFs, analyze_for_target, analyze_target_with_dirs, analyze_with_dirs};

fn yargs_package() -> [(&'static str, &'static str); 2] {
    [
        (
            "/app/node_modules/yargs/package.json",
            r#"{"name":"yargs","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/yargs/index.js",
            "module.exports = { commandDir() {} };\n",
        ),
    ]
}

#[test]
fn yargs_command_dir_includes_computed_command_modules() {
    let mut fixtures = yargs_package().to_vec();
    fixtures.extend([
        (
            "/app/main.cjs",
            "const yargs = require('yargs');\nyargs.commandDir('./cmds');\n",
        ),
        (
            "/app/cmds/hello.js",
            "module.exports = { command: 'hello' };\n",
        ),
        (
            "/app/cmds/nested/deep.js",
            "module.exports = { command: 'deep' };\n",
        ),
        ("/app/cmds/README.md", "not a command\n"),
    ]);
    let fs = MemoryFs::new(&fixtures);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/cmds/hello.js")),
        "{:?}",
        analysis.files
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/cmds/README.md")),
        "non-module command documentation was packed: {:?}",
        analysis.files
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/cmds/nested/deep.js")),
        "nested command module was packed without recurse: {:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn yargs_command_dir_honors_literal_recurse_and_extensions() {
    let mut fixtures = yargs_package().to_vec();
    fixtures.extend([
        (
            "/app/main.cjs",
            "const yargs = require('yargs');\nyargs.commandDir('./cmds', { recurse: true, extensions: ['js', 'cjs'] });\n",
        ),
        ("/app/cmds/hello.cjs", "module.exports = 1;\n"),
        ("/app/cmds/nested/deep.js", "module.exports = 2;\n"),
        ("/app/cmds/ignored.mjs", "module.exports = 3;\n"),
    ]);
    let fs = MemoryFs::new(&fixtures);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in ["/app/cmds/hello.cjs", "/app/cmds/nested/deep.js"] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "{path} was not packed: {:?}",
            analysis.files
        );
    }
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/cmds/ignored.mjs")),
        "{:?}",
        analysis.files
    );
}

#[test]
fn compiled_typescript_yargs_factory_chain_records_command_dir() {
    let mut fixtures = yargs_package().to_vec();
    fixtures.extend([
        (
            "/app/main.cjs",
            "var __importDefault = (this && this.__importDefault) || function (mod) {\n\
               return (mod && mod.__esModule) ? mod : { 'default': mod };\n\
             };\n\
             const yargs_1 = __importDefault(require('yargs'));\n\
             const helpers_1 = { hideBin: () => [] };\n\
             (0, yargs_1.default)(helpers_1.hideBin(process.argv))\n\
               .usage('usage')\n\
               .commandDir('commands')\n\
               .strict();\n",
        ),
        (
            "/app/commands/run.js",
            "module.exports = { command: 'run' };\n",
        ),
    ]);
    let fs = MemoryFs::new(&fixtures);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/commands/run.js")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn yargs_builder_parameter_command_dir_is_followed() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('./commands/space.js');\n"),
        (
            "/app/commands/space.js",
            "exports.builder = function (yargs) {\n\
               return yargs.usage('space').commandDir('../space_cmds');\n\
             };\n",
        ),
        (
            "/app/space_cmds/list.js",
            "module.exports = { command: 'list' };\n",
        ),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/space_cmds/list.js")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn esm_yargs_and_node_gyp_build_imports_are_followed() {
    let addon = "/app/node_modules/widget/prebuilds/linux-x64/node.napi.node".to_owned();
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"module"}"#),
        (
            "/app/main.mjs",
            "import yargs from 'yargs';\n\
             import load from 'node-gyp-build';\n\
             yargs.commandDir('cmds');\n\
             load('/app/node_modules/widget');\n",
        ),
        (
            "/app/node_modules/yargs/package.json",
            r#"{"name":"yargs","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/yargs/index.js",
            "module.exports = { commandDir() {} };\n",
        ),
        (
            "/app/node_modules/node-gyp-build/package.json",
            r#"{"name":"node-gyp-build","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/node-gyp-build/index.js",
            "module.exports = (dir) => dir;\n",
        ),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.js"}"#,
        ),
        ("/app/node_modules/widget/index.js", "module.exports = 1;\n"),
        ("/app/cmds/list.js", "export default { command: 'list' };\n"),
        (addon.as_str(), "fake addon"),
    ]);
    let analysis =
        analyze_target_with_dirs(Path::new("/app/main.mjs"), &fs, linux_x64_glibc).unwrap();
    assert!(
        analysis.files.contains(&PathBuf::from("/app/cmds/list.js")),
        "{:?}",
        analysis.files
    );
    assert!(
        analysis.files.contains(&PathBuf::from(&addon)),
        "{addon} was not packed: {:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn unrelated_command_dir_is_left_alone() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const scanner = { commandDir() {} };\nscanner.commandDir('cmds');\n",
        ),
        ("/app/cmds/plugin.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/cmds/plugin.js")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn require_directory_includes_modules_and_json_defaults() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/require-directory/package.json",
            r#"{"name":"require-directory","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/require-directory/index.js",
            "module.exports = (module, path) => ({});\n",
        ),
        (
            "/app/main.cjs",
            "const requireDirectory = require('require-directory');\nmodule.exports = requireDirectory(module, './routes');\n",
        ),
        ("/app/routes/home.js", "module.exports = 1;\n"),
        ("/app/routes/config.json", "{\"value\":2}\n"),
        ("/app/routes/UPPER.JS", "module.exports = 3;\n"),
        ("/app/routes/ignored.cjs", "module.exports = 4;\n"),
        ("/app/routes/nested/deep.json", "{\"value\":5}\n"),
        ("/app/routes/NOTES.md", "docs\n"),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in [
        "/app/routes/home.js",
        "/app/routes/config.json",
        "/app/routes/UPPER.JS",
        "/app/routes/nested/deep.json",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "{path} was not packed: {:?}",
            analysis.files
        );
    }
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/routes/NOTES.md")),
        "{:?}",
        analysis.files
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/routes/ignored.cjs"))
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn require_directory_honors_literal_options() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/require-directory/package.json",
            r#"{"name":"require-directory","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/require-directory/index.js",
            "module.exports = (module, path) => ({});\n",
        ),
        (
            "/app/main.cjs",
            "const rd = require('require-directory');\nrd(module, './routes', { recurse: false, extensions: ['cjs'] });\n",
        ),
        ("/app/routes/one.cjs", "module.exports = 1;\n"),
        ("/app/routes/two.js", "module.exports = 2;\n"),
        ("/app/routes/nested/three.cjs", "module.exports = 3;\n"),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/routes/one.cjs")),
        "{:?}",
        analysis.files
    );
    for path in ["/app/routes/two.js", "/app/routes/nested/three.cjs"] {
        assert!(
            !analysis.files.contains(&PathBuf::from(path)),
            "{path} was packed: {:?}",
            analysis.files
        );
    }
}

#[test]
fn a_missing_command_dir_warns_with_its_path() {
    let mut fixtures = yargs_package().to_vec();
    fixtures.push((
        "/app/main.cjs",
        "require('yargs').commandDir('./missing');\n",
    ));
    let fs = MemoryFs::new(&fixtures);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    let warning = analysis
        .warnings
        .iter()
        .find(|warning| warning.message.contains("commandDir"))
        .unwrap_or_else(|| panic!("expected commandDir warning: {:?}", analysis.warnings));
    assert!(!warning.strict, "{warning:?}");
    assert!(
        warning.message.replace('\\', "/").contains("/app/missing"),
        "{warning:?}"
    );
}

fn node_gyp_build_fixture(binding: &str, prebuild_files: &[(&str, &str)]) -> MemoryFs {
    let mut fixtures = vec![
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        ("/app/node_modules/widget/index.cjs", binding),
        (
            "/app/node_modules/node-gyp-build/package.json",
            r#"{"name":"node-gyp-build","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/node-gyp-build/index.js",
            "module.exports = (dir) => dir;\nmodule.exports.path = (dir) => dir;\n",
        ),
    ];
    for file in prebuild_files {
        fixtures.push(*file);
    }
    MemoryFs::new(&fixtures)
}

#[test]
fn node_gyp_build_selects_warns_or_skips_dynamic_directories() {
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let glibc = "/app/node_modules/widget/prebuilds/linux-x64/node.napi.glibc.node";
    let musl = "/app/node_modules/widget/prebuilds/linux-x64/node.napi.musl.node";
    let darwin = "/app/node_modules/widget/prebuilds/darwin-x64+arm64/node.napi.node";
    let win = "/app/node_modules/widget/prebuilds/win32-x64/node.napi.node";
    let release = "/app/node_modules/widget/build/Release/widget.node";
    let static_lib = "/app/node_modules/widget/build/Release/widget.a";
    let binding = "module.exports = require('node-gyp-build')(__dirname);\n";

    for (files, included, excluded) in [
        (
            &[
                (glibc, "node-glibc"),
                (musl, "node-musl"),
                (darwin, "node-universal"),
                (win, "node-windows"),
            ][..],
            glibc,
            &[musl, darwin, win][..],
        ),
        (
            &[(release, "release addon"), (glibc, "prebuild")][..],
            release,
            &[glibc][..],
        ),
        (
            &[(release, "release addon"), (static_lib, "static library")][..],
            release,
            &[static_lib][..],
        ),
    ] {
        let fs = node_gyp_build_fixture(binding, files);
        let analysis =
            analyze_for_target(Path::new("/app/main.cjs"), &fs, linux_x64_glibc).unwrap();
        assert!(
            analysis.files.contains(&PathBuf::from(included)),
            "{:?}",
            analysis.files
        );
        for path in excluded {
            assert!(
                !analysis.files.contains(&PathBuf::from(path)),
                "{path}: {:?}",
                analysis.files
            );
        }
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    let missing = analyze(
        Path::new("/app/main.cjs"),
        &node_gyp_build_fixture(binding, &[]),
    )
    .unwrap();
    let warning = missing
        .warnings
        .iter()
        .find(|warning| warning.message.contains("node-gyp-build"))
        .unwrap_or_else(|| panic!("expected node-gyp-build warning: {:?}", missing.warnings));
    assert!(!warning.strict, "{warning:?}");
    assert!(!warning.message.contains("--"), "{warning:?}");
    assert!(
        matches!(
            &warning.hint,
            Some(crate::WarningHint::IncludeSpecificPath(path))
                if path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .starts_with("/app/node_modules/widget/prebuilds/")
        ),
        "{warning:?}"
    );

    let dynamic = analyze(
        Path::new("/app/main.cjs"),
        &node_gyp_build_fixture(
            "const load = require('node-gyp-build');\nmodule.exports = load(process.argv[2]);\n",
            &[],
        ),
    )
    .unwrap();
    assert!(
        !dynamic
            .warnings
            .iter()
            .any(|warning| warning.message.contains("node-gyp-build")),
        "{:?}",
        dynamic.warnings
    );
}

#[test]
fn compiled_typescript_node_gyp_build_binding_includes_prebuilds() {
    let addon = "/app/node_modules/usb/prebuilds/linux-x64/node.napi.node".to_owned();
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('usb');\n"),
        (
            "/app/node_modules/usb/package.json",
            r#"{"name":"usb","main":"dist/usb/bindings.js"}"#,
        ),
        (
            "/app/node_modules/usb/dist/usb/bindings.js",
            "var __importDefault = (this && this.__importDefault) || function (mod) {\n\
               return (mod && mod.__esModule) ? mod : { 'default': mod };\n\
             };\n\
             const path_1 = require('path');\n\
             const node_gyp_build_1 = __importDefault(require('node-gyp-build'));\n\
             const usb = (0, node_gyp_build_1.default)(process.env.NODE_USB_PATH || (0, path_1.join)(__dirname, '..', '..'));\n\
             module.exports = usb;\n",
        ),
        (
            "/app/node_modules/node-gyp-build/package.json",
            r#"{"name":"node-gyp-build","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/node-gyp-build/index.js",
            "module.exports = (dir) => dir;\n",
        ),
        (addon.as_str(), "fake usb addon"),
    ]);
    let analysis = analyze_for_target(Path::new("/app/main.cjs"), &fs, linux_x64_glibc).unwrap();
    assert!(
        analysis.files.contains(&PathBuf::from(&addon)),
        "{addon} was not packed: {:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

fn bindings_fixture(binding: &str, addon_files: &[(&str, &str)]) -> MemoryFs {
    let mut fixtures = vec![
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        ("/app/node_modules/widget/index.cjs", binding),
        (
            "/app/node_modules/bindings/package.json",
            r#"{"name":"bindings","main":"bindings.js"}"#,
        ),
        (
            "/app/node_modules/bindings/bindings.js",
            "module.exports = (name) => name;\n",
        ),
    ];
    for file in addon_files {
        fixtures.push(*file);
    }
    MemoryFs::new(&fixtures)
}

#[test]
fn bindings_resolves_warns_or_ignores_dynamic_name() {
    let addon = "/app/node_modules/widget/build/Release/widget.node";
    let static_binding = "module.exports = require('bindings')('widget.node');\n";

    let found = analyze(
        Path::new("/app/main.cjs"),
        &bindings_fixture(static_binding, &[(addon, "release addon")]),
    )
    .unwrap();
    assert!(
        found.files.contains(&PathBuf::from(addon)),
        "{:?}",
        found.files
    );
    assert!(found.warnings.is_empty(), "{:?}", found.warnings);

    let missing = analyze(
        Path::new("/app/main.cjs"),
        &bindings_fixture(static_binding, &[]),
    )
    .unwrap();
    let warning = missing
        .warnings
        .iter()
        .find(|warning| warning.message.contains("bindings package"))
        .unwrap_or_else(|| panic!("expected bindings warning: {:?}", missing.warnings));
    assert!(!warning.strict, "{warning:?}");
    assert!(
        warning
            .message
            .replace('\\', "/")
            .contains("/app/node_modules/widget"),
        "{warning:?}"
    );

    let dynamic = analyze(
        Path::new("/app/main.cjs"),
        &bindings_fixture(
            "const load = require('bindings');\nmodule.exports = load(process.argv[2]);\n",
            &[],
        ),
    )
    .unwrap();
    assert!(
        !dynamic
            .warnings
            .iter()
            .any(|warning| warning.message.contains("bindings package")),
        "{:?}",
        dynamic.warnings
    );
}

fn require_addon_fixture(binding: &str, prebuild_files: &[(&str, &str)]) -> MemoryFs {
    let mut fixtures = vec![
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","version":"1.2.3","main":"index.cjs"}"#,
        ),
        ("/app/node_modules/widget/index.cjs", binding),
        (
            "/app/node_modules/require-addon/package.json",
            r#"{"name":"require-addon","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/require-addon/index.js",
            "module.exports = (specifier, parent) => parent;\n",
        ),
    ];
    for file in prebuild_files {
        fixtures.push(*file);
    }
    MemoryFs::new(&fixtures)
}

#[test]
fn require_addon_handles_matching_direct_missing_and_dynamic_calls() {
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let matching = "/app/node_modules/widget/prebuilds/linux-x64/widget.node";
    let omitted = [
        "/app/node_modules/widget/prebuilds/linux-x64/other.node",
        "/app/node_modules/widget/prebuilds/darwin-arm64/widget.node",
    ];
    let assigned = "require.addon = require('require-addon');\nmodule.exports = require.addon('.', __filename);\n";

    let fs = require_addon_fixture(
        assigned,
        &[
            (matching, "matching prebuild"),
            (omitted[0], "other addon"),
            (omitted[1], "darwin prebuild"),
        ],
    );
    let analysis = analyze_for_target(Path::new("/app/main.cjs"), &fs, linux_x64_glibc).unwrap();
    assert!(
        analysis.files.contains(&PathBuf::from(matching)),
        "{:?}",
        analysis.files
    );
    for path in omitted {
        assert!(
            !analysis.files.contains(&PathBuf::from(path)),
            "{path} was packed: {:?}",
            analysis.files
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let direct_fs = require_addon_fixture(
        "module.exports = require('require-addon')('.', __filename);\n",
        &[(matching, "matching prebuild")],
    );
    let direct =
        analyze_for_target(Path::new("/app/main.cjs"), &direct_fs, linux_x64_glibc).unwrap();
    assert!(
        direct.files.contains(&PathBuf::from(matching)),
        "{:?}",
        direct.files
    );
    assert!(direct.warnings.is_empty(), "{:?}", direct.warnings);

    let missing_fs = require_addon_fixture(assigned, &[]);
    let missing =
        analyze_for_target(Path::new("/app/main.cjs"), &missing_fs, linux_x64_glibc).unwrap();
    let warning = missing
        .warnings
        .iter()
        .find(|warning| warning.message.contains("require-addon"))
        .unwrap_or_else(|| panic!("expected require-addon warning: {:?}", missing.warnings));
    assert!(!warning.strict, "{warning:?}");
    assert!(!warning.message.contains("--"), "{warning:?}");
    assert!(
        matches!(
            &warning.hint,
            Some(crate::WarningHint::IncludeSpecificPath(path))
                if path.to_string_lossy().replace('\\', "/")
                    == "/app/node_modules/widget/prebuilds/linux-x64"
        ),
        "{warning:?}"
    );

    let dynamic_fs = require_addon_fixture(
        "require.addon = require('require-addon');\nmodule.exports = require.addon('.', process.argv[2]);\n",
        &[(matching, "matching prebuild")],
    );
    let dynamic =
        analyze_for_target(Path::new("/app/main.cjs"), &dynamic_fs, linux_x64_glibc).unwrap();
    assert!(
        !dynamic
            .warnings
            .iter()
            .any(|warning| warning.message.contains("require-addon")),
        "{:?}",
        dynamic.warnings
    );
    assert!(!dynamic.files.contains(&PathBuf::from(matching)));
}

#[test]
fn package_root_directory_scans_follow_nested_same_file_helpers() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/scanner/package.json",
            r#"{"name":"scanner","main":"lib/index.js"}"#,
        ),
        (
            "/app/node_modules/scanner/lib/index.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst PACKAGE_ROOT = path.resolve(__dirname, '..');\nconst ADDONS_DIR = 'skills';\nfunction discover(packageRoot) {\n  const addonsRoot = path.join(packageRoot, ADDONS_DIR);\n  return listEntries(addonsRoot);\n}\nfunction listEntries(dir) {\n  try { return fs.readdirSync(dir); } catch { return []; }\n}\nconst names = discover(PACKAGE_ROOT);\nmodule.exports = names;\n",
        ),
        ("/app/node_modules/scanner/skills/one/SKILL.md", "# one\n"),
    ]);
    let analysis =
        analyze_with_dirs(Path::new("/app/node_modules/scanner/lib/index.js"), &fs).unwrap();
    assert!(
        analysis
            .static_dirs
            .contains_key(Path::new("/app/node_modules/scanner/skills")),
        "{:?}",
        analysis.static_dirs
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/scanner/skills/one/SKILL.md")),
        "{:?}",
        analysis.data_files
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "fixture exercises the complete oclif package layout in one analysis"
)]
fn oclif_manifest_includes_commands_help_hooks_and_plugins() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/@subsquid/cli/package.json",
            r#"{
                "name": "@subsquid/cli",
                "bin": {"sqd": "./bin/run.js"},
                "dependencies": {
                    "@oclif/core": "3.27.0",
                    "@oclif/plugin-demo": "1.0.0"
                },
                "oclif": {
                    "commands": {"strategy": "pattern", "target": "./lib/commands"},
                    "helpClass": "./lib/help",
                    "hooks": {"command_not_found": "./lib/hooks/command_not_found"},
                    "plugins": ["@oclif/plugin-demo"]
                }
            }"#,
        ),
        (
            "/app/node_modules/@subsquid/cli/bin/run.js",
            "const oclif = require('@oclif/core');\n",
        ),
        (
            "/app/node_modules/@oclif/core/package.json",
            r#"{"name":"@oclif/core","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@oclif/core/index.js",
            "module.exports = { execute() {} };\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/commands/hello.js",
            "module.exports = require('../shared.js');\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/commands/hello.spec.js",
            "module.exports = require('./missing-spec-dependency');\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/commands/types.d.ts",
            "declare const command: unknown;\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/shared.js",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/help.js",
            "module.exports = class Help {};\n",
        ),
        (
            "/app/node_modules/@subsquid/cli/lib/hooks/command_not_found.js",
            "module.exports = () => {};\n",
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/package.json",
            r#"{
                "name": "@oclif/plugin-demo",
                "version": "1.0.0",
                "exports": "./lib/index.js",
                "oclif": {
                    "commands": "./lib/commands",
                    "hooks": {"init": ["./lib/hooks/init.js"]}
                }
            }"#,
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/oclif.manifest.json",
            r#"{"commands":{},"version":"1.0.0"}"#,
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/lib/index.js",
            "module.exports = () => {};\n",
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/lib/commands/demo.js",
            "module.exports = require('./extra.js');\n",
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/lib/commands/extra.js",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/@oclif/plugin-demo/lib/hooks/init.js",
            "module.exports = () => {};\n",
        ),
        ("/app/node_modules/@oclif/plugin-demo/README.md", "docs\n"),
        (
            "/app/node_modules/@oclif/plugin-demo/lib/demo.test.js",
            "require('missing-plugin-test-dependency');\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/@subsquid/cli/bin/run.js"), &fs).unwrap();
    for expected in [
        "/app/node_modules/@subsquid/cli/lib/commands/hello.js",
        "/app/node_modules/@subsquid/cli/lib/shared.js",
        "/app/node_modules/@subsquid/cli/lib/help.js",
        "/app/node_modules/@subsquid/cli/lib/hooks/command_not_found.js",
        "/app/node_modules/@oclif/plugin-demo/lib/commands/demo.js",
        "/app/node_modules/@oclif/plugin-demo/lib/commands/extra.js",
        "/app/node_modules/@oclif/plugin-demo/lib/hooks/init.js",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(expected)),
            "missing {expected}: {:?}",
            analysis.files
        );
    }
    for expected_data in [
        "/app/node_modules/@oclif/plugin-demo/oclif.manifest.json",
        "/app/node_modules/@oclif/plugin-demo/package.json",
    ] {
        assert!(
            analysis.data_files.contains(&PathBuf::from(expected_data)),
            "missing {expected_data}: {:?}",
            analysis.data_files
        );
    }
    for excluded in [
        "/app/node_modules/@subsquid/cli/lib/commands/hello.spec.js",
        "/app/node_modules/@subsquid/cli/lib/commands/types.d.ts",
        "/app/node_modules/@oclif/plugin-demo/README.md",
        "/app/node_modules/@oclif/plugin-demo/lib/demo.test.js",
    ] {
        assert!(
            !analysis.files.contains(&PathBuf::from(excluded))
                && !analysis.data_files.contains(&PathBuf::from(excluded)),
            "packed excluded {excluded}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn target_platform_maps_rust_triples_and_evaluates_npm_constraints() {
    for (triple, expected) in [
        (
            "x86_64-unknown-linux-gnu",
            Some(("linux", "x64", Some("glibc"))),
        ),
        (
            "aarch64-unknown-linux-musl",
            Some(("linux", "arm64", Some("musl"))),
        ),
        ("aarch64-apple-darwin", Some(("darwin", "arm64", None))),
        ("x86_64-pc-windows-gnu", Some(("win32", "x64", None))),
        ("x86_64-pc-windows-msvc", Some(("win32", "x64", None))),
        ("i686-pc-windows-msvc", Some(("win32", "ia32", None))),
        ("wasm32-unknown-unknown", None),
    ] {
        assert_eq!(
            TargetPlatform::from_triple(triple),
            expected.map(|(os, arch, libc)| TargetPlatform::new(os, arch, libc)),
            "{triple}"
        );
    }

    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let linux_arm64_musl = TargetPlatform::new("linux", "arm64", Some("musl"));
    let win_x64 = TargetPlatform::new("win32", "x64", None);
    let darwin_arm64 = TargetPlatform::new("darwin", "arm64", None);
    let s = |items: &[&str]| {
        items
            .iter()
            .map(|item| (*item).to_owned())
            .collect::<Vec<_>>()
    };

    for (platform, os, cpu, libc, expected) in [
        (linux_x64_glibc, &[][..], &[][..], &[][..], true),
        (linux_x64_glibc, &["!win32"][..], &[][..], &[][..], true),
        (win_x64, &["!win32"][..], &[][..], &[][..], false),
        (
            linux_x64_glibc,
            &["linux", "darwin"][..],
            &["x64"][..],
            &["glibc"][..],
            true,
        ),
        (
            linux_arm64_musl,
            &["linux"][..],
            &["arm64"][..],
            &["glibc"][..],
            false,
        ),
        (
            linux_arm64_musl,
            &["linux"][..],
            &["!x64"][..],
            &["!glibc"][..],
            true,
        ),
        (
            darwin_arm64,
            &["darwin", "!darwin"][..],
            &[][..],
            &[][..],
            false,
        ),
        (darwin_arm64, &[][..], &[][..], &["glibc"][..], false),
        (darwin_arm64, &[][..], &[][..], &["!musl"][..], true),
    ] {
        assert_eq!(
            platform.matches_constraints(&s(os), &s(cpu), &s(libc)),
            expected,
            "{platform:?} {os:?} {cpu:?} {libc:?}"
        );
    }
}

#[test]
fn cross_target_filters_wrong_platform_optional_packages_and_missing_warnings() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","optionalDependencies":{"fsevents":"2.3.3","@scope/pkg-linux-x64-glibc":"1.0.0","@scope/pkg-linux-x64-musl":"1.0.0","@scope/pkg-darwin-arm64":"1.0.0","generic-optional":"1.0.0"}}"#,
        ),
        (
            "/app/main.cjs",
            r"
require('fsevents');
require('@scope/pkg-linux-x64-glibc');
require('@scope/pkg-linux-x64-musl');
require('@scope/pkg-darwin-arm64');
require('generic-optional');
",
        ),
        (
            "/app/node_modules/fsevents/package.json",
            r#"{"name":"fsevents","os":["darwin"],"main":"index.js"}"#,
        ),
        (
            "/app/node_modules/fsevents/index.js",
            "module.exports = require('./fsevents.node');\n",
        ),
        (
            "/app/node_modules/@scope/pkg-linux-x64-glibc/package.json",
            r#"{"name":"@scope/pkg-linux-x64-glibc","os":["linux"],"cpu":["x64"],"libc":["glibc"],"main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@scope/pkg-linux-x64-glibc/index.js",
            "module.exports = 'glibc';\n",
        ),
        (
            "/app/node_modules/@scope/pkg-linux-x64-musl/package.json",
            r#"{"name":"@scope/pkg-linux-x64-musl","os":["linux"],"cpu":["x64"],"libc":["musl"],"main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@scope/pkg-linux-x64-musl/index.js",
            "module.exports = require('./missing-musl.node');\n",
        ),
    ]);
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let analysis = analyze_for_target(Path::new("/app/main.cjs"), &fs, linux_x64_glibc).unwrap();

    assert!(
        analysis.files.contains(&PathBuf::from(
            "/app/node_modules/@scope/pkg-linux-x64-glibc/index.js"
        )),
        "{:?}",
        analysis.files
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/fsevents/index.js")),
        "{:?}",
        analysis.files
    );
    assert!(
        !analysis.files.contains(&PathBuf::from(
            "/app/node_modules/@scope/pkg-linux-x64-musl/index.js"
        )),
        "{:?}",
        analysis.files
    );
    assert!(
        !analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("darwin-arm64")
                || warning.message.contains("fsevents")
                || warning.message.contains("missing-musl")),
        "unexpected wrong-platform warnings: {:?}",
        analysis.warnings
    );
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("generic-optional")),
        "expected warning for generic missing optional dependency: {:?}",
        analysis.warnings
    );
}

#[test]
fn computed_platform_resolve_checks_manifest_libc_even_when_name_matches() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/cli/package.json",
            r#"{"name":"cli","optionalDependencies":{"@scope/linux-x64":"1.0.0"}}"#,
        ),
        (
            "/app/node_modules/cli/bin.js",
            "const pkg = process.platform + '-' + process.arch;\nrequire.resolve(`@scope/${pkg}/package.json`);\n",
        ),
        (
            "/app/node_modules/@scope/linux-x64/package.json",
            r#"{"name":"@scope/linux-x64","os":["linux"],"cpu":["x64"],"libc":["musl"]}"#,
        ),
        ("/app/node_modules/@scope/linux-x64/cli-bin", "musl binary"),
    ]);
    let linux_x64_glibc = TargetPlatform::new("linux", "x64", Some("glibc"));
    let analysis = analyze_target_with_dirs(
        Path::new("/app/node_modules/cli/bin.js"),
        &fs,
        linux_x64_glibc,
    )
    .unwrap();
    assert!(
        !analysis
            .data_files
            .contains(&PathBuf::from("/app/node_modules/@scope/linux-x64/cli-bin")),
        "{:?}",
        analysis.data_files
    );
}

fn node_pre_gyp_fixture(manifest: &str, binding: &str, addon_files: &[(&str, &str)]) -> MemoryFs {
    let mut fixtures = vec![
        ("/app/main.cjs", "require('widget');\n"),
        ("/app/node_modules/widget/package.json", manifest),
        ("/app/node_modules/widget/index.cjs", binding),
        (
            "/app/node_modules/@mapbox/node-pre-gyp/package.json",
            r#"{"name":"@mapbox/node-pre-gyp","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@mapbox/node-pre-gyp/index.js",
            "exports.find = () => '';\n",
        ),
    ];
    fixtures.extend_from_slice(addon_files);
    MemoryFs::new(&fixtures)
}

#[test]
fn node_pre_gyp_includes_only_target_addon_from_binary_template_and_scan() {
    let manifest = r#"{
  "name": "widget",
  "version": "1.2.3",
  "main": "index.cjs",
  "binary": {
    "module_name": "widget",
    "module_path": "./lib/binding/napi-v{napi_build_version}-{platform}-{libc}-{arch}",
    "napi_versions": [3, 6]
  }
}"#;
    let code = r"
const binary = require('@mapbox/node-pre-gyp');
const path = require('path');
module.exports = require(binary.find(path.resolve(path.join(__dirname, './package.json'))));
";
    let glibc_addon = "/app/node_modules/widget/lib/binding/napi-v6-linux-glibc-x64/widget.node";
    let musl_addon = "/app/node_modules/widget/lib/binding/napi-v6-linux-musl-x64/widget.node";
    let darwin_addon =
        "/app/node_modules/widget/lib/binding/napi-v6-darwin-unknown-arm64/widget.node";
    let fs = node_pre_gyp_fixture(
        manifest,
        code,
        &[
            (glibc_addon, "glibc"),
            (musl_addon, "musl"),
            (darwin_addon, "darwin"),
        ],
    );
    let analysis = analyze_for_target(
        Path::new("/app/main.cjs"),
        &fs,
        TargetPlatform::new("linux", "x64", Some("glibc")),
    )
    .unwrap();
    assert!(analysis.files.contains(&PathBuf::from(glibc_addon)));
    assert!(!analysis.files.contains(&PathBuf::from(musl_addon)));
    assert!(!analysis.files.contains(&PathBuf::from(darwin_addon)));
    assert!(
        !analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("node-pre-gyp")),
        "{:?}",
        analysis.warnings
    );

    let destructured_code = r"
const { find } = require('@mapbox/node-pre-gyp');
const path = require('path');
module.exports = require(find(path.resolve(__dirname, 'package.json')));
";
    let fs_scan = node_pre_gyp_fixture(
        r#"{"name":"widget","main":"index.cjs"}"#,
        destructured_code,
        &[(glibc_addon, "glibc"), (musl_addon, "musl")],
    );
    let scanned = analyze_for_target(
        Path::new("/app/main.cjs"),
        &fs_scan,
        TargetPlatform::new("linux", "x64", Some("musl")),
    )
    .unwrap();
    assert!(scanned.files.contains(&PathBuf::from(musl_addon)));
    assert!(!scanned.files.contains(&PathBuf::from(glibc_addon)));

    let fs_missing = node_pre_gyp_fixture(manifest, code, &[]);
    let missing = analyze_for_target(
        Path::new("/app/main.cjs"),
        &fs_missing,
        TargetPlatform::new("linux", "x64", Some("glibc")),
    )
    .unwrap();
    let warning = missing
        .warnings
        .iter()
        .find(|warning| warning.message.contains("node-pre-gyp package"))
        .unwrap_or_else(|| panic!("expected node-pre-gyp warning: {:?}", missing.warnings));
    assert!(!warning.strict, "{warning:?}");
}

#[test]
fn pkg_assets_brace_glob_patterns_expand_all_alternatives() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","pkg":{"assets":["assets/**/*.{json,wasm}"]}}"#,
        ),
        ("/app/main.js", "console.log('ready');\n"),
        ("/app/assets/data/schema.json", "{}"),
        ("/app/assets/bin/core.wasm", "wasm"),
        ("/app/assets/notes.txt", "ignored"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/assets/data/schema.json")),
        "{:?}",
        analysis.data_files
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/assets/bin/core.wasm")),
        "{:?}",
        analysis.data_files
    );
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/assets/notes.txt")),
        "{:?}",
        analysis.data_files
    );
}
