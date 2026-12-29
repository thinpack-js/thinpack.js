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

#[cfg(unix)]
#[test]
fn console_log_closed_stdout_pipe_exits_zero_without_epipe_stack() {
    let mut child = rt_command()
        .args([
            "-e",
            "for (let i = 0; i < 100_000; i++) { console.log(`line ${i}`); }",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn console.log writer");

    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).expect("read first line");
    assert_eq!(first_line, "line 0\n");
    drop(reader);

    let output = child
        .wait_with_output()
        .expect("wait for console.log writer");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "console.log with closed stdout pipe must exit 0 like Node.js, got {}:\n{stderr}",
        output.status
    );
    assert!(
        stderr.is_empty(),
        "console.log with closed stdout pipe must not print EPIPE noise:\n{stderr}"
    );
}

#[test]
fn eval_flag_uses_strip_prefix_not_trim_start_matches() {
    let out = rt_command()
        .arg("--eval=--eval=1")
        .output()
        .expect("spawn eval test");
    assert!(
        !out.status.success(),
        "repeated --eval= prefix must be parsed as JS and fail, not stripped to `1`"
    );
}

fn pack_hello_binary(dir: &std::path::Path, script: &[u8]) -> PathBuf {
    use thinpack_pack::{Backend, Compression, FileRecord, Manifest, Template};

    let runtime = std::path::Path::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    let info = Command::new(runtime)
        .arg("--template-info")
        .output()
        .expect("template-info");
    assert!(info.status.success(), "template-info failed");
    let text = String::from_utf8(info.stdout).expect("utf-8 template-info");
    let mut version = String::new();
    let mut backend = Backend::QuickJs;
    let mut capabilities_hash = 0u64;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(' ') {
            match key {
                "version" => value.clone_into(&mut version),
                "backend" => backend = Backend::parse(value).expect("known backend"),
                "capabilities-hash" => {
                    let hex = value.strip_prefix("0x").unwrap_or(value);
                    capabilities_hash = u64::from_str_radix(hex, 16).expect("hex hash");
                }
                _ => {}
            }
        }
    }

    let manifest = Manifest {
        entry: "/__thinpack__/index.js".to_owned(),
        capabilities: thinpack_caps::baseline()
            .map(|module| module.name.to_owned())
            .collect(),
        conditions: Vec::new(),
        template: Template {
            version,
            backend,
            capabilities_hash,
        },
        files: vec![FileRecord {
            path: "/__thinpack__/index.js".to_owned(),
            offset: 0,
            length: u32::try_from(script.len()).expect("script fits u32"),
        }],
        formats: Vec::new(),
        assets: Vec::new(),
        symlinks: Vec::new(),
        bytecode: Vec::new(),
        bytecode_cache: false,
    };

    #[cfg(windows)]
    let out_path = dir.join("packed-hello.exe");
    #[cfg(not(windows))]
    let out_path = dir.join("packed-hello");
    thinpack_pack::write_artifact(runtime, &manifest, script, Compression::None, &out_path)
        .expect("write packed binary");
    out_path
}

fn spawn_retrying_etxtbsy(cmd: &mut Command) -> std::process::Child {
    for attempt in 0..200 {
        match cmd.spawn() {
            Ok(child) => return child,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 199 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => panic!("spawn failed: {error}"),
        }
    }
    unreachable!("retry loop returns on final attempt")
}

fn output_retrying_etxtbsy(cmd: &mut Command) -> Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    spawn_retrying_etxtbsy(cmd)
        .wait_with_output()
        .expect("wait for command output")
}

#[test]
fn packed_executable_rejects_internal_env_hijack_attempts() {
    let dir = TempDir::new("packed-env-hijack");
    let packed = pack_hello_binary(
        dir.path(),
        b"console.log('SAFE:' + (process.env.SECRET_INJECTED || 'none'));\n",
    );
    let evil_js = dir.path().join("evil.js");
    fs::write(&evil_js, "console.log('HIJACKED_FILE');\n").expect("write evil.js");
    let fake_env = dir.path().join("fake.env");
    fs::write(&fake_env, "SECRET_INJECTED=owned\n").expect("write fake.env");

    // 1. THINPACK_INTERNAL_SELF_SCRIPT + -e
    let out1 = output_retrying_etxtbsy(
        Command::new(&packed)
            .env("THINPACK_INTERNAL_SELF_SCRIPT", "1")
            .args(["-e", "console.log('HIJACKED_EVAL')"]),
    );
    assert!(out1.status.success(), "{out1:?}");
    assert_eq!(String::from_utf8_lossy(&out1.stdout), "SAFE:none\n");

    // 2. THINPACK_INTERNAL_FORK_ENTRY
    let out2 = output_retrying_etxtbsy(
        Command::new(&packed).env("THINPACK_INTERNAL_FORK_ENTRY", &evil_js),
    );
    assert!(out2.status.success(), "{out2:?}");
    assert_eq!(String::from_utf8_lossy(&out2.stdout), "SAFE:none\n");

    // 3. THINPACK_INTERNAL_FORK_EXEC_ARGV=--env-file=...
    let out3 = output_retrying_etxtbsy(
        Command::new(&packed)
            .env(
                "THINPACK_INTERNAL_FORK_EXEC_ARGV",
                format!("--env-file={}", fake_env.display()),
            )
            .env("THINPACK_INTERNAL_SELF_SCRIPT", "1")
            .args(["-e", "console.log(process.env.SECRET_INJECTED)"]),
    );
    assert!(out3.status.success(), "{out3:?}");
    assert_eq!(String::from_utf8_lossy(&out3.stdout), "SAFE:none\n");

    // 4. THINPACK_INTERNAL_NODE_QUERY=--version
    let out4 = output_retrying_etxtbsy(
        Command::new(&packed).env("THINPACK_INTERNAL_NODE_QUERY", "--version"),
    );
    assert!(out4.status.success(), "{out4:?}");
    assert_eq!(String::from_utf8_lossy(&out4.stdout), "SAFE:none\n");
}

#[cfg(target_os = "linux")]
fn assert_runs_from_memfd(packed: &std::path::Path) {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};

    let bytes = fs::read(packed).expect("read packed ELF");
    let memfd_name = c"thinpack_memfd_test";
    // SAFETY: valid NUL-terminated name and flags for Linux memfd_create.
    let fd = unsafe { libc::memfd_create(memfd_name.as_ptr(), 0) };
    assert!(fd >= 0, "memfd_create failed");
    // SAFETY: fd is a freshly created owned file descriptor from memfd_create.
    let mut memfile = unsafe { fs::File::from_raw_fd(fd) };
    memfile.write_all(&bytes).expect("write ELF to memfd");
    let proc_fd = format!("/proc/self/fd/{}", memfile.as_raw_fd());
    let mem_out = output_retrying_etxtbsy(&mut Command::new(&proc_fd));
    assert!(
        mem_out.status.success(),
        "memfd execution failed: {}",
        String::from_utf8_lossy(&mem_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&mem_out.stdout), "ELF_OK\n");
}

#[cfg(target_os = "linux")]
fn assert_gutted_elf_fails_closed(packed: &std::path::Path, gutted: &std::path::Path) {
    if !Command::new("objcopy")
        .args([
            "--remove-section=.note.thinpack",
            packed.to_str().expect("utf-8"),
            gutted.to_str().expect("utf-8"),
        ])
        .status()
        .is_ok_and(|s| s.success())
    {
        return;
    }
    let mut child = spawn_retrying_etxtbsy(
        Command::new(gutted)
            .args(["-e", "console.log('SHOULD_NOT_EVAL')"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"console.log('SHOULD_NOT_STDIN');\n");
    }
    let out = child.wait_with_output().expect("wait gutted");
    assert!(
        !out.status.success(),
        "gutted packed ELF must fail closed, stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        out.stdout.is_empty(),
        "gutted packed ELF must not execute arbitrary JS: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("missing its embedded payload"),
        "expected fail-closed diagnostic, got: {stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn packed_elf_survives_strip_fails_closed_without_payload_and_runs_from_memfd() {
    let dir = TempDir::new("packed-elf-hardening");
    let packed = pack_hello_binary(
        dir.path(),
        b"if (process.argv.includes('--enospc')) { process.stdout.write('overflow\\n'); } else { console.log('ELF_OK'); }\n",
    );

    // 1. Survives `strip --strip-all` (and `eu-strip` if installed) in place.
    //    Stripping first also shrinks unstripped debug builds so subsequent
    //    checks stay small and fast.
    if Command::new("strip")
        .args(["--strip-all", packed.to_str().expect("utf-8")])
        .status()
        .is_ok_and(|s| s.success())
    {
        let out = output_retrying_etxtbsy(&mut Command::new(&packed));
        assert!(
            out.status.success(),
            "stripped ELF failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ELF_OK\n");
    }
    if Command::new("eu-strip")
        .arg(packed.to_str().expect("utf-8"))
        .status()
        .is_ok_and(|s| s.success())
    {
        let out = output_retrying_etxtbsy(&mut Command::new(&packed));
        assert!(
            out.status.success(),
            "eu-stripped ELF failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ELF_OK\n");
    }

    // 2. Runs cleanly via memfd_create + exec of /proc/self/fd/N.
    assert_runs_from_memfd(&packed);

    // 3. Writing to /dev/full must never abort with SIGABRT (signal 6 / exit 134).
    if let Ok(full_out) = fs::OpenOptions::new().write(true).open("/dev/full")
        && let Ok(full_err) = fs::OpenOptions::new().write(true).open("/dev/full")
    {
        use std::os::unix::process::ExitStatusExt as _;
        let status = spawn_retrying_etxtbsy(
            Command::new(&packed)
                .arg("--enospc")
                .stdout(Stdio::from(full_out))
                .stderr(Stdio::from(full_err)),
        )
        .wait()
        .expect("run against /dev/full");
        assert_ne!(
            status.signal(),
            Some(libc::SIGABRT),
            "ENOSPC must never panic/abort with SIGABRT: {status}"
        );
    }

    // 4. Fails closed when `.note.thinpack` is forcibly removed via `objcopy`.
    assert_gutted_elf_fails_closed(&packed, &dir.path().join("packed-gutted"));
}
