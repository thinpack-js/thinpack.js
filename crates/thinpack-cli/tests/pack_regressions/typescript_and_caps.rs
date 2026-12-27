use std::fs;
use std::path::Path;

use super::support::{TempDir, fake_link_kit, listed_capabilities, run_pack};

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

    assert_eq!(pack.manifest.entry, "/__thinpack__/main.ts");
    assert!(!contents("/__thinpack__/main.ts").contains(": string"));
    assert!(contents("/__thinpack__/main.ts").contains("greet(name)"));
    assert!(!contents("/__thinpack__/helper.ts").contains(": string"));
    assert!(contents("/__thinpack__/helper.ts").contains("return `hello ${name}`;"));
    // Declaration files are data the app may read, not modules: keep them
    // byte for byte even though their last extension is TypeScript.
    assert_eq!(
        contents("/__thinpack__/types.d.ts"),
        "declare const answer: number;\n"
    );
    assert_eq!(
        contents("/__thinpack__/node_modules/pkg/types.d.ts"),
        "declare const installed: number;\n"
    );
    assert!(
        pack.manifest
            .files
            .iter()
            .any(|file| file.path == "/__thinpack__/package.json"),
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
    let mut expected = listed_capabilities(&removed.stdout);
    expected.sort_unstable();
    assert_eq!(pack.manifest.capabilities, expected);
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
        let listed_names = listed_capabilities(&listed.stdout);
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
            .find(|file| file.path == "/__thinpack__/main.js")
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
        !listed_capabilities(&listed.stdout)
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
fn comma_delimited_overrides_report_unknown_names() {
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
}

#[test]
fn without_rejects_ambient_modules_and_hard_dependencies() {
    let directory = TempDir::new("without-invariants");
    let hello = directory.path().join("hello.js");
    fs::write(&hello, "console.log('hello');\n").expect("write hello entry");
    let net = directory.path().join("net.js");
    fs::write(&net, "fetch('https://example.com');\n").expect("write fetch entry");
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    // Ambient modules and their transitive hard deps cannot be excluded.
    for (module, expected_detail) in [
        ("url", "ambient"),
        ("process", "ambient"),
        ("querystring", "url"),
    ] {
        let result = run_pack(
            cli,
            directory.path(),
            &hello,
            &["--list-capabilities", "--without", module],
        );
        assert!(
            !result.status.success(),
            "--without {module} must fail:\n{}",
            String::from_utf8_lossy(&result.stdout)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains(module) && stderr.contains(expected_detail),
            "--without {module}: {stderr}"
        );
    }

    // Hard dependency `stream` of active `fetch` cannot be excluded alone.
    let stream_conflict = run_pack(
        cli,
        directory.path(),
        &net,
        &["--list-capabilities", "--without", "stream"],
    );
    assert!(
        !stream_conflict.status.success(),
        "--without stream with fetch must fail"
    );
    let stderr = String::from_utf8_lossy(&stream_conflict.stderr);
    assert!(
        stderr.contains("stream") && stderr.contains("fetch") && stderr.contains("--without"),
        "{stderr}"
    );

    // Excluding both `stream` and `fetch` succeeds cleanly.
    let without_both = run_pack(
        cli,
        directory.path(),
        &net,
        &[
            "--list-capabilities",
            "--without",
            "stream",
            "--without",
            "fetch",
        ],
    );
    assert!(
        without_both.status.success(),
        "--without stream --without fetch failed:\n{}",
        String::from_utf8_lossy(&without_both.stderr)
    );
    let names = listed_capabilities(&without_both.stdout);
    assert!(!names.iter().any(|name| name == "fetch"), "{names:?}");
    assert!(!names.iter().any(|name| name == "stream"), "{names:?}");

    // `http2` is an optional dependency of `fetch`, so `--without http2` succeeds.
    let without_http2 = run_pack(
        cli,
        directory.path(),
        &net,
        &["--list-capabilities", "--without", "http2"],
    );
    assert!(
        without_http2.status.success(),
        "--without http2 with fetch failed:\n{}",
        String::from_utf8_lossy(&without_http2.stderr)
    );
    let names = listed_capabilities(&without_http2.stdout);
    assert!(names.iter().any(|name| name == "fetch"), "{names:?}");
    assert!(!names.iter().any(|name| name == "http2"), "{names:?}");
}

#[test]
fn without_reports_transitive_dependents_for_multi_hop_conflicts() {
    let directory = TempDir::new("without-transitive");
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    // Multi-hop hard dependencies report all transitive dependents so the
    // suggested `--without` list succeeds on the first try.
    let https_entry = directory.path().join("https.js");
    fs::write(&https_entry, "require('node:https');\n").expect("write https entry");
    let https_net = run_pack(
        cli,
        directory.path(),
        &https_entry,
        &["--list-capabilities", "--without", "net"],
    );
    assert!(
        !https_net.status.success(),
        "--without net with https must fail"
    );
    let stderr = String::from_utf8_lossy(&https_net.stderr);
    assert!(
        stderr.contains("`net`")
            && stderr.contains("`http`")
            && stderr.contains("`https`")
            && stderr.contains("`tls`")
            && stderr.contains("--without net,http,https,tls"),
        "{stderr}"
    );
    let https_suggested = run_pack(
        cli,
        directory.path(),
        &https_entry,
        &["--list-capabilities", "--without", "net,http,https,tls"],
    );
    assert!(
        https_suggested.status.success(),
        "suggested --without net,http,https,tls failed:\n{}",
        String::from_utf8_lossy(&https_suggested.stderr)
    );
    let names = listed_capabilities(&https_suggested.stdout);
    for removed in ["net", "http", "https", "tls"] {
        assert!(!names.iter().any(|name| name == removed), "{names:?}");
    }

    let cluster_entry = directory.path().join("cluster.js");
    fs::write(&cluster_entry, "require('node:cluster');\n").expect("write cluster entry");
    let cluster_sd = run_pack(
        cli,
        directory.path(),
        &cluster_entry,
        &["--list-capabilities", "--without", "string_decoder"],
    );
    assert!(
        !cluster_sd.status.success(),
        "--without string_decoder with cluster must fail"
    );
    let stderr = String::from_utf8_lossy(&cluster_sd.stderr);
    assert!(
        stderr.contains("`string_decoder`")
            && stderr.contains("`cluster`")
            && stderr.contains("`net`")
            && stderr.contains("`stream`")
            && stderr.contains("--without string_decoder,cluster,net,stream"),
        "{stderr}"
    );
    let cluster_suggested = run_pack(
        cli,
        directory.path(),
        &cluster_entry,
        &[
            "--list-capabilities",
            "--without",
            "string_decoder,cluster,net,stream",
        ],
    );
    assert!(
        cluster_suggested.status.success(),
        "suggested --without string_decoder,cluster,net,stream failed:\n{}",
        String::from_utf8_lossy(&cluster_suggested.stderr)
    );
}

#[test]
fn with_and_without_overrides_enforce_hard_dependencies() {
    let directory = TempDir::new("with-and-without");
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    let hello = directory.path().join("hello.js");
    fs::write(&hello, "console.log('hello');\n").expect("write hello entry");

    let with_https_without_tls = run_pack(
        cli,
        directory.path(),
        &hello,
        &["--list-capabilities", "--with", "https", "--without", "tls"],
    );
    assert!(
        !with_https_without_tls.status.success(),
        "--with https --without tls must fail"
    );
    let stderr = String::from_utf8_lossy(&with_https_without_tls.stderr);
    assert!(
        stderr.contains("`tls`") && stderr.contains("`https`"),
        "{stderr}"
    );

    let with_dns_without_dns = run_pack(
        cli,
        directory.path(),
        &hello,
        &["--list-capabilities", "--with", "dns", "--without", "dns"],
    );
    assert!(
        with_dns_without_dns.status.success(),
        "--with dns --without dns failed:\n{}",
        String::from_utf8_lossy(&with_dns_without_dns.stderr)
    );
    let names = listed_capabilities(&with_dns_without_dns.stdout);
    assert!(!names.iter().any(|name| name == "dns"), "{names:?}");
}

#[test]
fn pack_accepts_no_bytecode_cache_flag() {
    let directory = TempDir::new("pack-no-bytecode-cache");
    let entry = directory.path().join("main.js");
    fs::write(&entry, "console.log('ok');\n").expect("write entry");
    fake_link_kit(
        &directory.path().join("link-kit"),
        env!("CARGO_PKG_VERSION"),
    );
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    let default_output = directory.path().join("packed-default");
    let default_output_arg = default_output.to_str().expect("output path is UTF-8");
    let packed_default = run_pack(
        cli,
        directory.path(),
        &entry,
        &["--output", default_output_arg],
    );
    assert!(
        packed_default.status.success(),
        "default pack failed:\n{}",
        String::from_utf8_lossy(&packed_default.stderr)
    );
    let default_manifest = thinpack_pack::read_manifest_from_executable(&default_output)
        .expect("read default manifest")
        .expect("default packed payload");
    assert!(!default_manifest.bytecode_cache);

    let output = directory.path().join("packed-app");
    let output_arg = output.to_str().expect("output path is UTF-8");
    let packed = run_pack(
        cli,
        directory.path(),
        &entry,
        &["--no-bytecode-cache", "--output", output_arg],
    );
    assert!(
        packed.status.success(),
        "pack --no-bytecode-cache failed:\n{}",
        String::from_utf8_lossy(&packed.stderr)
    );
    let manifest = thinpack_pack::read_manifest_from_executable(&output)
        .expect("read no-bytecode-cache manifest")
        .expect("no-bytecode-cache packed payload");
    assert!(!manifest.bytecode_cache);

    let enabled_output = directory.path().join("packed-enabled");
    let enabled_output_arg = enabled_output.to_str().expect("output path is UTF-8");
    let packed_enabled = run_pack(
        cli,
        directory.path(),
        &entry,
        &["--bytecode-cache", "--output", enabled_output_arg],
    );
    assert!(
        packed_enabled.status.success(),
        "pack --bytecode-cache failed:\n{}",
        String::from_utf8_lossy(&packed_enabled.stderr)
    );
    let enabled_manifest = thinpack_pack::read_manifest_from_executable(&enabled_output)
        .expect("read bytecode-cache manifest")
        .expect("bytecode-cache packed payload");
    assert!(enabled_manifest.bytecode_cache);
}

#[test]
fn list_capabilities_reports_structured_provenance_with_filenames() {
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    let dir = TempDir::new("caps-structured-provenance");
    let root = dir.path();
    fs::create_dir_all(root.join("src")).expect("create src dir");
    fs::write(root.join("package.json"), r#"{"name":"caps-prov"}"#).expect("write manifest");
    let entry = root.join("src/main.js");
    for (rel, body) in [
        (
            "src/main.js",
            "require('./intl_global.js');\n\
             require('./locale_call.js');\n\
             require('./stream_zip.js');\n\
             require('./direct_zlib.js');\n",
        ),
        (
            "src/intl_global.js",
            "module.exports = () => new Intl.Collator('en');\n",
        ),
        (
            "src/locale_call.js",
            "module.exports = () => (1234).toLocaleString('de-DE');\n",
        ),
        (
            "src/stream_zip.js",
            "const { CompressionStream } = require('node:stream/web');\n\
             module.exports = CompressionStream;\n",
        ),
        (
            "src/direct_zlib.js",
            "module.exports = require('node:zlib');\n",
        ),
    ] {
        fs::write(root.join(rel), body).expect("write fixture file");
    }

    let listed = run_pack(cli, root, &entry, &["--list-capabilities"]);
    assert!(
        listed.status.success(),
        "list-capabilities failed:\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let output = String::from_utf8_lossy(&listed.stdout);
    let rel = |p: &str| Path::new("src").join(p).display().to_string();
    let row = |name: &str| {
        output
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("missing {name} row:\n{output}"))
    };

    let intl_row = row("intl");
    assert!(
        intl_row.contains(&format!("global Intl ({})", rel("intl_global.js")))
            && intl_row.contains(&format!(
                "*.toLocaleString(locale) ({})",
                rel("locale_call.js")
            )),
        "unexpected intl provenance: {intl_row}"
    );
    let zlib_row = row("zlib");
    assert!(
        zlib_row.contains(&format!(
            "stream/web CompressionStream ({})",
            rel("stream_zip.js")
        )) && zlib_row.contains(&rel("direct_zlib.js")),
        "unexpected zlib provenance: {zlib_row}"
    );
}

#[test]
fn list_capabilities_avoids_false_intl_and_misleading_global_intl_reason() {
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    // 1. Locale-only method calls without `Intl` must report method + filename, not `global Intl`.
    let locale_only_dir = TempDir::new("caps-locale-only");
    let locale_entry = locale_only_dir.path().join("format.js");
    fs::write(
        &locale_entry,
        "console.log((42).toLocaleString('en-US'));\n",
    )
    .expect("write locale-only entry");
    let locale_out = run_pack(
        cli,
        locale_only_dir.path(),
        &locale_entry,
        &["--list-capabilities"],
    );
    assert!(locale_out.status.success());
    let locale_text = String::from_utf8_lossy(&locale_out.stdout);
    let locale_intl_row = locale_text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("intl"))
        .unwrap_or_else(|| panic!("missing intl row:\n{locale_text}"));
    assert!(
        locale_intl_row.contains("*.toLocaleString(locale) (format.js)")
            && !locale_intl_row.contains("global Intl"),
        "unexpected locale-only intl row: {locale_intl_row}"
    );

    // 2. `myObj.toLocaleString("foo")` must NOT falsely pull `intl`.
    let no_intl_dir = TempDir::new("caps-no-false-intl");
    let no_intl_entry = no_intl_dir.path().join("app.js");
    fs::write(
        &no_intl_entry,
        "const myObj = { toLocaleString(x) { return x; } };\n\
         console.log(myObj.toLocaleString('foo'));\n\
         function formatAny(obj) { return obj.toLocaleString('foo'); }\n\
         console.log(formatAny(myObj));\n",
    )
    .expect("write no-intl entry");
    let no_intl_out = run_pack(
        cli,
        no_intl_dir.path(),
        &no_intl_entry,
        &["--list-capabilities"],
    );
    assert!(no_intl_out.status.success());
    let no_intl_text = String::from_utf8_lossy(&no_intl_out.stdout);
    assert!(
        !no_intl_text
            .lines()
            .any(|line| line.split_whitespace().next() == Some("intl")),
        "myObj.toLocaleString('foo') falsely pulled intl:\n{no_intl_text}"
    );
}

#[test]
fn typeof_feature_probes_and_ts_inline_type_imports_do_not_pull_capabilities() {
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    // 1. `typeof` feature detection must not pull fetch/wasm/websocket/intl/tls/crypto.
    let typeof_dir = TempDir::new("caps-typeof-probes");
    let typeof_entry = typeof_dir.path().join("probes.js");
    fs::write(
        &typeof_entry,
        "const a = typeof fetch === 'function';\n\
         const b = typeof WebAssembly === 'object';\n\
         const c = typeof WebSocket === 'function';\n\
         const d = typeof Intl === 'object';\n\
         console.log(a, b, c, d);\n",
    )
    .expect("write typeof probes entry");
    let typeof_out = run_pack(
        cli,
        typeof_dir.path(),
        &typeof_entry,
        &["--list-capabilities"],
    );
    assert!(typeof_out.status.success(), "{typeof_out:?}");
    let typeof_text = String::from_utf8_lossy(&typeof_out.stdout);
    for forbidden in ["fetch", "wasm", "websocket", "intl", "tls", "crypto"] {
        assert!(
            !typeof_text
                .lines()
                .any(|line| line.split_whitespace().next() == Some(forbidden)),
            "typeof probe falsely selected {forbidden}:\n{typeof_text}"
        );
    }

    // 2. Inline TypeScript type-only builtin imports must not pull `fs` or `http`.
    let ts_dir = TempDir::new("caps-ts-inline-type-import");
    let ts_entry = ts_dir.path().join("app.ts");
    fs::write(
        &ts_entry,
        "import { type Stats } from 'node:fs';\n\
         import { type IncomingMessage } from 'node:http';\n\
         const check = (s: Stats | null, req: IncomingMessage | null) => Boolean(s && req);\n\
         console.log(check(null, null));\n",
    )
    .expect("write ts inline type import entry");
    let ts_out = run_pack(cli, ts_dir.path(), &ts_entry, &["--list-capabilities"]);
    assert!(ts_out.status.success(), "{ts_out:?}");
    let ts_text = String::from_utf8_lossy(&ts_out.stdout);
    for forbidden in ["fs", "http"] {
        assert!(
            !ts_text
                .lines()
                .any(|line| line.split_whitespace().next() == Some(forbidden)),
            "inline TS type import falsely selected {forbidden}:\n{ts_text}"
        );
    }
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
