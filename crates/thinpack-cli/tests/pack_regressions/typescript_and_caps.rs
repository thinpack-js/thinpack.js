use std::fs;
use std::path::Path;
use std::process::Output;

use super::support::{TempDir, fake_link_kit, run_pack};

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
