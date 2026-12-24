use std::fs;
use std::path::Path;

use super::support::{TempDir, fake_link_kit, run_pack, run_pack_raw};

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
    fs::write(package.join("bin/tool.js"), "module.exports = 42;\n").expect("write declared bin");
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
