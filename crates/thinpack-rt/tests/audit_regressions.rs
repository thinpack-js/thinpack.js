//! End-to-end runtime regression tests for stdio/EPIPE, host ESM detection,
//! `process` APIs, CLI eval/print/stdin modes, and stack frame sanitization.

#![allow(
    unused_crate_dependencies,
    reason = "integration test drives the thinpack-rt binary directly"
)]

use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-audit-reg-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rt_command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    cmd.env("NO_COLOR", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH");
    cmd
}

fn run_ok(cmd: &mut Command) -> Output {
    let output = cmd.output().expect("spawn thinpack-rt");
    assert!(
        output.status.success(),
        "thinpack-rt exited with {}\n----- stdout -----\n{}\n----- stderr -----\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

#[cfg(unix)]
#[test]
fn epipe_closed_stdout_pipe_terminates_quickly() {
    // Reproduces `cli | head -n 1` on a 5,000,000-line stdout writer: closing
    // the read end must surface EPIPE and terminate promptly instead of looping.
    let mut child = rt_command()
        .args([
            "-e",
            "for (let i = 0; i < 5_000_000; i++) { process.stdout.write(`line ${i}\\n`); }",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn epipe writer");

    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).expect("read first line");
    assert_eq!(first_line, "line 0\n");
    drop(reader);

    let start = Instant::now();
    let deadline = Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if start.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("stdout writer hung after pipe closed (> {deadline:?})");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        !status.success(),
        "unhandled EPIPE must fail with non-zero exit status, got {status}"
    );
}

#[cfg(unix)]
#[test]
fn epipe_emits_error_event_on_process_stdout() {
    let dir = TempDir::new("epipe-listener");
    let marker = dir.path().join("epipe.json");
    let script = format!(
        r"
const fs = require('node:fs');
process.stdout.on('error', (err) => {{
  fs.writeFileSync({marker:?}, JSON.stringify({{
    code: err.code,
    errno: err.errno,
    syscall: err.syscall,
  }}));
  process.exit(0);
}});
for (let i = 0; i < 500_000; i++) {{
  process.stdout.write(`chunk-${{i}}-` + 'x'.repeat(256) + '\n');
}}
"
    );

    let mut child = rt_command()
        .args(["-e", &script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn epipe listener");

    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).expect("read first line");
    assert!(first_line.starts_with("chunk-0-"), "{first_line:?}");
    drop(reader);

    let output = child.wait_with_output().expect("wait for listener child");
    assert!(
        output.status.success(),
        "listener child failed: {}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded = fs::read_to_string(&marker).expect("read epipe marker");
    assert_eq!(
        recorded, r#"{"code":"EPIPE","errno":-32,"syscall":"write"}"#,
        "unexpected EPIPE payload: {recorded}"
    );
}

#[test]
fn typeless_host_esm_js_and_ts_run_without_package_json() {
    let dir = TempDir::new("typeless-esm");
    let js_path = dir.path().join("app.js");
    let ts_path = dir.path().join("app.ts");
    fs::write(
        &js_path,
        "import os from 'node:os';\nconsole.log('js:' + os.platform());\n",
    )
    .expect("write app.js");
    fs::write(
        &ts_path,
        "import os from 'node:os';\nconst p: string = os.platform();\nconsole.log('ts:' + p);\n",
    )
    .expect("write app.ts");

    let js_out = run_ok(rt_command().arg(&js_path));
    assert!(
        String::from_utf8_lossy(&js_out.stdout).starts_with("js:"),
        "{}",
        String::from_utf8_lossy(&js_out.stdout)
    );

    let ts_out = run_ok(rt_command().arg(&ts_path));
    assert!(
        String::from_utf8_lossy(&ts_out.stdout).starts_with("ts:"),
        "{}",
        String::from_utf8_lossy(&ts_out.stdout)
    );

    // Explicit `"type": "commonjs"` keeps CJS semantics and suggests `.mts` for `.ts`.
    let cjs_dir = TempDir::new("explicit-cjs-ts");
    fs::write(
        cjs_dir.path().join("package.json"),
        r#"{"type":"commonjs"}"#,
    )
    .expect("write package.json");
    let cjs_ts = cjs_dir.path().join("app.ts");
    fs::write(
        &cjs_ts,
        "import os from 'node:os';\nconsole.log(os.platform());\n",
    )
    .expect("write cjs app.ts");
    let output = rt_command().arg(&cjs_ts).output().expect("spawn cjs ts");
    assert!(
        !output.status.success(),
        "explicit CJS .ts unexpectedly ran"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(".mts") && !stderr.contains("rename it to .mjs"),
        "expected .mts suggestion in stderr:\n{stderr}"
    );
}

#[test]
fn process_builtin_module_stdio_encodings_env_file_and_features() {
    let dir = TempDir::new("process-surface");
    let env_file = dir.path().join("custom.env");
    fs::write(
        &env_file,
        "FROM_ENV_FILE=loaded\nALREADY_SET=should_not_override\n",
    )
    .expect("write custom.env");
    fs::write(dir.path().join(".env"), "DEFAULT_DOTENV=yes\n").expect("write .env");

    let script = format!(
        r"
const assert = require('node:assert/strict');
const stream = require('node:stream');
const fs = require('node:fs');

// process.getBuiltinModule semantics
assert.equal(process.getBuiltinModule('nonexistent'), undefined);
assert.equal(process.getBuiltinModule('node:nonexistent'), undefined);
assert.equal(process.getBuiltinModule('sqlite'), undefined);
assert.equal(process.getBuiltinModule('sea'), undefined);
assert.equal(process.getBuiltinModule('node:thinpack/internal/errors'), undefined);
assert.equal(process.getBuiltinModule('thinpack/internal/errors'), undefined);
assert.equal(process.getBuiltinModule('fs'), fs);
assert.equal(process.getBuiltinModule('node:fs'), fs);
assert.equal(typeof process.getBuiltinModule('node:sqlite').DatabaseSync, 'function');
assert.throws(() => process.getBuiltinModule(123), {{ code: 'ERR_INVALID_ARG_TYPE' }});

// stdio Stream inheritance
assert.equal(process.stdout instanceof stream.Writable, true);
assert.equal(process.stderr instanceof stream.Writable, true);
assert.equal(process.stdin instanceof stream.Readable, true);

// stdout.write encoding
assert.throws(() => process.stdout.write('abc', 'bogus-enc'), {{ code: 'ERR_UNKNOWN_ENCODING' }});
process.stdout.write('68656c6c6f', 'hex');
process.stdout.write('\n');

// process.loadEnvFile
process.env.ALREADY_SET = 'keep-me';
process.loadEnvFile({env_file:?});
assert.equal(process.env.FROM_ENV_FILE, 'loaded');
assert.equal(process.env.ALREADY_SET, 'keep-me');
process.loadEnvFile();
assert.equal(process.env.DEFAULT_DOTENV, 'yes');
assert.throws(() => process.loadEnvFile('missing-env-file.env'), {{ code: 'ENOENT' }});

// process.features
assert.equal(process.features.require_module, true);
assert.equal(process.features.typescript, 'strip');
assert.equal(process.features.tls, true);
assert.equal(process.features.tls_alpn, true);
assert.equal(process.features.tls_sni, true);
assert.equal(process.features.uv, false);
"
    );

    let out = run_ok(rt_command().current_dir(dir.path()).args(["-e", &script]));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
}

#[test]
fn stdin_set_encoding_hex_and_base64_work_without_legacy_textdecoder() {
    for (enc, expected) in [("hex", "68656c6c6f\n"), ("base64", "aGVsbG8=\n")] {
        let script = format!(
            r"
const assert = require('node:assert/strict');
assert.throws(() => process.stdin.setEncoding('not-an-encoding'), {{ code: 'ERR_UNKNOWN_ENCODING' }});
let out = '';
process.stdin.setEncoding({enc:?});
process.stdin.on('data', (chunk) => {{ out += chunk; }});
process.stdin.on('end', () => {{ console.log(out); }});
"
        );
        let mut child = rt_command()
            .args(["-e", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stdin encoding child");
        child
            .stdin
            .take()
            .expect("stdin pipe")
            .write_all(b"hello")
            .expect("write stdin");
        let output = child.wait_with_output().expect("wait stdin encoding child");
        assert!(
            output.status.success(),
            "stdin encoding {enc} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
}

#[test]
fn eval_print_input_type_stdin_and_clean_stack_frames() {
    let eval_out = run_ok(rt_command().args(["-e", "console.log(20 + 22)"]));
    assert_eq!(String::from_utf8_lossy(&eval_out.stdout), "42\n");

    let print_out = run_ok(rt_command().args(["-p", "6 * 7"]));
    assert_eq!(String::from_utf8_lossy(&print_out.stdout), "42\n");

    let esm_out = run_ok(rt_command().args([
        "--input-type=module",
        "-e",
        "import path from 'node:path'; console.log(path.posix.join('a', 'b'));",
    ]));
    assert_eq!(String::from_utf8_lossy(&esm_out.stdout), "a/b\n");

    // Stdin execution via `-`
    let mut child = rt_command()
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stdin dash");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"console.log('stdin-ok');\n")
        .expect("write stdin");
    let stdin_out = child.wait_with_output().expect("wait stdin dash");
    assert!(
        stdin_out.status.success(),
        "{}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&stdin_out.stdout), "stdin-ok\n");

    // Stack frame sanitization: must not expose minified `thinpack:node/...:3:...` frames.
    let stack_out = run_ok(rt_command().args([
        "-e",
        r"
const assert = require('node:assert/strict');
try {
  process.getBuiltinModule(123);
  assert.fail('expected throw');
} catch (err) {
  assert.equal(err.code, 'ERR_INVALID_ARG_TYPE');
  assert.ok(!err.stack.includes('thinpack:node/'), `leaked internal frame:\n${err.stack}`);
  assert.ok(!err.stack.includes('node:thinpack/internal/'), `leaked internal frame:\n${err.stack}`);
}
",
    ]));
    assert!(stack_out.status.success());
}
