use std::fs;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Command;

use super::support::{TempDir, fake_link_kit, run_pack};
#[cfg(target_os = "linux")]
use super::support::{all_capability_names, copy_cli, run_pack_raw, run_with_timeout};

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
    assert_eq!(pack.manifest.entry, "/__thinpack__/main.cjs");
    let entry = pack
        .manifest
        .files
        .iter()
        .find(|file| file.path == "/__thinpack__/main.cjs")
        .expect("packed CJS entry");
    assert_eq!(pack.slice_of(entry).as_deref(), Some(source.as_bytes()));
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
    fs::write(dependency.join("index.js"), "module.exports = 1;\n").expect("write hoisted module");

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
fn optional_dependencies_above_the_project_root_are_left_out() {
    for (name, manifest, source) in [
        (
            "guarded-hoisted-dependency",
            r#"{ "name": "app" }"#,
            "try { require('hoisted'); } catch {}\n",
        ),
        (
            "optional-hoisted-dependency",
            r#"{ "name": "app", "optionalDependencies": { "hoisted": "1" } }"#,
            "require('hoisted');\n",
        ),
    ] {
        let directory = TempDir::new(name);
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(project.join("package.json"), manifest).expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, source).expect("write entry");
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
            "{name}: pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional module resolves outside the project root"),
            "{name}: {error}"
        );
        assert!(error.contains("hoisted/index.js"), "{name}: {error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("hoisted")),
            "{name}: packed an unreachable optional module: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }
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
    assert_eq!(pack.manifest.entry, "/__thinpack__/packages/app/main.js");
    let files: Vec<&str> = pack
        .manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    for expected in [
        "/__thinpack__/package.json",
        "/__thinpack__/packages/app/package.json",
        "/__thinpack__/packages/app/main.js",
        "/__thinpack__/node_modules/hoisted/package.json",
        "/__thinpack__/node_modules/hoisted/index.js",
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
    assert_eq!(pack.manifest.entry, "/__thinpack__/packages/app/main.js");
    let files: Vec<&str> = pack
        .manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert!(
        files.contains(
            &"/__thinpack__/node_modules/.pnpm/hoisted@1.0.0/node_modules/hoisted/index.js"
        ),
        "{files:?}"
    );
    assert!(
        files.contains(
            &"/__thinpack__/node_modules/.pnpm/hoisted@1.0.0/node_modules/hoisted/package.json"
        ),
        "{files:?}"
    );
    assert!(
        files
            .iter()
            .all(|path| !path.starts_with("/__thinpack__/node_modules/hoisted/")),
        "packed duplicate files under the symlink path instead of canonical pnpm store: {files:?}"
    );
    assert!(
        pack.manifest
            .symlinks
            .contains(&thinpack_pack::SymlinkRecord {
                path: "/__thinpack__/node_modules/hoisted".to_owned(),
                target: "/__thinpack__/node_modules/.pnpm/hoisted@1.0.0/node_modules/hoisted"
                    .to_owned(),
            }),
        "missing virtual symlink record: {:?}",
        pack.manifest.symlinks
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
    assert_eq!(pack.manifest.entry, "/__thinpack__/project/main.js");
    let files: Vec<&str> = pack
        .manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert!(
        files.contains(&"/__thinpack__/node_modules/hoisted/index.js"),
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
    fs::write(dependency.join("index.js"), "module.exports = 1;\n").expect("write hoisted module");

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
    assert_eq!(pack.manifest.entry, "/__thinpack__/tools/tool/main.js");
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
        "/__thinpack__/node_modules/tool/package.json",
        "/__thinpack__/node_modules/tool/bin/tool.js",
        "/__thinpack__/node_modules/tool/bin/helper.js",
    ] {
        assert!(files.contains(&expected), "missing {expected}: {files:?}");
    }
    assert!(
        !files.contains(&"/__thinpack__/node_modules/tool/bin/other.js"),
        "packed an unselected bin: {files:?}"
    );
    assert!(
        !files.contains(&"/__thinpack__/node_modules/tool/unused.js"),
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
    assert_eq!(pack.manifest.entry, "/__thinpack__/bin/tool.js");
    let files: Vec<&str> = pack
        .manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert!(files.contains(&"/__thinpack__/bin/tool.js"), "{files:?}");
    assert!(files.contains(&"/__thinpack__/lib/x.js"), "{files:?}");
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
    assert!(
        !error.contains("without \"type\""),
        "unexpected typeless ESM warning: {error}"
    );

    let pack = thinpack_pack::read_from_executable(&output)
        .expect("read packed executable")
        .expect("packed payload");
    let format = pack
        .manifest
        .formats
        .iter()
        .find(|record| record.path == "/__thinpack__/main.js")
        .expect("the detected format is recorded");
    assert_eq!(format.format, thinpack_pack::Format::Esm);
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
            .any(|file| file.path == "/__thinpack__/node_modules/pkg/custom.js"),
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
            .any(|file| file.path == "/__thinpack__/node_modules/pkg/default.js"),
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
    fs::write(package.join("index.js"), "export const value = 1;\n").expect("write linked module");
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
            .any(|file| file.path == "/__thinpack__/.thinpack-external/0/linked/package.json"),
        "missing canonical linked manifest: {:?}",
        pack.manifest
            .files
            .iter()
            .map(|file| &file.path)
            .collect::<Vec<_>>()
    );
    assert!(
        pack.manifest
            .symlinks
            .contains(&thinpack_pack::SymlinkRecord {
                path: "/__thinpack__/node_modules/linked".to_owned(),
                target: "/__thinpack__/.thinpack-external/0/linked".to_owned(),
            }),
        "missing external symlink record: {:?}",
        pack.manifest.symlinks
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
            .any(|file| file.path == "/__thinpack__/lib/package.json"),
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
            .any(|file| file.path == "/__thinpack__/lib/target/package.json"),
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

#[cfg(target_os = "linux")]
fn quickjs_runtime_for_resolution() -> PathBuf {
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
        .expect("QuickJS runtime built by `cargo build -p thinpack-rt` or `cargo xtask lint`")
}

#[cfg(target_os = "linux")]
fn install_quickjs_kit_for_resolution(root: &Path) {
    let quickjs = quickjs_runtime_for_resolution();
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
fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().expect("parent")).expect("create parent");
        fs::write(&full, text).expect("write fixture");
    }
}

#[cfg(target_os = "linux")]
fn pack_and_run_quickjs(
    directory: &TempDir,
    entry: &Path,
    output: &Path,
) -> (thinpack_pack::Pack, String) {
    let root = directory.path();
    let cli = copy_cli(directory);
    install_quickjs_kit_for_resolution(root);
    let output_arg = output.to_str().expect("UTF-8 output");
    let mut args = vec!["--output", output_arg];
    for module in all_capability_names() {
        args.push("--with");
        args.push(module);
    }
    let packed = run_pack_raw(&cli, root, entry, &args);
    assert!(
        packed.status.success(),
        "pack failed:\n{}",
        String::from_utf8_lossy(&packed.stderr)
    );
    let pack = thinpack_pack::read_from_executable(output)
        .expect("read packed executable")
        .expect("packed payload");
    let run = run_with_timeout(&mut Command::new(output));
    assert!(
        run.status.success(),
        "packed binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    (pack, String::from_utf8_lossy(&run.stdout).trim().to_owned())
}

#[cfg(target_os = "linux")]
#[test]
fn pnpm_symlinks_preserve_singleton_identity_and_peer_deps_in_packed_binary() {
    let directory = TempDir::new("pnpm-symlinks-runtime");
    let root = directory.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "name": "app", "type": "commonjs" }"#),
            (
                "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/package.json",
                r#"{ "name": "shared-pkg", "version": "1.0.0", "exports": { ".": "./index.js" } }"#,
            ),
            (
                "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/index.js",
                "globalThis.__sharedLoads = (globalThis.__sharedLoads || 0) + 1;\n\
                 class SharedToken {}\n\
                 module.exports = { SharedToken, count: globalThis.__sharedLoads, token: new SharedToken() };\n",
            ),
            (
                "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/package.json",
                r#"{ "name": "peer-only", "version": "1.0.0" }"#,
            ),
            (
                "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/index.js",
                "module.exports = 'peer-ok';\n",
            ),
            (
                "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/package.json",
                r#"{ "name": "pkg-a", "version": "1.0.0" }"#,
            ),
            (
                "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/index.js",
                "const shared = require('shared-pkg');\n\
                 const peer = require('peer-only');\n\
                 module.exports = { shared, peer };\n",
            ),
            (
                "esm-consumer.mjs",
                "import shared from 'shared-pkg';\nexport default shared;\n",
            ),
            (
                "real/target.js",
                "globalThis.__linkLoads = (globalThis.__linkLoads || 0) + 1;\n\
                 module.exports = { dir: __dirname, loads: globalThis.__linkLoads };\n",
            ),
            (
                "main.js",
                "const shared = require('shared-pkg');\n\
                 const pkgA = require('pkg-a');\n\
                 const esmShared = require('./esm-consumer.mjs').default;\n\
                 const viaLink = require('./link.js');\n\
                 const viaReal = require('./real/target.js');\n\
                 console.log(JSON.stringify({\n\
                   sameInstanceOf: pkgA.shared.token instanceof shared.SharedToken,\n\
                   sharedCount: shared.count,\n\
                   pkgACount: pkgA.shared.count,\n\
                   esmSame: esmShared === shared,\n\
                   peer: pkgA.peer,\n\
                   linkDirEndsReal: viaLink.dir.endsWith('/real'),\n\
                   linkSame: viaLink === viaReal && viaLink.loads === 1,\n\
                 }));\n",
            ),
        ],
    );
    for (target, link) in [
        (
            ".pnpm/shared-pkg@1.0.0/node_modules/shared-pkg",
            "node_modules/shared-pkg",
        ),
        (".pnpm/pkg-a@1.0.0/node_modules/pkg-a", "node_modules/pkg-a"),
        (
            "../../shared-pkg@1.0.0/node_modules/shared-pkg",
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/shared-pkg",
        ),
        (
            "../../peer-only@1.0.0/node_modules/peer-only",
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/peer-only",
        ),
        ("real/target.js", "link.js"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).expect("create pnpm symlink");
    }

    let (pack, stdout) =
        pack_and_run_quickjs(&directory, &root.join("main.js"), &root.join("packed-pnpm"));
    let count_ending = |suffix: &str| {
        pack.manifest
            .files
            .iter()
            .filter(|file| file.path.ends_with(suffix))
            .count()
    };
    assert_eq!(count_ending("/shared-pkg/index.js"), 1);
    assert_eq!(count_ending("/target.js"), 1);
    assert_eq!(
        stdout,
        r#"{"sameInstanceOf":true,"sharedCount":1,"pkgACount":1,"esmSame":true,"peer":"peer-ok","linkDirEndsReal":true,"linkSame":true}"#
    );
}

#[cfg(target_os = "linux")]
#[test]
fn out_of_root_monorepo_symlinks_share_single_instance_in_packed_binary() {
    let directory = TempDir::new("monorepo-external-symlinks-runtime");
    let root = directory.path();
    let app_root = root.join("apps/cli");
    write_files(
        root,
        &[
            (
                "apps/cli/package.json",
                r#"{ "name": "cli", "type": "commonjs" }"#,
            ),
            (
                "apps/cli/node_modules/pkg-a/package.json",
                r#"{ "name": "pkg-a" }"#,
            ),
            (
                "apps/cli/node_modules/pkg-a/index.js",
                "module.exports = require('shared-pkg');\n",
            ),
            (
                "packages/shared/package.json",
                r#"{ "name": "shared-pkg", "version": "1.0.0" }"#,
            ),
            ("packages/shared/data.txt", "shared-data"),
            (
                "packages/shared/index.js",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 const leaf = require('hoisted-leaf');\n\
                 globalThis.__monoLoads = (globalThis.__monoLoads || 0) + 1;\n\
                 class MonoToken {}\n\
                 const asset = fs.readFileSync(path.join(__dirname, 'data.txt'), 'utf8');\n\
                 module.exports = { MonoToken, token: new MonoToken(), count: globalThis.__monoLoads, leaf, asset };\n",
            ),
            (
                "node_modules/hoisted-leaf/package.json",
                r#"{ "name": "hoisted-leaf" }"#,
            ),
            (
                "node_modules/hoisted-leaf/index.js",
                "module.exports = 'leaf-ok';\n",
            ),
            (
                "apps/cli/main.js",
                "const direct = require('shared-pkg');\n\
                 const indirect = require('pkg-a');\n\
                 console.log(JSON.stringify({\n\
                   sameInstanceOf: indirect.token instanceof direct.MonoToken,\n\
                   sharedCount: direct.count,\n\
                   pkgACount: indirect.count,\n\
                   leaf: direct.leaf,\n\
                   asset: direct.asset,\n\
                 }));\n",
            ),
        ],
    );
    std::os::unix::fs::symlink(
        root.join("packages/shared"),
        app_root.join("node_modules/shared-pkg"),
    )
    .expect("link shared-pkg in app");
    fs::create_dir_all(app_root.join("node_modules/pkg-a/node_modules"))
        .expect("create nested node_modules");
    std::os::unix::fs::symlink(
        root.join("packages/shared"),
        app_root.join("node_modules/pkg-a/node_modules/shared-pkg"),
    )
    .expect("link shared-pkg in pkg-a");

    let (pack, stdout) = pack_and_run_quickjs(
        &directory,
        &app_root.join("main.js"),
        &root.join("packed-monorepo"),
    );
    assert_eq!(
        pack.manifest
            .files
            .iter()
            .filter(|file| file.path.ends_with("/packages/shared/index.js"))
            .count(),
        1
    );
    assert!(pack.manifest.files.iter().all(|file| {
        !file
            .path
            .contains(root.file_name().unwrap().to_str().unwrap())
    }));
    assert_eq!(
        stdout,
        r#"{"sameInstanceOf":true,"sharedCount":1,"pkgACount":1,"leaf":"leaf-ok","asset":"shared-data"}"#
    );
}
