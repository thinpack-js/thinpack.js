#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::native_and_runtime::{install_quickjs_link_kit, pack_all_caps};
use super::support::{TempDir, copy_cli, run_pack_raw, run_with_timeout};

fn run_cli(cli: &Path, cwd: &Path, cache_dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(cli);
    cmd.current_dir(cwd)
        .args(args)
        .env("THINPACK_CACHE", cache_dir);
    run_with_timeout(&mut cmd)
}

fn write_dynamic_trace_fixture(app_dir: &Path) -> PathBuf {
    fs::create_dir_all(app_dir.join("plugins")).expect("create plugins dir");
    fs::create_dir_all(app_dir.join("templates")).expect("create templates dir");
    fs::create_dir_all(app_dir.join("bin")).expect("create bin dir");
    fs::write(
        app_dir.join("package.json"),
        r#"{ "name": "dynamic-trace-app", "type": "module" }"#,
    )
    .expect("write manifest");

    fs::write(
        app_dir.join("plugins/alpha.mjs"),
        "export const label = 'plugin-alpha';\n",
    )
    .expect("write alpha plugin");
    fs::write(
        app_dir.join("plugins/beta.mjs"),
        "export const label = 'plugin-beta';\n",
    )
    .expect("write beta plugin");
    fs::write(
        app_dir.join("templates/greeting.txt"),
        "hello-from-template",
    )
    .expect("write template");
    let helper = app_dir.join("bin/echo-helper.sh");
    fs::write(&helper, "#!/bin/sh\necho helper-ran\n").expect("write helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");

    let entry = app_dir.join("cli.mjs");
    fs::write(
        &entry,
        r"
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const mode = process.argv[2] || 'alpha';
const modPath = './' + ['plugins', mode + '.mjs'].join('/');
const { label } = await import(modPath);

const assetName = ['templates', 'greeting.txt'].join('/');
const greeting = fs.readFileSync(path.join(import.meta.dirname, assetName), 'utf8').trim();

const builtinName = ['node', 'sqlite'].join(':');
const sqlite = process.getBuiltinModule(builtinName);
const db = new sqlite.DatabaseSync(':memory:');
const row = db.prepare('SELECT 1 + 1 AS sum').get();
db.close();

let helperOut = '';
if (mode === 'beta') {
  const helperPath = path.join(import.meta.dirname, 'bin', ['echo', 'helper.sh'].join('-'));
  helperOut = execFileSync(helperPath, [], { encoding: 'utf8' }).trim();
}

console.log(JSON.stringify({ label, greeting, sum: row.sum, helperOut }));
",
    )
    .expect("write entry");
    entry
}

fn assert_trace_provenance(cli: &Path, app_dir: &Path, entry: &Path, trace_arg: &str) {
    let listed = run_pack_raw(
        cli,
        app_dir,
        entry,
        &["--trace-file", trace_arg, "--list-files"],
    );
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let list_out = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_out.contains("plugins/alpha.mjs") && list_out.contains("runtime trace"),
        "{list_out}"
    );

    let explained = run_pack_raw(
        cli,
        app_dir,
        entry,
        &["--trace-file", trace_arg, "--explain", "sqlite"],
    );
    assert!(
        explained.status.success(),
        "{}",
        String::from_utf8_lossy(&explained.stderr)
    );
    let explain_out = String::from_utf8_lossy(&explained.stdout);
    assert!(
        explain_out.contains("capability: sqlite") && explain_out.contains("runtime trace"),
        "{explain_out}"
    );
}

#[test]
fn trace_merge_pack_explain_and_execute_dynamic_app_standalone() {
    let directory = TempDir::new("trace-pack-e2e");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    let entry = write_dynamic_trace_fixture(&app_dir);
    let trace_file = app_dir.join("thinpack.trace.json");
    let cache_dir = root.join("cache");
    let trace_arg = trace_file.to_str().expect("trace path UTF-8");
    let entry_arg = entry.to_str().expect("entry path UTF-8");

    let out_alpha = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["trace", "-o", trace_arg, entry_arg, "--", "alpha"],
    );
    assert!(
        out_alpha.status.success(),
        "trace alpha failed:\n{}",
        String::from_utf8_lossy(&out_alpha.stderr)
    );

    let out_beta = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["trace", "--merge", "-o", trace_arg, entry_arg, "--", "beta"],
    );
    assert!(
        out_beta.status.success(),
        "trace beta --merge failed:\n{}",
        String::from_utf8_lossy(&out_beta.stderr)
    );

    let trace_json = fs::read_to_string(&trace_file).expect("read trace json");
    for expected in [
        "plugins/alpha.mjs",
        "plugins/beta.mjs",
        "templates/greeting.txt",
        "bin/echo-helper.sh",
        "\"sqlite\"",
    ] {
        assert!(
            trace_json.contains(expected),
            "{expected} missing:\n{trace_json}"
        );
    }

    assert_trace_provenance(&cli, &app_dir, &entry, trace_arg);

    let binary = root.join("dynamic-trace-bin");
    pack_all_caps(
        &cli,
        &app_dir,
        &entry,
        &binary,
        &["--trace-file", trace_arg],
    );
    let pack = thinpack_pack::read_from_executable(&binary)
        .expect("read packed executable")
        .expect("packed payload");
    assert!(
        pack.manifest.capabilities.iter().any(|c| c == "sqlite"),
        "{:?}",
        pack.manifest.capabilities
    );

    let isolated = root.join("isolated-run");
    fs::create_dir_all(&isolated).expect("create isolated dir");
    let mut run_bin = Command::new(&binary);
    run_bin
        .current_dir(&isolated)
        .arg("beta")
        .env("THINPACK_CACHE", &cache_dir);
    let bin_out = run_with_timeout(&mut run_bin);
    assert!(
        bin_out.status.success(),
        "packed binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&bin_out.stdout),
        String::from_utf8_lossy(&bin_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&bin_out.stdout).trim(),
        r#"{"label":"plugin-beta","greeting":"hello-from-template","sum":2,"helperOut":"helper-ran"}"#
    );
}

#[test]
fn run_check_pack_detects_missing_capabilities_and_files_and_passes_when_covered() {
    let directory = TempDir::new("run-check-pack-e2e");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    fs::create_dir_all(app_dir.join("data")).expect("create data dir");
    fs::write(
        app_dir.join("package.json"),
        r#"{ "name": "parity-app", "type": "module" }"#,
    )
    .expect("write manifest");
    fs::write(app_dir.join("data/secret.txt"), "top-secret\n").expect("write data file");

    let entry = app_dir.join("main.mjs");
    fs::write(
        &entry,
        r"
import fs from 'node:fs';
import path from 'node:path';

const target = ['data', 'secret.txt'].join('/');
const text = fs.readFileSync(path.join(import.meta.dirname, target), 'utf8').trim();
const modName = ['node', 'sqlite'].join(':');
const sqlite = process.getBuiltinModule(modName);
console.log(text, typeof sqlite.DatabaseSync);
",
    )
    .expect("write entry");

    let cache_dir = root.join("cache");
    let entry_arg = entry.to_str().expect("entry path UTF-8");

    let out_warn = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["run", "--check-pack", entry_arg],
    );
    assert!(
        out_warn.status.success(),
        "{}",
        String::from_utf8_lossy(&out_warn.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_warn.stdout).trim(),
        "top-secret function"
    );
    let stderr_warn = String::from_utf8_lossy(&out_warn.stderr);
    assert!(
        stderr_warn.contains("missing capabilities")
            && stderr_warn.contains("sqlite")
            && stderr_warn.contains("data/secret.txt"),
        "{stderr_warn}"
    );

    let out_strict = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["run", "--check-pack", "--strict", entry_arg],
    );
    assert!(!out_strict.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_strict.stdout).trim(),
        "top-secret function"
    );
    assert!(
        String::from_utf8_lossy(&out_strict.stderr)
            .contains("pack check found runtime dependencies missed by static analysis"),
        "{}",
        String::from_utf8_lossy(&out_strict.stderr)
    );

    let clean_entry = app_dir.join("clean.mjs");
    fs::write(
        &clean_entry,
        r"
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const text = fs.readFileSync(path.join(import.meta.dirname, 'data', 'secret.txt'), 'utf8').trim();
const db = new DatabaseSync(':memory:');
db.close();
console.log(text);
",
    )
    .expect("write clean entry");
    let clean_arg = clean_entry.to_str().expect("clean path UTF-8");

    let out_clean = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["run", "--check-pack", "--strict", clean_arg],
    );
    assert!(
        out_clean.status.success(),
        "{}",
        String::from_utf8_lossy(&out_clean.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_clean.stderr).contains("pack check passed"),
        "{}",
        String::from_utf8_lossy(&out_clean.stderr)
    );
}

#[test]
fn run_check_pack_honors_thinpack_json_and_does_not_false_positive_on_ts_entry() {
    let directory = TempDir::new("run-check-pack-ts-config");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    fs::create_dir_all(app_dir.join("data")).expect("create data dir");
    fs::write(
        app_dir.join("package.json"),
        r#"{ "name": "ts-config-parity", "type": "module" }"#,
    )
    .expect("write package.json");
    fs::write(app_dir.join("data/extra.txt"), "from-config\n").expect("write extra asset");
    fs::write(
        app_dir.join("recorded.trace.json"),
        r#"{ "version": 1, "modules": [], "assets": [], "capabilities": ["sqlite"] }"#,
    )
    .expect("write trace file");
    fs::write(
        app_dir.join("thinpack.json"),
        r#"{ "include": ["data/extra.txt"], "traceFiles": ["recorded.trace.json"] }"#,
    )
    .expect("write thinpack.json");

    let entry = app_dir.join("main.ts");
    fs::write(
        &entry,
        r"
import fs from 'node:fs';
import path from 'node:path';

function readAsset(parts: string[]): string {
  return fs.readFileSync(path.join(import.meta.dirname, parts.join('/')), 'utf8').trim();
}

const text: string = readAsset(['data', 'extra.txt']);
const sqlite = process.getBuiltinModule(['node', 'sqlite'].join(':'));
const db = new sqlite.DatabaseSync(':memory:');
db.close();
console.log(text);
",
    )
    .expect("write ts entry");

    let cache_dir = root.join("cache");
    let entry_arg = entry.to_str().expect("entry path UTF-8");
    let out = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["run", "--check-pack", "--strict", entry_arg],
    );
    assert!(
        out.status.success(),
        "expected clean check-pack on .ts + thinpack.json:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "from-config");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pack check passed"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn trace_records_runtime_ts_strip_and_legacy_encoding_capabilities() {
    let directory = TempDir::new("trace-runtime-caps");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    fs::create_dir_all(&app_dir).expect("create app dir");
    fs::write(
        app_dir.join("package.json"),
        r#"{ "name": "runtime-caps-app", "type": "module" }"#,
    )
    .expect("write package.json");
    let entry = app_dir.join("main.mjs");
    fs::write(
        &entry,
        r"
import { stripTypeScriptTypes } from 'node:module';

const stripped = stripTypeScriptTypes('const n: number = 42;');
const decoded = new TextDecoder('shift_jis').decode(new Uint8Array([0x4f, 0x4b]));
console.log(stripped.includes('42'), decoded);
",
    )
    .expect("write entry");

    let trace_file = app_dir.join("caps.trace.json");
    let cache_dir = root.join("cache");
    let trace_arg = trace_file.to_str().expect("trace path UTF-8");
    let entry_arg = entry.to_str().expect("entry path UTF-8");
    let out = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &["trace", "-o", trace_arg, entry_arg],
    );
    assert!(
        out.status.success(),
        "trace failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true OK");
    let trace_json = fs::read_to_string(&trace_file).expect("read trace json");
    assert!(
        trace_json.contains("\"ts_strip\"") && trace_json.contains("\"encoding\""),
        "expected ts_strip and encoding in trace:\n{trace_json}"
    );
}

#[test]
fn trace_pack_preserves_symlinked_packages_loaded_dynamically() {
    let directory = TempDir::new("trace-symlinked-packages");
    let root = directory.path();
    let cli = copy_cli(&directory);
    install_quickjs_link_kit(root);

    let app_dir = root.join("app");
    let store = app_dir.join("node_modules/.pnpm/semv@1.0.0/node_modules/semv");
    let workspace = app_dir.join("packages/wlib");
    for (path, contents) in [
        (app_dir.join("package.json"), r#"{ "name": "app" }"#),
        (
            store.join("package.json"),
            r#"{ "name": "semv", "main": "index.js" }"#,
        ),
        (
            store.join("index.js"),
            "module.exports = (v) => v + ' via ' + require('./lib.js');\n",
        ),
        (store.join("lib.js"), "module.exports = 'semv';\n"),
        (
            workspace.join("package.json"),
            r#"{ "name": "@ws/wlib", "type": "module", "exports": "./main.js" }"#,
        ),
        (
            workspace.join("main.js"),
            "export default (v) => v + ' via wlib';\n",
        ),
        (
            app_dir.join("main.mjs"),
            "const [cjs, esm] = process.argv.slice(2);\n\
             const { createRequire } = await import('node:module');\n\
             const semv = createRequire(import.meta.url)(cjs);\n\
             const wlib = (await import(esm)).default;\n\
             console.log(semv('1.2.3'), '|', wlib('4.5.6'));\n",
        ),
    ] {
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("create fixture dir");
        fs::write(&path, contents).expect("write fixture");
    }
    fs::create_dir_all(app_dir.join("node_modules/@ws")).expect("create scope dir");
    std::os::unix::fs::symlink(
        ".pnpm/semv@1.0.0/node_modules/semv",
        app_dir.join("node_modules/semv"),
    )
    .expect("link pnpm package");
    std::os::unix::fs::symlink("../../packages/wlib", app_dir.join("node_modules/@ws/wlib"))
        .expect("link workspace package");

    let entry = app_dir.join("main.mjs");
    let trace_file = app_dir.join("thinpack.trace.json");
    let cache_dir = root.join("cache");
    let trace_arg = trace_file.to_str().expect("trace path UTF-8");
    let entry_arg = entry.to_str().expect("entry path UTF-8");
    let expected = "1.2.3 via semv | 4.5.6 via wlib";
    let traced = run_cli(
        &cli,
        &app_dir,
        &cache_dir,
        &[
            "trace", "-o", trace_arg, entry_arg, "--", "semv", "@ws/wlib",
        ],
    );
    assert!(
        traced.status.success(),
        "trace failed:\n{}",
        String::from_utf8_lossy(&traced.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&traced.stdout).trim(), expected);
    let trace_json = fs::read_to_string(&trace_file).expect("read trace json");
    for lexical in [
        "\"node_modules/semv/index.js\"",
        "\"node_modules/@ws/wlib/main.js\"",
    ] {
        assert!(
            trace_json.contains(lexical),
            "{lexical} missing:\n{trace_json}"
        );
    }

    let binary = root.join("symlinked-packages-bin");
    pack_all_caps(
        &cli,
        &app_dir,
        &entry,
        &binary,
        &["--trace-file", trace_arg],
    );
    let isolated = root.join("isolated-run");
    fs::create_dir_all(&isolated).expect("create isolated dir");
    let mut run_bin = Command::new(&binary);
    run_bin
        .current_dir(&isolated)
        .args(["semv", "@ws/wlib"])
        .env("THINPACK_CACHE", &cache_dir);
    let bin_out = run_with_timeout(&mut run_bin);
    assert!(
        bin_out.status.success(),
        "packed binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&bin_out.stdout),
        String::from_utf8_lossy(&bin_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&bin_out.stdout).trim(), expected);
}
