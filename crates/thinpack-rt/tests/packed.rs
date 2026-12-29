use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use thinpack_pack::{AssetRecord, Compression, FileRecord, Manifest, SymlinkRecord, Template};

mod cases;
mod intl;
mod require_extensions;
mod sea;
mod stdin;
mod warm_cache;

#[cfg(unix)]
mod signals;
#[cfg(unix)]
mod tty;

// A packed test normally finishes in under a second, but a debug-build RSA key generation
// can spend several seconds searching for primes.
const TEST_TIMEOUT: Duration = Duration::from_secs(30);
// Windows CI runs the large minified fixture on shared runners where process
// startup and file I/O are slower; keep a bounded guard below the ~6 s
// quadratic-parser regression this test exists to catch.
#[cfg(windows)]
const MINIFIED_STARTUP_LIMIT: Duration = Duration::from_secs(3);
#[cfg(not(windows))]
const MINIFIED_STARTUP_LIMIT: Duration = Duration::from_secs(1);
const STARTUP_MARKER: &str = "startup complete";
const BYTECODE_CACHE_TEST_NAME: &str = "packed::bytecode-cache-env";
const BYTECODE_CACHE_MANIFEST_TEST_NAME: &str = "packed::bytecode-cache-manifest-and-env";
const PROCESS_ARGV_TEST_NAME: &str = "packed::process-argv";
const SELF_EXEC_GUARD_TEST_NAME: &str = "packed::self-exec-guard";
const SELF_SCRIPT_TEST_NAME: &str = "packed::self-spawn-script";
const NODE_OPTIONS_ISOLATION_TEST_NAME: &str = "packed::node-options-isolation";
const VFS_APP_DIRECT_ARGV_TEST_NAME: &str = "packed::vfs-app-direct-argv";
const VFS_SYMLINKS_TEST_NAME: &str = "packed::fs-vfs-symlinks";
const SELF_EXEC_GUARD_ERROR: &[&str] = &["nested self-re-exec", "Node CLI options"];
const VFS_SYMLINKS_FIXTURE: &[(&str, &str)] = &[
    ("/__thinpack__/link.txt", "/__thinpack__/real/target.txt"),
    ("/__thinpack__/chain.txt", "/__thinpack__/link.txt"),
    (
        "/__thinpack__/node_modules/pkg",
        "/__thinpack__/node_modules/.pnpm/pkg@1.0.0/node_modules/pkg",
    ),
];

struct PackedTest {
    name: &'static str,
    directory: &'static str,
    entry: &'static str,
    files: &'static [(&'static str, &'static str)],
    capabilities: &'static [&'static str],
    /// An expected failure must exit non-zero and print every listed fragment.
    error: Option<&'static [&'static str]>,
}

/// Packed startup cases whose source is generated because the payload is large.
struct StartupTest {
    name: &'static str,
    directory: &'static str,
    source: fn() -> String,
    limit: Option<Duration>,
}

const STARTUP_TESTS: &[StartupTest] = &[
    // Unmodified QuickJS-NG 0.18 walks a function's variable scope linearly while
    // parsing declarations, so this 50,000-declaration fixture is quadratic (~5 s in a
    // debug build). Thinpack intentionally ships unmodified QuickJS; keep the fixture as
    // a guard against worse regressions rather than enforcing the old patched 1 s target.
    StartupTest {
        name: "packed::large-lexical-scope-startup",
        directory: "large-lexical-scope-startup",
        source: large_scope_source,
        // QuickJS' quadratic function-scope parser takes ~8 s on Linux and can
        // approach 20 s on shared macOS runners; keep a bounded guard with headroom.
        limit: Some(Duration::from_secs(30)),
    },
    StartupTest {
        name: "packed::minified-cold-startup",
        directory: "minified-cold-startup",
        source: minified_source,
        limit: Some(MINIFIED_STARTUP_LIMIT),
    },
];

pub(super) fn print_list(cli: &super::Cli) {
    for test in cases::GROUPS.iter().copied().flatten() {
        if cli.matches(test.name) {
            println!("{}", test.name);
        }
    }
    for test in STARTUP_TESTS {
        if cli.matches(test.name) {
            println!("{}", test.name);
        }
    }
    #[cfg(unix)]
    signals::print_list(cli);
    #[cfg(unix)]
    tty::print_list(cli);
    stdin::print_list(cli);
    warm_cache::print_list(cli);
    require_extensions::print_list(cli);
    intl::print_list(cli);
    sea::print_list(cli);
}

pub(super) fn execute(cli: &super::Cli) -> bool {
    if cli.ignored == super::Ignored::Only {
        return true;
    }

    let selected: Vec<&PackedTest> = cases::GROUPS
        .iter()
        .copied()
        .flatten()
        .filter(|test| cli.matches(test.name))
        .collect();
    let startup: Vec<&StartupTest> = STARTUP_TESTS
        .iter()
        .filter(|test| cli.matches(test.name))
        .collect();
    #[cfg(unix)]
    let signal_count = signals::selected(cli).len();
    #[cfg(not(unix))]
    let signal_count = 0;
    #[cfg(unix)]
    let tty_count = tty::selected(cli).len();
    #[cfg(not(unix))]
    let tty_count = 0;
    let delegate_count = usize::from(require_extensions::matches(cli));
    let warm_count = usize::from(warm_cache::matches(cli));
    let sea_count = usize::from(sea::matches(cli));
    let test_count = selected.len()
        + startup.len()
        + stdin::selected(cli).len()
        + signal_count
        + tty_count
        + warm_count
        + delegate_count
        + sea_count
        + intl::selected(cli).len();
    if test_count == 0 {
        return true;
    }

    println!(
        "running {test_count} packed test{}",
        if test_count == 1 { "" } else { "s" }
    );
    let mut passed = 0;
    let mut failed = 0;
    run_parallel_tests(&selected, cli.threads, &mut passed, &mut failed);
    for test in startup {
        let started = Instant::now();
        report(
            test.name,
            run_startup_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    #[cfg(unix)]
    run_signals(cli, &mut passed, &mut failed);
    #[cfg(unix)]
    for test in tty::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            tty::run_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    for test in stdin::selected(cli) {
        let started = Instant::now();
        report(
            test.name(),
            stdin::run_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    if warm_cache::matches(cli) {
        let started = Instant::now();
        report(
            warm_cache::NAME,
            warm_cache::run_test(),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    if require_extensions::matches(cli) {
        let started = Instant::now();
        report(
            require_extensions::NAME,
            require_extensions::run_test(),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    run_intl_tests(cli, &mut passed, &mut failed);
    run_sea_test(cli, &mut passed, &mut failed);
    println!("packed test result: {passed} passed; {failed} failed");
    failed == 0
}

fn run_parallel_tests(
    selected: &[&PackedTest],
    threads: usize,
    passed: &mut usize,
    failed: &mut usize,
) {
    if selected.is_empty() {
        return;
    }
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(selected.len()));
    let workers = threads.min(selected.len());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(test) = selected.get(index) else {
                        break;
                    };
                    let started = Instant::now();
                    let outcome = run_test(test);
                    results.lock().expect("packed result lock").push((
                        index,
                        outcome,
                        started.elapsed(),
                    ));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("packed result lock");
    results.sort_unstable_by_key(|(index, _, _)| *index);
    for (index, outcome, took) in results {
        report(selected[index].name, outcome, took, passed, failed);
    }
}

fn run_intl_tests(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    for test in intl::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            intl::run_test(test),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

fn run_sea_test(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    if sea::matches(cli) {
        let started = Instant::now();
        report(
            sea::NAME,
            sea::run_test(),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

#[cfg(unix)]
fn run_signals(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    for test in signals::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            signals::run_test(test),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

fn report(
    name: &str,
    outcome: super::Outcome,
    took: Duration,
    passed: &mut usize,
    failed: &mut usize,
) {
    match outcome {
        super::Outcome::Passed => {
            *passed += 1;
            println!("ok {name} ({:.2}s)", took.as_secs_f64());
        }
        super::Outcome::Failed(report) => {
            *failed += 1;
            println!("FAILED {name} ({:.2}s)\n{report}", took.as_secs_f64());
        }
    }
}

fn run_test(test: &PackedTest) -> super::Outcome {
    let directory = match TempDir::new(test.directory) {
        Ok(directory) => directory,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot create test directory: {error}"));
        }
    };
    let symlinks = if test.name == VFS_SYMLINKS_TEST_NAME {
        VFS_SYMLINKS_FIXTURE
    } else {
        &[]
    };
    let binary = match build_packed_payload_full(
        test.entry,
        test.files,
        &[],
        symlinks,
        test.capabilities,
        directory.path(),
        true,
    ) {
        Ok(binary) => binary,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };
    if test.name == BYTECODE_CACHE_TEST_NAME {
        return run_bytecode_cache_test(&binary, directory.path());
    }
    if test.name == BYTECODE_CACHE_MANIFEST_TEST_NAME {
        return run_bytecode_cache_manifest_test(test, &binary, directory.path());
    }
    if test.name == PROCESS_ARGV_TEST_NAME {
        return run_process_argv_test(&binary, directory.path());
    }
    if test.name == SELF_EXEC_GUARD_TEST_NAME {
        return run_self_exec_guard_test(&binary, directory.path());
    }
    if test.name == SELF_SCRIPT_TEST_NAME {
        return run_self_script_test(&binary, directory.path());
    }
    if test.name == NODE_OPTIONS_ISOLATION_TEST_NAME {
        return run_node_options_isolation_test(&binary, directory.path());
    }
    if test.name == VFS_APP_DIRECT_ARGV_TEST_NAME {
        return run_vfs_app_direct_argv_test(&binary, directory.path());
    }
    run_binary(&binary, directory.path(), test.error, None)
}

fn run_process_argv_test(binary: &Path, directory: &Path) -> super::Outcome {
    let runs: [(&str, &[&str]); 2] = [
        ("zero-argument", &[]),
        ("CLI-argument", &["--flag", "value"]),
    ];
    for (name, args) in runs {
        if let super::Outcome::Failed(report) =
            run_binary_with_args(binary, directory, args, None, None)
        {
            return super::Outcome::Failed(format!("{name} run failed:\n{report}"));
        }
    }
    super::Outcome::Passed
}

fn run_self_exec_guard_test(binary: &Path, directory: &Path) -> super::Outcome {
    let runs: [(&str, &[&str], Option<&str>); 3] = [
        (
            "direct --require argument",
            &["--require", "app-owned"],
            Some("app-arg --require app-owned"),
        ),
        (
            "one self-spawn with an app-owned --require",
            &["--self-arg-check"],
            Some("self-arg ok"),
        ),
        (
            "fork with an app-owned --require",
            &["--fork-arg-check"],
            Some("fork-arg ok"),
        ),
    ];
    for (name, args, expected_stdout) in runs {
        if let super::Outcome::Failed(report) =
            run_binary_with_args(binary, directory, args, None, expected_stdout)
        {
            return super::Outcome::Failed(format!("{name} run failed:\n{report}"));
        }
    }
    match run_binary_with_args(binary, directory, &[], Some(SELF_EXEC_GUARD_ERROR), None) {
        super::Outcome::Passed => super::Outcome::Passed,
        super::Outcome::Failed(report) => {
            super::Outcome::Failed(format!("nested self-exec run failed:\n{report}"))
        }
    }
}

fn run_self_script_test(binary: &Path, directory: &Path) -> super::Outcome {
    if let super::Outcome::Failed(report) =
        run_binary_with_args(binary, directory, &[], None, Some("self spawn script ok"))
    {
        return super::Outcome::Failed(format!("self-spawn run failed:\n{report}"));
    }
    // External invocations must pass `/__thinpack__/...` arguments through to the
    // app's main entry instead of hijacking execution to another bundled script.
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &["/__thinpack__/sub.cjs", "--direct-arg"],
        None,
        Some("MAIN_ARGS /__thinpack__/sub.cjs --direct-arg"),
    ) {
        return super::Outcome::Failed(format!(
            "direct payload script argument run failed:\n{report}"
        ));
    }
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &["--", "/__thinpack__/sub.cjs", "--direct-arg"],
        None,
        Some("MAIN_ARGS -- /__thinpack__/sub.cjs --direct-arg"),
    ) {
        return super::Outcome::Failed(format!(
            "direct payload script after -- argument run failed:\n{report}"
        ));
    }
    let host_script = directory.join("host-arg.cjs");
    if let Err(error) = fs::write(&host_script, "console.log('HOST_SHOULD_NOT_RUN');\n") {
        return super::Outcome::Failed(format!("cannot write host script: {error}"));
    }
    let Some(host_script) = host_script.to_str() else {
        return super::Outcome::Failed("host script path is not UTF-8".to_owned());
    };
    let expected = format!("MAIN_ARGS {host_script} --direct-arg");
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &[host_script, "--direct-arg"],
        None,
        Some(&expected),
    ) {
        return super::Outcome::Failed(format!("host script argument run failed:\n{report}"));
    }
    super::Outcome::Passed
}

fn run_node_options_isolation_test(binary: &Path, directory: &Path) -> super::Outcome {
    let injected_env = directory.join("injected.env");
    if let Err(error) = fs::write(
        &injected_env,
        "THINPACK_INJECTED_SECRET=compromised\nFROM_HOST_NODE_OPTIONS=yes\n",
    ) {
        return super::Outcome::Failed(format!("cannot write injected.env: {error}"));
    }
    let injected_flag = format!("--env-file={}", injected_env.display());
    for (label, value) in [
        ("missing env-file", "--env-file=/nonexistent.env"),
        ("existing env-file", injected_flag.as_str()),
        (
            "mixed flags and missing env-file",
            "--require /nonexistent.js --env-file=/nonexistent.env",
        ),
    ] {
        let mut command = Command::new(binary);
        command
            .current_dir(directory)
            .env("NODE_OPTIONS", value)
            .env_remove("THINPACK_INJECTED_SECRET")
            .env_remove("FROM_HOST_NODE_OPTIONS")
            .stdin(Stdio::null());
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("node options isolation ok"), None)
        {
            return super::Outcome::Failed(format!("{label} run failed:\n{report}"));
        }
    }
    super::Outcome::Passed
}

fn cache_stamps(directory: &Path) -> io::Result<Vec<(PathBuf, std::time::SystemTime)>> {
    let mut stamps = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_file() && metadata.len() > 0 {
            stamps.push((entry.path(), metadata.modified()?));
        }
    }
    stamps.sort();
    Ok(stamps)
}

fn run_bytecode_cache_test(binary: &Path, directory: &Path) -> super::Outcome {
    let cache_directory = directory.join("bytecode-cache");
    if let Err(error) = fs::create_dir(&cache_directory) {
        return super::Outcome::Failed(format!("cannot create bytecode cache directory: {error}"));
    }

    let mut first_run = Vec::new();
    for run in 1..=2 {
        let mut command = Command::new(binary);
        command
            .current_dir(directory)
            .env("THINPACK_BC_CACHE_DIR", &cache_directory)
            .stdin(Stdio::null());
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("bytecode cache app ok"), None)
        {
            return super::Outcome::Failed(format!("packed run {run} failed:\n{report}"));
        }
        if run == 1 {
            // A cache hit must leave the files from the first run untouched;
            // rewriting them on every run defeats the cache.
            thread::sleep(Duration::from_millis(20));
            first_run = match cache_stamps(&cache_directory) {
                Ok(stamps) if !stamps.is_empty() => stamps,
                Ok(_) => {
                    return super::Outcome::Failed(
                        "THINPACK_BC_CACHE_DIR had no non-empty cache files after the first packed run"
                            .to_owned(),
                    );
                }
                Err(error) => {
                    return super::Outcome::Failed(format!(
                        "cannot read bytecode cache directory: {error}"
                    ));
                }
            };
        }
    }

    match cache_stamps(&cache_directory) {
        Ok(second_run) if second_run == first_run => super::Outcome::Passed,
        Ok(_) => super::Outcome::Failed(
            "bytecode cache files were rewritten on the second run instead of read".to_owned(),
        ),
        Err(error) => {
            super::Outcome::Failed(format!("cannot read bytecode cache directory: {error}"))
        }
    }
}

fn run_vfs_app_direct_argv_test(binary: &Path, directory: &Path) -> super::Outcome {
    for (label, args, expected) in [
        (
            "direct /app argument",
            &["/app/args.js", "--extra"][..],
            r#"MAIN_ARGS ["/app/args.js","--extra"]"#,
        ),
        (
            "direct /__thinpack__ argument",
            &["/__thinpack__/sub.cjs", "--extra"][..],
            r#"MAIN_ARGS ["/__thinpack__/sub.cjs","--extra"]"#,
        ),
        (
            "direct -- /__thinpack__ argument",
            &["--", "/__thinpack__/sub.cjs", "--extra"][..],
            r#"MAIN_ARGS ["--","/__thinpack__/sub.cjs","--extra"]"#,
        ),
        (
            "direct --env-file argument",
            &["--env-file=/nonexistent.env", "--extra"][..],
            r#"MAIN_ARGS ["--env-file=/nonexistent.env","--extra"]"#,
        ),
    ] {
        if let super::Outcome::Failed(report) =
            run_binary_with_args(binary, directory, args, None, Some(expected))
        {
            return super::Outcome::Failed(format!("{label} run failed:\n{report}"));
        }
    }
    super::Outcome::Passed
}

fn run_bytecode_cache_manifest_test(
    test: &PackedTest,
    enabled_binary: &Path,
    directory: &Path,
) -> super::Outcome {
    let disabled_dir = directory.join("disabled-bin");
    if let Err(error) = fs::create_dir(&disabled_dir) {
        return super::Outcome::Failed(format!("cannot create disabled-bin dir: {error}"));
    }
    let disabled_binary = match build_packed_payload_with_options(
        test.entry,
        test.files,
        &[],
        test.capabilities,
        &disabled_dir,
        false,
    ) {
        Ok(binary) => binary,
        Err(error) => {
            return super::Outcome::Failed(format!(
                "cannot build no-bytecode-cache test executable: {error}"
            ));
        }
    };

    // 1. Manifest bytecode_cache=false leaves THINPACK_CACHE/bytecode untouched by default.
    let cache_root = directory.join("cache-root");
    let mut command = Command::new(&disabled_binary);
    command
        .current_dir(directory)
        .env("THINPACK_CACHE", &cache_root)
        .env_remove("THINPACK_BC_CACHE_DIR")
        .env_remove("THINPACK_NO_BC_CACHE")
        .stdin(Stdio::null());
    if let super::Outcome::Failed(report) =
        run_command(command, None, Some("manifest cache test ok"), None)
    {
        return super::Outcome::Failed(format!("disabled manifest default run failed:\n{report}"));
    }
    if cache_root.join("bytecode").exists() {
        return super::Outcome::Failed(
            "manifest bytecode_cache=false unexpectedly created THINPACK_CACHE/bytecode".to_owned(),
        );
    }

    if let super::Outcome::Failed(report) =
        check_disabled_manifest_overrides(&disabled_binary, &cache_root, directory)
    {
        return super::Outcome::Failed(report);
    }
    if let super::Outcome::Failed(report) =
        check_no_bc_cache_default_cache_root(enabled_binary, directory)
    {
        return super::Outcome::Failed(report);
    }
    check_no_bc_cache_env_flags(enabled_binary, directory)
}

fn check_disabled_manifest_overrides(
    disabled_binary: &Path,
    cache_root: &Path,
    directory: &Path,
) -> super::Outcome {
    // 2. Explicit THINPACK_BC_CACHE_DIR overrides manifest bytecode_cache=false,
    //    while THINPACK_NO_BC_CACHE=1 still overrides explicit THINPACK_BC_CACHE_DIR.
    for (dir_name, no_bc_cache, expect_files) in [
        ("explicit-bc", None, true),
        ("disabled-explicit-no-bc", Some("1"), false),
    ] {
        let dir = directory.join(dir_name);
        if let Err(error) = fs::create_dir(&dir) {
            return super::Outcome::Failed(format!("cannot create {dir_name} dir: {error}"));
        }
        let mut command = Command::new(disabled_binary);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", cache_root)
            .env("THINPACK_BC_CACHE_DIR", &dir)
            .stdin(Stdio::null());
        match no_bc_cache {
            Some(value) => {
                command.env("THINPACK_NO_BC_CACHE", value);
            }
            None => {
                command.env_remove("THINPACK_NO_BC_CACHE");
            }
        }
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("manifest cache test ok"), None)
        {
            return super::Outcome::Failed(format!("{dir_name} run failed:\n{report}"));
        }
        let populated = match cache_stamps(&dir) {
            Ok(stamps) => !stamps.is_empty(),
            Err(error) => {
                return super::Outcome::Failed(format!("cannot read {dir_name} dir: {error}"));
            }
        };
        if populated != expect_files {
            return super::Outcome::Failed(format!(
                "{dir_name}: expected cache populated={expect_files}, got {populated}"
            ));
        }
    }
    super::Outcome::Passed
}

fn check_no_bc_cache_default_cache_root(enabled_binary: &Path, directory: &Path) -> super::Outcome {
    // Exercise runtime.rs's THINPACK_NO_BC_CACHE check when THINPACK_BC_CACHE_DIR is unset
    // and caching goes through THINPACK_CACHE/bytecode.
    for (label, value, expect_files) in [("zero", "0", true), ("one", "1", false)] {
        let cache_root = directory.join(format!("default-root-{label}"));
        let mut command = Command::new(enabled_binary);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", &cache_root)
            .env_remove("THINPACK_BC_CACHE_DIR")
            .env("THINPACK_NO_BC_CACHE", value)
            .stdin(Stdio::null());
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("manifest cache test ok"), None)
        {
            return super::Outcome::Failed(format!(
                "THINPACK_CACHE + THINPACK_NO_BC_CACHE={value:?} run failed:\n{report}"
            ));
        }
        let bytecode_dir = cache_root.join("bytecode");
        let populated = bytecode_dir.is_dir()
            && match cache_stamps(&bytecode_dir) {
                Ok(stamps) => !stamps.is_empty(),
                Err(error) => {
                    return super::Outcome::Failed(format!(
                        "cannot read {}: {error}",
                        bytecode_dir.display()
                    ));
                }
            };
        if populated != expect_files {
            return super::Outcome::Failed(format!(
                "THINPACK_CACHE + THINPACK_NO_BC_CACHE={value:?}: expected populated={expect_files}, got {populated}"
            ));
        }
    }
    super::Outcome::Passed
}

fn check_no_bc_cache_env_flags(enabled_binary: &Path, directory: &Path) -> super::Outcome {
    // 3. THINPACK_NO_BC_CACHE falsy values (0, false, off, no, "") do NOT disable caching;
    //    truthy values (1) DO disable caching.
    for (label, value, expect_files) in [
        ("zero", "0", true),
        ("false", "false", true),
        ("off", "OFF", true),
        ("no", "no", true),
        ("empty", "", true),
        ("one", "1", false),
    ] {
        let dir = directory.join(format!("flag-{label}"));
        if let Err(error) = fs::create_dir(&dir) {
            return super::Outcome::Failed(format!("cannot create {}: {error}", dir.display()));
        }
        let mut command = Command::new(enabled_binary);
        command
            .current_dir(directory)
            .env("THINPACK_BC_CACHE_DIR", &dir)
            .env("THINPACK_NO_BC_CACHE", value)
            .stdin(Stdio::null());
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("manifest cache test ok"), None)
        {
            return super::Outcome::Failed(format!(
                "THINPACK_NO_BC_CACHE={value:?} run failed:\n{report}"
            ));
        }
        let populated = match cache_stamps(&dir) {
            Ok(stamps) => !stamps.is_empty(),
            Err(error) => {
                return super::Outcome::Failed(format!("cannot read {}: {error}", dir.display()));
            }
        };
        if populated != expect_files {
            return super::Outcome::Failed(format!(
                "THINPACK_NO_BC_CACHE={value:?}: expected cache populated={expect_files}, got {populated}"
            ));
        }
    }

    super::Outcome::Passed
}

fn run_startup_test(test: &StartupTest) -> super::Outcome {
    let directory = match TempDir::new(test.directory) {
        Ok(directory) => directory,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot create test directory: {error}"));
        }
    };
    let source = (test.source)();
    let files = [("/__thinpack__/main.js", source.as_str())];
    let binary = match build_packed_payload("/__thinpack__/main.js", &files, &[], directory.path())
    {
        Ok(binary) => binary,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };

    let started = Instant::now();
    let outcome = run_binary(&binary, directory.path(), None, Some(STARTUP_MARKER));
    let elapsed = started.elapsed();
    if let Some(limit) = test.limit
        && matches!(outcome, super::Outcome::Passed)
        && elapsed > limit
    {
        return super::Outcome::Failed(format!(
            "startup took {:.2}s, exceeding {} ms",
            elapsed.as_secs_f64(),
            limit.as_millis()
        ));
    }
    outcome
}

fn large_scope_source() -> String {
    let mut source = String::with_capacity(1_100_000);
    source.push_str("function require_coreV1Api(){if(false){\n");
    for index in 0..50_000 {
        writeln!(source, "const value_{index}=0;").expect("writing to a String cannot fail");
    }
    source.push_str("}}\nconsole.log('startup complete');\n");
    source
}

fn minified_source() -> String {
    let mut source = String::with_capacity(700_000);
    source.push_str("function require_coreV1Api(){if(false){");
    for index in 0..50_000 {
        write!(source, "value_{}({index});", index % 16).expect("writing to a String cannot fail");
    }
    source.push_str("}}\nconsole.log('startup complete');\n");
    source
}

fn build_packed_payload(
    entry: &str,
    source_files: &[(&str, &str)],
    capability_roots: &[&str],
    directory: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    build_packed_payload_with_assets(entry, source_files, &[], capability_roots, directory)
}

fn build_packed_payload_with_assets(
    entry: &str,
    source_files: &[(&str, &str)],
    asset_files: &[(&str, &[u8])],
    capability_roots: &[&str],
    directory: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    build_packed_payload_with_options(
        entry,
        source_files,
        asset_files,
        capability_roots,
        directory,
        true,
    )
}

fn build_packed_payload_with_options(
    entry: &str,
    source_files: &[(&str, &str)],
    asset_files: &[(&str, &[u8])],
    capability_roots: &[&str],
    directory: &Path,
    bytecode_cache: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    build_packed_payload_full(
        entry,
        source_files,
        asset_files,
        &[],
        capability_roots,
        directory,
        bytecode_cache,
    )
}

fn build_packed_payload_full(
    entry: &str,
    source_files: &[(&str, &str)],
    asset_files: &[(&str, &[u8])],
    symlink_entries: &[(&str, &str)],
    capability_roots: &[&str],
    directory: &Path,
    bytecode_cache: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let runtime = Path::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    let template = runtime_template(runtime)?;
    let mut blob = Vec::new();
    let mut files = Vec::with_capacity(source_files.len());
    for &(path, source) in source_files {
        let offset = u64::try_from(blob.len())?;
        let contents = source.as_bytes();
        let length = u32::try_from(contents.len())?;
        files.push(FileRecord {
            path: path.to_owned(),
            offset,
            length,
        });
        blob.extend_from_slice(contents);
    }
    let mut assets = Vec::with_capacity(asset_files.len());
    for &(key, contents) in asset_files {
        let offset = u64::try_from(blob.len())?;
        let length = u32::try_from(contents.len())?;
        assets.push(AssetRecord {
            key: key.to_owned(),
            offset,
            length,
        });
        blob.extend_from_slice(contents);
    }
    let symlinks = symlink_entries
        .iter()
        .map(|&(path, target)| SymlinkRecord {
            path: path.to_owned(),
            target: target.to_owned(),
        })
        .collect();

    let capabilities = capabilities(capability_roots);
    let manifest = Manifest {
        entry: entry.to_owned(),
        capabilities,
        conditions: Vec::new(),
        template,
        files,
        formats: Vec::new(),
        assets,
        symlinks,
        bytecode: Vec::new(),
        bytecode_cache,
    };
    #[cfg(windows)]
    let name = "packed-test.exe";
    #[cfg(not(windows))]
    let name = "packed-test";
    let path = directory.join(name);
    // Stream the template directly into the artifact instead of reading the
    // whole runtime and allocating another full-size buffer per test.
    thinpack_pack::write_artifact(runtime, &manifest, &blob, Compression::None, &path)?;
    fs::set_permissions(&path, fs::metadata(runtime)?.permissions())?;
    Ok(path)
}

struct TemplateCache {
    runtime: PathBuf,
    template: Result<Template, String>,
}

static TEMPLATE_CACHE: OnceLock<TemplateCache> = OnceLock::new();

fn runtime_template(runtime: &Path) -> Result<Template, Box<dyn std::error::Error>> {
    let cache = TEMPLATE_CACHE.get_or_init(|| TemplateCache {
        runtime: runtime.to_owned(),
        template: inspect_template(runtime).map_err(|error| error.to_string()),
    });
    if cache.runtime != runtime {
        return inspect_template(runtime);
    }
    cache.template.clone().map_err(Into::into)
}

fn inspect_template(runtime: &Path) -> Result<Template, Box<dyn std::error::Error>> {
    let output = Command::new(runtime).arg("--template-info").output()?;
    if !output.status.success() {
        return Err(format!(
            "{} --template-info failed: {}",
            runtime.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    let output = String::from_utf8(output.stdout)?;
    let mut version = None;
    let mut backend = None;
    let mut capabilities_hash = None;
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "version" => version = Some(value.to_owned()),
            "backend" => backend = Some(value.to_owned()),
            "capabilities-hash" => {
                let hex = value.strip_prefix("0x").unwrap_or(value);
                capabilities_hash = Some(u64::from_str_radix(hex, 16)?);
            }
            _ => {}
        }
    }

    Ok(Template {
        version: version.ok_or("runtime reported no version")?,
        backend: thinpack_pack::Backend::parse(&backend.ok_or("runtime reported no backend")?)
            .ok_or("runtime reported an unknown backend")?,
        capabilities_hash: capabilities_hash.ok_or("runtime reported no capabilities hash")?,
    })
}

fn capabilities(roots: &[&str]) -> Vec<String> {
    let mut names: BTreeSet<String> = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect();
    let roots: Vec<String> = roots.iter().map(|name| (*name).to_owned()).collect();
    names.extend(
        thinpack_caps::closure(&roots)
            .expect("packed test roots are known capabilities")
            .into_iter()
            .map(|module| module.name.to_owned()),
    );
    names.into_iter().collect()
}

fn run_binary(
    binary: &Path,
    directory: &Path,
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
) -> super::Outcome {
    run_binary_with_args(binary, directory, &[], expected, expected_stdout)
}

fn run_binary_with_args(
    binary: &Path,
    directory: &Path,
    args: &[&str],
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
) -> super::Outcome {
    let mut command = Command::new(binary);
    command.args(args);
    command.current_dir(directory).stdin(Stdio::null());
    run_command(command, expected, expected_stdout, None)
}

type StdinWriter = Box<dyn FnOnce(ChildStdin) -> io::Result<()> + Send>;

fn spawn_test_command(command: &mut Command) -> io::Result<std::process::Child> {
    // Another worker may be writing a different packed executable while this
    // thread forks; the forked child briefly inherits that writable descriptor
    // until exec, which can make execve return ETXTBSY. Retry the short race.
    for attempt in 0..200 {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && attempt < 199 => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the retry loop returns on the final attempt")
}

fn run_command(
    mut command: Command,
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
    write_stdin: Option<StdinWriter>,
) -> super::Outcome {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    super::configure_process_group(&mut command);
    let mut child = match spawn_test_command(&mut command) {
        Ok(child) => child,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot spawn packed executable: {error}"));
        }
    };
    let writer = write_stdin.map(|write| {
        let input = child.stdin.take().expect("test stdin is piped");
        thread::spawn(move || write(input))
    });
    let Some(stdout) = child.stdout.take() else {
        return super::Outcome::Failed("packed executable stdout is not piped".to_owned());
    };
    let Some(stderr) = child.stderr.take() else {
        return super::Outcome::Failed("packed executable stderr is not piped".to_owned());
    };
    let stdout = super::spawn_reader(stdout);
    let stderr = super::spawn_reader(stderr);

    let run = match super::wait::wait_for_output(
        child,
        &stdout,
        &stderr,
        TEST_TIMEOUT,
        "packed executable",
    ) {
        Ok(run) => run,
        Err(error) => return super::Outcome::Failed(error),
    };
    let output = format!("{}{}", run.stdout, run.stderr);
    if !run.timed_out {
        match expected {
            Some(fragments)
                if !run.status.success()
                    && fragments.iter().all(|fragment| output.contains(fragment)) =>
            {
                return super::Outcome::Passed;
            }
            None if run.status.success()
                && expected_stdout.is_none_or(|fragment| run.stdout.contains(fragment)) =>
            {
                return finish_stdin(writer);
            }
            _ => {}
        }
    }

    let reason = if run.timed_out {
        format!("timed out after {} ms", TEST_TIMEOUT.as_millis())
    } else if let Some(fragments) = expected {
        format!(
            "expected a failure whose output contains {fragments:?}, got {}",
            super::describe_status(run.status)
        )
    } else if let Some(fragment) = expected_stdout.filter(|_| run.status.success()) {
        format!("expected stdout to contain {fragment:?}")
    } else {
        format!("exited with {}", super::describe_status(run.status))
    };
    let mut report = format!("{reason}\n");
    if !run.stdout.is_empty() {
        report.push_str("\n----- stdout -----\n");
        report.push_str(&super::truncate(&run.stdout));
    }
    if !run.stderr.is_empty() {
        report.push_str("\n----- stderr -----\n");
        report.push_str(&super::truncate(&run.stderr));
    }
    super::Outcome::Failed(report)
}

fn finish_stdin(writer: Option<thread::JoinHandle<io::Result<()>>>) -> super::Outcome {
    match writer.map(thread::JoinHandle::join) {
        None | Some(Ok(Ok(()))) => super::Outcome::Passed,
        Some(Ok(Err(error))) => super::Outcome::Failed(format!("cannot write test stdin: {error}")),
        Some(Err(_)) => super::Outcome::Failed("test stdin writer panicked".to_owned()),
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-packed-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
