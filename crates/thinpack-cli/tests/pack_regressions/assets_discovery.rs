use std::fs;
use std::path::Path;

use super::support::{TempDir, fake_link_kit, run_pack};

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
    fs::write(root.join("package.json"), r#"{ "name": "app" }"#).expect("write project manifest");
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
    fs::create_dir_all(directory.path().join("node_modules/pkg/lib")).expect("create package lib");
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
    let expected = format!("/app/node_modules/widget/prebuilds/{platform}-{arch}/node.napi.node");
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
    fs::write(project.join("lib/formatters/meta.json"), "[]\n").expect("write formatter metadata");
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
