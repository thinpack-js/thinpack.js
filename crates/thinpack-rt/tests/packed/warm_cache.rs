//! A packed executable reserves no argument, and the separate template warms it
//! (both `CommonJS` scripts and ES modules) without evaluating its app code.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use super::super::{Cli, Outcome};
use super::{
    TempDir, build_packed_payload, build_packed_payload_with_options, cache_stamps, run_command,
};

pub(super) const NAME: &str = "packed::warm-cache-argv";

const ENTRY: &str = "/__thinpack__/main.mjs";
const FILES: &[(&str, &str)] = &[
    (
        ENTRY,
        r"
import fs from 'node:fs';
import './lib.cjs';

// Running app code leaves this marker; warming must not create it.
fs.writeFileSync('ran-marker', JSON.stringify(process.argv.slice(2)));
console.log('APP RAN', JSON.stringify(process.argv.slice(2)));
",
    ),
    (
        "/__thinpack__/lib.cjs",
        "globalThis.__warmCacheLib = true;\n",
    ),
];

const ESM_MINIMAL_ENTRY: &str = "/__thinpack__/minimal.mjs";
const ESM_MINIMAL_FILES: &[(&str, &str)] = &[(
    ESM_MINIMAL_ENTRY,
    "import fs from 'node:fs';\nimport { createRequire } from 'node:module';\nvoid fs; void createRequire;\nconsole.log('MINIMAL_ESM_OK');\n",
)];

const ESM_SUITE_ENTRY: &str = "/__thinpack__/esm_main.mjs";
const ESM_SUITE_FILES: &[(&str, &str)] = &[
    (
        ESM_SUITE_ENTRY,
        r"
import fs from 'node:fs';
import { createRequire } from 'node:module';
import defaultMath, { add } from './math.mjs';
import { renamedAdd, starredMul } from './reexport.mjs';
import { readCycle } from './cycle_a.mjs';
import { tlaValue } from './tla.mjs';
import { attrSummary } from './with_attr.mjs';

const lazy = await import('./lazy.mjs');
const require = createRequire(import.meta.url);
const reqEsm = require('./req_target.mjs');

fs.writeFileSync('esm-ran-marker', 'ran');
console.log(JSON.stringify({
  named: add(2, 3),
  def: defaultMath,
  reexport: [renamedAdd(4, 5), starredMul(3, 7)],
  cycle: readCycle(),
  metaMain: [import.meta.main, lazy.metaMain],
  metaUrl: import.meta.url,
  tla: tlaValue,
  lazy: lazy.lazyTag,
  attr: attrSummary,
  reqEsm: [reqEsm.default, reqEsm.extra, reqEsm.__esModule],
}));
",
    ),
    (
        "/__thinpack__/math.mjs",
        "export const add = (a, b) => a + b;\nexport const mul = (a, b) => a * b;\nexport default 'math-default';\n",
    ),
    (
        "/__thinpack__/reexport.mjs",
        "export { add as renamedAdd, mul as starredMul } from './math.mjs';\n",
    ),
    (
        "/__thinpack__/cycle_a.mjs",
        "import { labelB } from './cycle_b.mjs';\nexport const labelA = 'A';\nexport function readCycle() { return `${labelA}->${labelB()}`; }\n",
    ),
    (
        "/__thinpack__/cycle_b.mjs",
        "import { labelA } from './cycle_a.mjs';\nexport function labelB() { return `B(${labelA})`; }\n",
    ),
    (
        "/__thinpack__/tla.mjs",
        "export const tlaValue = await Promise.resolve('tla-ok');\n",
    ),
    (
        "/__thinpack__/lazy.mjs",
        "export const lazyTag = 'lazy-ok';\nexport const metaMain = import.meta.main;\n",
    ),
    (
        "/__thinpack__/req_target.mjs",
        "export default 'req-default';\nexport const extra = 99;\n",
    ),
    (
        "/__thinpack__/with_attr.mjs",
        "import cfg from './config.json' with { type: 'json' };\nexport const attrSummary = `${cfg.mode}:${cfg.count}`;\n",
    ),
    (
        "/__thinpack__/config.json",
        r#"{"mode":"cached","count":7}"#,
    ),
];

const EXPECTED_ESM_OUTPUT: &str = r#"{"named":5,"def":"math-default","reexport":[9,21],"cycle":"A->B(A)","metaMain":[true,false],"metaUrl":"file:///__thinpack__/esm_main.mjs","tla":"tla-ok","lazy":"lazy-ok","attr":"cached:7","reqEsm":["req-default",99,true]}"#;

pub(super) fn print_list(cli: &Cli) {
    if cli.matches(NAME) {
        println!("{NAME}");
    }
}

pub(super) fn matches(cli: &Cli) -> bool {
    cli.matches(NAME)
}

pub(super) fn run_test() -> Outcome {
    let directory = match TempDir::new("warm-cache-argv") {
        Ok(directory) => directory,
        Err(error) => return Outcome::Failed(format!("cannot create test directory: {error}")),
    };
    let binary = match build_packed_payload(ENTRY, FILES, &["fs"], directory.path()) {
        Ok(binary) => binary,
        Err(error) => {
            return Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };
    if let Err(error) = exercise(directory.path(), &binary) {
        return Outcome::Failed(error);
    }
    if let Err(error) = exercise_default_disabled_cjs_warm_cache(directory.path()) {
        return Outcome::Failed(error);
    }
    if let Err(error) = exercise_esm_bytecode_cache(directory.path()) {
        return Outcome::Failed(error);
    }
    Outcome::Passed
}

fn exercise_default_disabled_cjs_warm_cache(root: &Path) -> Result<(), String> {
    const CJS_ENTRY: &str = "/__thinpack__/cjs_app.cjs";
    const CJS_FILES: &[(&str, &str)] = &[(
        CJS_ENTRY,
        r"
const fs = require('node:fs');
fs.writeFileSync('cjs-ran-marker', 'ran');
console.log('CJS_APP_OK');
",
    )];

    let bin_dir = root.join("cjs-disabled-bin");
    fs::create_dir_all(&bin_dir)
        .map_err(|error| format!("cannot create {}: {error}", bin_dir.display()))?;
    let binary =
        build_packed_payload_with_options(CJS_ENTRY, CJS_FILES, &[], &["fs"], &bin_dir, false)
            .map_err(|error| format!("cannot build bytecode_cache=false CJS binary: {error}"))?;

    // Normal execution with `bytecode_cache = false` must write zero `.qbc` files.
    let normal_cache = root.join("cjs-disabled-normal-cache");
    let normal_dir = run_in(
        root,
        "cjs-disabled-normal-run",
        &normal_cache,
        Command::new(&binary),
        "CJS_APP_OK",
    )?;
    if !normal_dir.join("cjs-ran-marker").exists() {
        return Err("bytecode_cache=false CJS binary did not execute".to_owned());
    }
    if normal_cache.join("bytecode").exists() {
        return Err(
            "normal execution of bytecode_cache=false CJS binary unexpectedly created bytecode cache"
                .to_owned(),
        );
    }

    // Explicit `--warm-cache` with `THINPACK_CACHE` must populate `.qbc` files
    // in `<THINPACK_CACHE>/bytecode` without running app code.
    let warm_cache = root.join("cjs-disabled-warm-cache");
    let mut warm_cmd = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    warm_cmd.arg("--warm-cache").arg(&binary);
    let warm_dir = run_in(
        root,
        "cjs-disabled-warm",
        &warm_cache,
        warm_cmd,
        "warmed 1 modules",
    )?;
    if warm_dir.join("cjs-ran-marker").exists() {
        return Err("warm-cache evaluated bytecode_cache=false CJS app code".to_owned());
    }
    let warmed_qbc = qbc_stamps(&warm_cache.join("bytecode"))?;
    if warmed_qbc.is_empty() {
        return Err(
            "explicit --warm-cache on bytecode_cache=false CJS binary created 0 .qbc files"
                .to_owned(),
        );
    }
    Ok(())
}

fn exercise(root: &Path, binary: &Path) -> Result<(), String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    command.arg("--warm-cache").arg(binary);
    let warm = run_in(
        root,
        "warm",
        &root.join("cache"),
        command,
        "warmed 2 modules",
    )?;
    if warm.join("ran-marker").exists() {
        return Err("warming evaluated app code".to_owned());
    }
    let bytecode = root.join("cache").join("bytecode");
    let populated = fs::read_dir(&bytecode).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            entry
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
        })
    });
    if !populated {
        return Err(format!(
            "warm-cache did not create QuickJS bytecode files in {}",
            bytecode.display()
        ));
    }

    run_packed(
        root,
        binary,
        "--warm-cache-alone",
        &["--warm-cache"],
        r#"["--warm-cache"]"#,
    )?;
    run_packed(
        root,
        binary,
        "--warm-cache-first",
        &["--warm-cache", "app-argument"],
        r#"["--warm-cache","app-argument"]"#,
    )?;
    run_packed(
        root,
        binary,
        "normal",
        &["app-argument"],
        r#"["app-argument"]"#,
    )?;
    Ok(())
}

fn exercise_esm_bytecode_cache(root: &Path) -> Result<(), String> {
    let minimal_dir = root.join("esm-minimal-bin");
    let suite_dir = root.join("esm-suite-bin");
    let disabled_dir = root.join("esm-disabled-bin");
    for dir in [&minimal_dir, &suite_dir, &disabled_dir] {
        fs::create_dir_all(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }

    let minimal_binary = build_packed_payload(
        ESM_MINIMAL_ENTRY,
        ESM_MINIMAL_FILES,
        &["fs", "module"],
        &minimal_dir,
    )
    .map_err(|error| format!("cannot build minimal ESM binary: {error}"))?;
    let suite_binary = build_packed_payload(
        ESM_SUITE_ENTRY,
        ESM_SUITE_FILES,
        &["fs", "module"],
        &suite_dir,
    )
    .map_err(|error| format!("cannot build ESM suite binary: {error}"))?;
    let disabled_binary = build_packed_payload_with_options(
        ESM_SUITE_ENTRY,
        ESM_SUITE_FILES,
        &[],
        &["fs", "module"],
        &disabled_dir,
        false,
    )
    .map_err(|error| format!("cannot build no-cache ESM binary: {error}"))?;

    let suite_cache = root.join("esm-suite-cache");
    let after_second =
        verify_esm_warm_and_replay(root, &minimal_binary, &suite_binary, &suite_cache)?;
    verify_esm_corrupt_recovery(root, &suite_binary, &suite_cache, &after_second)?;
    verify_esm_cache_disabled(root, &suite_binary, &disabled_binary)?;
    Ok(())
}

fn verify_esm_warm_and_replay(
    root: &Path,
    minimal_binary: &Path,
    suite_binary: &Path,
    suite_cache: &Path,
) -> Result<BTreeMap<PathBuf, SystemTime>, String> {
    // 1. Warm the 1-module baseline and the 9-module pure-ESM suite into separate
    //    caches and prove user ESM modules actually produce `.qbc` files on disk
    //    (at least 8 extra `.qbc` entries: 7 cacheable JS ESM modules + config.json,
    //    while `with_attr.mjs` intentionally bypasses caching to preserve attributes).
    let minimal_cache = root.join("esm-minimal-cache");
    let mut minimal_warm = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    minimal_warm.arg("--warm-cache").arg(minimal_binary);
    run_in(
        root,
        "esm-minimal-warm",
        &minimal_cache,
        minimal_warm,
        "warmed 1 modules",
    )?;
    let minimal_qbc = qbc_stamps(&minimal_cache.join("bytecode"))?;

    let mut suite_warm = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    suite_warm.arg("--warm-cache").arg(suite_binary);
    let warm_dir = run_in(
        root,
        "esm-suite-warm",
        suite_cache,
        suite_warm,
        "warmed 9 modules",
    )?;
    if warm_dir.join("esm-ran-marker").exists() {
        return Err("ESM warm-cache evaluated app code".to_owned());
    }
    let suite_bc_dir = suite_cache.join("bytecode");
    let warmed_qbc = qbc_stamps(&suite_bc_dir)?;
    let extra_user_qbc = warmed_qbc.len().saturating_sub(minimal_qbc.len());
    if extra_user_qbc < 8 {
        return Err(format!(
            "ESM warm-cache wrote only {extra_user_qbc} extra .qbc files over the 1-module baseline \
             (baseline={}, suite={}); expected at least 8 for user ESM/JSON modules",
            minimal_qbc.len(),
            warmed_qbc.len(),
        ));
    }

    // Verify hardened 128-bit `.qbc` filenames (32 hex chars + `.qbc`).
    for path in warmed_qbc.keys() {
        let stem = path
            .file_stem()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("non-UTF-8 cache entry {}", path.display()))?;
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some("qbc") || stem.len() != 32 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("unexpected hardened .qbc path: {}", path.display()));
        }
    }

    // 2. Replay the warmed pure-ESM binary twice and confirm every warmed `.qbc`
    //    entry keeps its original mtime (genuine cache hit, zero rewrites) and the
    //    second run leaves the entire cache directory completely unchanged.
    thread::sleep(Duration::from_millis(25));
    let first_run_dir = run_in(
        root,
        "esm-replay-1",
        suite_cache,
        Command::new(suite_binary),
        EXPECTED_ESM_OUTPUT,
    )?;
    if !first_run_dir.join("esm-ran-marker").exists() {
        return Err("ESM replay 1 did not execute app code".to_owned());
    }
    let after_first = qbc_stamps(&suite_bc_dir)?;
    for (path, warmed_mtime) in &warmed_qbc {
        match after_first.get(path) {
            Some(after_mtime) if after_mtime == warmed_mtime => {}
            Some(_) => {
                return Err(format!(
                    "warmed ESM bytecode file {} was rewritten during replay instead of read",
                    path.display()
                ));
            }
            None => {
                return Err(format!(
                    "warmed ESM bytecode file {} disappeared during replay",
                    path.display()
                ));
            }
        }
    }

    thread::sleep(Duration::from_millis(25));
    run_in(
        root,
        "esm-replay-2",
        suite_cache,
        Command::new(suite_binary),
        EXPECTED_ESM_OUTPUT,
    )?;
    let after_second = qbc_stamps(&suite_bc_dir)?;
    if after_second != after_first {
        return Err("ESM bytecode cache files changed on second replay".to_owned());
    }
    Ok(after_second)
}

fn verify_esm_corrupt_recovery(
    root: &Path,
    suite_binary: &Path,
    suite_cache: &Path,
    entries: &BTreeMap<PathBuf, SystemTime>,
) -> Result<(), String> {
    // 3. Corrupt every `.qbc` file (alternating garbage bytes and QuickJS's
    //    `UINT32_MAX` checksum-bypass header) and confirm replay recovers cleanly
    //    and heals the cache.
    for (index, path) in entries.keys().enumerate() {
        if index.is_multiple_of(2) {
            fs::write(path, b"corrupt-esm-qbc-payload")
                .map_err(|error| format!("cannot corrupt {}: {error}", path.display()))?;
        } else {
            let mut bytes = fs::read(path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            if bytes.len() >= 6 {
                bytes[1..5].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
                let last = bytes.len() - 1;
                bytes[last] ^= 0xa5;
            }
            fs::write(path, &bytes)
                .map_err(|error| format!("cannot tamper {}: {error}", path.display()))?;
        }
    }
    run_in(
        root,
        "esm-corrupt-recovery",
        suite_cache,
        Command::new(suite_binary),
        EXPECTED_ESM_OUTPUT,
    )?;
    Ok(())
}

fn verify_esm_cache_disabled(
    root: &Path,
    suite_binary: &Path,
    disabled_binary: &Path,
) -> Result<(), String> {
    // 4. `THINPACK_NO_BC_CACHE=1` disables both `--warm-cache` and ESM execution
    //    caching (writes zero `.qbc` files).
    let no_bc_cache = root.join("esm-no-bc-env-cache");
    let mut no_bc_warm = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    no_bc_warm
        .arg("--warm-cache")
        .arg(suite_binary)
        .env("THINPACK_NO_BC_CACHE", "1");
    run_in_with_env(
        root,
        "esm-no-bc-warm",
        &no_bc_cache,
        no_bc_warm,
        false,
        "warmed 0 modules",
    )?;
    if no_bc_cache.join("bytecode").exists() {
        return Err("THINPACK_NO_BC_CACHE=1 created bytecode cache during warm-cache".to_owned());
    }
    let mut no_bc_run = Command::new(suite_binary);
    no_bc_run.env("THINPACK_NO_BC_CACHE", "1");
    run_in_with_env(
        root,
        "esm-no-bc-run",
        &no_bc_cache,
        no_bc_run,
        false,
        EXPECTED_ESM_OUTPUT,
    )?;
    if no_bc_cache.join("bytecode").exists() {
        return Err("THINPACK_NO_BC_CACHE=1 created bytecode cache during ESM run".to_owned());
    }

    // 5. `Manifest.bytecode_cache = false` (the default) disables disk caching
    //    on normal execution, while explicit `--warm-cache` still populates
    //    `THINPACK_CACHE/bytecode` without evaluating app code.
    let disabled_run_cache = root.join("esm-disabled-manifest-run-cache");
    run_in(
        root,
        "esm-disabled-run",
        &disabled_run_cache,
        Command::new(disabled_binary),
        EXPECTED_ESM_OUTPUT,
    )?;
    if disabled_run_cache.join("bytecode").exists() {
        return Err(
            "manifest bytecode_cache=false created bytecode cache during ESM run".to_owned(),
        );
    }
    let disabled_warm_cache = root.join("esm-disabled-manifest-warm-cache");
    let mut disabled_warm = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    disabled_warm.arg("--warm-cache").arg(disabled_binary);
    let disabled_warm_dir = run_in(
        root,
        "esm-disabled-warm",
        &disabled_warm_cache,
        disabled_warm,
        "warmed 9 modules",
    )?;
    if disabled_warm_dir.join("esm-ran-marker").exists() {
        return Err("warm-cache evaluated bytecode_cache=false ESM app code".to_owned());
    }
    if qbc_stamps(&disabled_warm_cache.join("bytecode"))?.len() < 8 {
        return Err(
            "explicit --warm-cache on bytecode_cache=false ESM binary did not populate .qbc files"
                .to_owned(),
        );
    }

    // 6. Explicit `THINPACK_BC_CACHE_DIR` still warms a `manifest.bytecode_cache = false`
    //    binary cleanly without touching `THINPACK_CACHE/bytecode`.
    let explicit_parent_cache = root.join("esm-disabled-explicit-parent-cache");
    let explicit_bc = root.join("esm-disabled-explicit-bc-dir");
    fs::create_dir_all(&explicit_bc)
        .map_err(|error| format!("cannot create {}: {error}", explicit_bc.display()))?;
    let mut explicit_warm = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    explicit_warm
        .arg("--warm-cache")
        .arg(disabled_binary)
        .current_dir(root)
        .env("THINPACK_CACHE", &explicit_parent_cache)
        .env("THINPACK_BC_CACHE_DIR", &explicit_bc)
        .env_remove("THINPACK_NO_BC_CACHE")
        .stdin(Stdio::null());
    if let Outcome::Failed(report) =
        run_command(explicit_warm, None, Some("warmed 9 modules"), None)
    {
        return Err(format!(
            "explicit THINPACK_BC_CACHE_DIR warm failed:\n{report}"
        ));
    }
    if qbc_stamps(&explicit_bc)?.len() < 8 {
        return Err("explicit THINPACK_BC_CACHE_DIR warm did not populate .qbc files".to_owned());
    }
    if explicit_parent_cache.join("bytecode").exists() {
        return Err(
            "explicit THINPACK_BC_CACHE_DIR warm unexpectedly created THINPACK_CACHE/bytecode"
                .to_owned(),
        );
    }
    Ok(())
}

fn qbc_stamps(directory: &Path) -> Result<BTreeMap<PathBuf, SystemTime>, String> {
    let stamps = cache_stamps(directory).map_err(|error| {
        format!(
            "cannot read bytecode cache {}: {error}",
            directory.display()
        )
    })?;
    Ok(stamps
        .into_iter()
        .filter(|(path, _)| path.extension().and_then(|ext| ext.to_str()) == Some("qbc"))
        .collect())
}

fn run_packed(
    root: &Path,
    binary: &Path,
    name: &str,
    args: &[&str],
    expected_argv: &str,
) -> Result<(), String> {
    let mut command = Command::new(binary);
    command.args(args);
    let directory = run_in(
        root,
        name,
        &root.join("cache"),
        command,
        &format!("APP RAN {expected_argv}"),
    )?;
    let marker = fs::read_to_string(directory.join("ran-marker"))
        .map_err(|error| format!("{name}: app did not write its marker: {error}"))?;
    if marker != expected_argv {
        return Err(format!(
            "{name}: app saw argv {marker}, expected {expected_argv}"
        ));
    }
    Ok(())
}

fn run_in(
    root: &Path,
    name: &str,
    cache_root: &Path,
    command: Command,
    expected_stdout: &str,
) -> Result<PathBuf, String> {
    run_in_with_env(root, name, cache_root, command, true, expected_stdout)
}

fn run_in_with_env(
    root: &Path,
    name: &str,
    cache_root: &Path,
    mut command: Command,
    clear_no_bc_cache: bool,
    expected_stdout: &str,
) -> Result<PathBuf, String> {
    let directory = root.join(name);
    fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    command
        .current_dir(&directory)
        .env("THINPACK_CACHE", cache_root)
        .env_remove("THINPACK_BC_CACHE_DIR")
        .stdin(Stdio::null());
    if clear_no_bc_cache {
        command.env_remove("THINPACK_NO_BC_CACHE");
    }
    match run_command(command, None, Some(expected_stdout), None) {
        Outcome::Passed => Ok(directory),
        Outcome::Failed(report) => Err(report),
    }
}
