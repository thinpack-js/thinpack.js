use std::fs;
use std::path::Path;

use super::support::{TempDir, fake_link_kit, run_pack};

#[test]
fn a_resolved_require_and_bounded_command_directory_are_packed() {
    let directory = TempDir::new("resolved-require");
    let entry = directory.path().join("bin/main.js");
    fs::create_dir_all(directory.path().join("bin")).expect("create bin directory");
    fs::create_dir_all(directory.path().join("lib/cli")).expect("create cli directory");
    fs::create_dir_all(directory.path().join("lib/commands")).expect("create commands directory");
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
        "/__thinpack__/lib/cli/entry.js",
        "/__thinpack__/lib/commands/pkg.js",
        "/__thinpack__/lib/commands/get.js",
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
            .any(|file| file.path == "/__thinpack__/lib/commands/README.md"),
        "packed a file outside the literal suffix"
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
    assert!(
        paths.contains(&"/__thinpack__/plugins/plugin.cjs"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/plugins/nested/helper.cjs"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/extra/helper.cjs"),
        "{paths:?}"
    );
}

#[test]
fn a_scanned_dependency_template_is_packed_as_data() {
    let directory = TempDir::new("scanned-dependency-data");
    let project = directory.path().join("project");
    let package = project.join("node_modules/dep");
    fs::create_dir_all(package.join("templates/starter")).expect("create the template directory");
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
        "/__thinpack__/node_modules/dep/templates/starter/index.cjs",
        "/__thinpack__/node_modules/dep/templates/starter/package.json",
        "/__thinpack__/node_modules/dep/templates/starter/README.md",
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
        "/__thinpack__/node_modules/widget/rules/one/index.mjs",
        "/__thinpack__/node_modules/widget/rules/one/helper.mjs",
    ] {
        assert!(paths.contains(&path), "{path} was not packed: {paths:?}");
    }
    for path in [
        "/__thinpack__/node_modules/widget/tests/rule.test.cjs",
        "/__thinpack__/node_modules/widget/docs/example.mjs",
        "/__thinpack__/node_modules/widget/rules/one/README.md",
        "/__thinpack__/node_modules/widget/types/index.d.ts",
    ] {
        assert!(!paths.contains(&path), "{path} was packed: {paths:?}");
    }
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
    assert!(
        paths.contains(&"/__thinpack__/plugins/plugin.cjs"),
        "{paths:?}"
    );
    for path in [
        "/__thinpack__/root-only.cjs",
        "/__thinpack__/lookalike/lookalike.cjs",
        "/__thinpack__/vendor/extra.cjs",
        "/__thinpack__/node_modules/dep/index.js",
    ] {
        assert!(!paths.contains(&path), "{path} was packed: {paths:?}");
    }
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
        paths.contains(&"/__thinpack__/node_modules/widget/examples/demo.cjs"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/node_modules/widget/package.json"),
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
        paths.contains(&"/__thinpack__/node_modules/@babel/preset-typescript/lib/index.js"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/node_modules/@babel/plugin-transform-typescript/index.js"),
        "{paths:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_babel_config_preset_is_packed_under_a_symlinked_project_root() {
    use std::os::unix::fs::symlink;

    let directory = TempDir::new("babel-config-preset-symlink-root");
    let real_parent = directory.path().join("private/var");
    let real_root = real_parent.join("project");
    fs::create_dir_all(&real_root).expect("create real project directory");
    let link_parent = directory.path().join("var");
    symlink(&real_parent, &link_parent).expect("create macOS-style /var -> /private/var symlink");
    let root = link_parent.join("project");

    fs::write(real_root.join("package.json"), r#"{ "name": "babel-app" }"#)
        .expect("write project manifest");
    fs::write(
        real_root.join(".babelrc"),
        r#"{ "presets": ["@babel/preset-typescript"] }"#,
    )
    .expect("write babel config");
    let tool = real_root.join("node_modules/@babel/cli");
    let preset = real_root.join("node_modules/@babel/preset-typescript");
    let plugin = real_root.join("node_modules/@babel/plugin-transform-typescript");
    for dir in [&tool, &preset, &plugin] {
        fs::create_dir_all(dir).expect("create package directory");
    }
    fs::write(
        tool.join("package.json"),
        r#"{ "name": "@babel/cli", "bin": "bin/babel.js" }"#,
    )
    .expect("write tool manifest");
    fs::create_dir_all(tool.join("bin")).expect("create bin directory");
    fs::write(tool.join("bin/babel.js"), "module.exports = 1;\n").expect("write tool entry");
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
    let entry = root.join("node_modules/@babel/cli/bin/babel.js");
    let output = root.join("packed-app");
    let result = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        &root,
        &entry,
        &["--output", output.to_str().expect("output path is UTF-8")],
    );
    assert!(
        result.status.success(),
        "pack failed under symlinked root:\n{}",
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
        paths.contains(&"/__thinpack__/node_modules/@babel/preset-typescript/lib/index.js"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/node_modules/@babel/plugin-transform-typescript/index.js"),
        "{paths:?}"
    );
    assert!(
        pack.manifest.symlinks.is_empty(),
        "parent root symlink must not leak into manifest symlinks: {:?}",
        pack.manifest.symlinks
    );
}

#[test]
fn outside_root_data_file_warning_fails_under_strict() {
    let directory = TempDir::new("outside-root-data-strict");
    let root = directory.path();
    let project = root.join("project");
    fs::create_dir(&project).expect("create project directory");
    fs::write(root.join("outside.txt"), "external data\n").expect("write outside data file");
    fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
        .expect("write package manifest");
    let entry = project.join("main.js");
    fs::write(
        &entry,
        "const fs = require('node:fs');\n\
         const path = require('node:path');\n\
         console.log(fs.readFileSync(path.join(__dirname, '../outside.txt'), 'utf8'));\n",
    )
    .expect("write entry");

    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
    let non_strict_out = root.join("packed-non-strict");
    let non_strict = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &[
            "--output",
            non_strict_out.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(
        non_strict.status.success(),
        "non-strict pack failed:\n{}",
        String::from_utf8_lossy(&non_strict.stderr)
    );
    let stderr = String::from_utf8_lossy(&non_strict.stderr);
    assert!(stderr.contains("warning: data file "), "{stderr}");
    assert!(stderr.contains("is outside the project root"), "{stderr}");

    let strict_out = root.join("packed-strict");
    let strict = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &[
            "--strict",
            "--output",
            strict_out.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(
        !strict.status.success(),
        "strict pack succeeded despite outside-root data file warning"
    );
    assert!(
        !strict_out.exists(),
        "strict failure must not write an output executable"
    );
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(stderr.contains("data file "), "{stderr}");
    assert!(stderr.contains("is outside the project root"), "{stderr}");
    assert!(
        stderr.contains("--strict turns this warning into an error"),
        "{stderr}"
    );
}

#[test]
fn missing_fs_static_asset_warning_suggests_only_include() {
    let directory = TempDir::new("missing-fs-asset-hint");
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(
        &entry,
        "const fs = require('node:fs');\n\
         const path = require('node:path');\n\
         console.log(fs.readFileSync(path.join(__dirname, 'missing.txt'), 'utf8'));\n",
    )
    .expect("write entry");

    let listed = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &["--list-capabilities"],
    );
    assert!(
        listed.status.success(),
        "analysis failed:\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(stderr.contains("static asset"), "{stderr}");
    assert!(stderr.contains("--include <path>"), "{stderr}");
    assert!(
        !stderr.contains("--asset"),
        "fs static asset warning must not suggest --asset: {stderr}"
    );
}
