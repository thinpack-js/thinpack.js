use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::support::{
    TempDir, all_capability_names, ambient_capabilities, copy_cli, fake_link_kit,
    fake_link_kit_with, fake_runtime, listed_capabilities, run_pack, run_pack_raw, run_warm,
    run_with_timeout, write_executable_fixture, write_fake_link_kit,
};

#[test]
fn pack_preserves_entry_at_same_output_path() {
    let directory = TempDir::new("entry-output-collision");
    let root = directory.path();
    let entry = root.join("app");
    let hard_link = root.join("hard-link");
    let symlink = root.join("symlink");
    let source = b"console.log('original');\n";
    fs::write(root.join("package.json"), br#"{"type":"commonjs"}"#).expect("write package");
    fs::write(&entry, source).expect("write entry");
    fs::hard_link(&entry, &hard_link).expect("hard link entry");
    std::os::unix::fs::symlink(&entry, &symlink).expect("symlink entry");
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    for output in [None, Some(&hard_link), Some(&symlink)] {
        let output_arg = output.map(|p| p.to_str().expect("UTF-8 output path"));
        let args = output_arg.map_or_else(Vec::new, |path| vec!["-o", path]);
        let result = run_pack_raw(cli, root, &entry, &args);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("would overwrite the entry"),
            "{result:?}"
        );
        assert_eq!(fs::read(&entry).expect("read entry"), source);
    }
}

#[test]
fn capabilities_command_lists_the_cli_catalog() {
    let directory = TempDir::new("capabilities-catalog");
    let result = run_cli(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        directory.path(),
        &["capabilities"],
    );
    assert!(result.status.success());
    let listed = String::from_utf8_lossy(&result.stdout);
    let names: Vec<_> = listed.lines().collect();
    let expected: Vec<_> = thinpack_caps::MODULES
        .iter()
        .map(|module| module.name)
        .collect();
    assert_eq!(names, expected);
}

#[test]
fn pack_output_stays_quiet_with_the_adjacent_link_kit() {
    let directory = TempDir::new("pack-output");
    let entry = directory.path().join("main.js");
    let output = directory.path().join("packed-app");
    fake_link_kit(
        &directory.path().join("link-kit"),
        env!("CARGO_PKG_VERSION"),
    );
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");

    let result = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        directory.path(),
        &entry,
        &["--output", output.to_str().expect("output path is UTF-8")],
    );
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.is_empty(), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.starts_with("packed 1 file, "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

#[test]
fn pack_reports_large_payload_progress_on_stderr_only() {
    let directory = TempDir::new("pack-progress");
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").unwrap();
    fs::write(root.join("asset.bin"), vec![0; 1024 * 1024]).unwrap();
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
    let result = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &["--asset", "large=asset.bin", "-o", "packed-app"],
    );
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.is_empty(), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.starts_with("thinpack: compressing "), "{stderr}");
    assert!(stderr.contains("thinpack: compressed "), "{stderr}");
    assert!(stderr.contains(" bytes in "), "{stderr}");
    assert!(stderr.contains("packed 1 file, "), "{stderr}");
    assert!(!stderr.contains("linking"), "{stderr}");
}

#[test]
fn pack_explains_a_runtime_cache_miss_and_reports_link_time() {
    let directory = TempDir::new("runtime-cache-miss");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    let output = root.join("packed-app");
    let capabilities = ambient_capabilities();
    fake_link_kit_with(
        &root.join("link-kit"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
        true,
    );
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");

    let result = run_pack_raw(
        &cli,
        root,
        &entry,
        &["--output", output.to_str().expect("output path is UTF-8")],
    );
    assert!(result.status.success(), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("thinpack: runtime cache miss for "),
        "{stderr}"
    );
    assert!(
        stderr.contains("-capability closure; linking runtime for "),
        "{stderr}"
    );
    assert!(stderr.contains("thinpack: linked runtime for "), "{stderr}");
    assert!(stderr.contains(" in "), "{stderr}");
}

#[cfg(unix)]
#[test]
fn pack_reuses_cached_runtime_when_linker_outputs_writable_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = TempDir::new("runtime-cache-permissive-mode");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    let output = root.join("packed-app");
    let capabilities = ambient_capabilities();
    let hash = thinpack_caps::capabilities_hash(&capabilities);
    fake_link_kit_with(
        &root.join("link-kit"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
        true,
    );
    // Simulate a linker running under a permissive umask (0002 / 0000).
    write_executable_fixture(
        &root.join("host/bin/lld"),
        r#"#!/bin/sh
set -eu
kit=$PWD
output=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      output=$2
      shift 2
      ;;
    *) shift ;;
  esac
done
[ -n "$output" ] || exit 4
printf 'bare\n' >> "$kit/link.log"
/bin/cp "$kit/runtime-template" "$output"
/bin/chmod 777 "$output"
"#,
    );
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let args = ["--output", output.to_str().expect("output path is UTF-8")];

    let first = run_pack_raw(&cli, root, &entry, &args);
    assert!(first.status.success(), "{first:?}");
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        first_stderr.contains("thinpack: runtime cache miss for "),
        "{first_stderr}"
    );

    let cached = selected_runtime_path(&root.join("cache"), &"a".repeat(64), hash);
    assert_eq!(
        fs::symlink_metadata(&cached)
            .expect("cached runtime metadata")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(cached.with_file_name("runtime.lock"))
            .expect("runtime lock metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let second = run_pack_raw(&cli, root, &entry, &args);
    assert!(second.status.success(), "{second:?}");
    let second_stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        !second_stderr.contains("runtime cache miss") && !second_stderr.contains("linking runtime"),
        "{second_stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("link-kit/link.log")).expect("linker log"),
        "bare\n"
    );
}

#[cfg(unix)]
#[test]
fn pack_writes_umask_respecting_output_mode_while_keeping_cache_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = TempDir::new("output-mode-vs-cache-mode");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    let capabilities = ambient_capabilities();
    let hash = thinpack_caps::capabilities_hash(&capabilities);
    fake_link_kit_with(
        &root.join("link-kit"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
        true,
    );
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");

    let run_with_umask = |umask: &str, output: &Path| {
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .args([
                "-c",
                &format!("umask {umask} && exec \"$@\""),
                "--",
                cli.to_str().expect("cli path is UTF-8"),
                "pack",
                entry.to_str().expect("entry path is UTF-8"),
                "-o",
                output.to_str().expect("output path is UTF-8"),
            ]);
        run_with_timeout(&mut command)
    };

    let output_022 = root.join("packed-022");
    let first = run_with_umask("022", &output_022);
    assert!(first.status.success(), "{first:?}");
    let cached = selected_runtime_path(&root.join("cache"), &"a".repeat(64), hash);
    assert_eq!(
        fs::symlink_metadata(&cached)
            .expect("cached runtime metadata")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&output_022)
            .expect("output metadata under umask 022")
            .permissions()
            .mode()
            & 0o777,
        0o755
    );

    let output_077 = root.join("packed-077");
    let second = run_with_umask("077", &output_077);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(
        fs::symlink_metadata(&cached)
            .expect("cached runtime metadata")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&output_077)
            .expect("output metadata under umask 077")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[test]
fn pack_and_run_report_missing_entry_and_missing_output_directory_clearly() {
    let directory = TempDir::new("missing-entry-and-output-dir");
    let root = directory.path();
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    let missing_pack = run_cli(cli, root, &["pack", "nope.js", "-o", "nope"]);
    assert!(!missing_pack.status.success());
    let stderr = String::from_utf8_lossy(&missing_pack.stderr);
    assert!(stderr.contains("entry file not found: nope.js"), "{stderr}");
    assert!(!stderr.contains("os error"), "{stderr}");

    let missing_run = run_cli(cli, root, &["run", "nope.js"]);
    assert!(!missing_run.status.success());
    let stderr = String::from_utf8_lossy(&missing_run.stderr);
    assert!(stderr.contains("entry file not found: nope.js"), "{stderr}");
    assert!(!stderr.contains("os error"), "{stderr}");

    let sub_dir = root.join("src");
    fs::create_dir(&sub_dir).expect("create src directory");
    let dir_entry = run_cli(cli, root, &["pack", "src", "-o", "out"]);
    assert!(!dir_entry.status.success());
    let stderr = String::from_utf8_lossy(&dir_entry.stderr);
    assert!(
        stderr.contains("entry src is a directory and has no package.json"),
        "{stderr}"
    );

    fs::write(root.join("hello.js"), "console.log('hi');\n").expect("write entry");
    fs::write(root.join("not-a-dir"), "file").expect("write file");
    let file_parent = run_cli(cli, root, &["pack", "hello.js", "-o", "not-a-dir/hello"]);
    assert!(!file_parent.status.success());
    let stderr = String::from_utf8_lossy(&file_parent.stderr);
    assert!(
        stderr.contains("output parent not-a-dir is not a directory"),
        "{stderr}"
    );
    let nested_file_parent = run_cli(
        cli,
        root,
        &["pack", "hello.js", "-o", "not-a-dir/sub/hello"],
    );
    assert!(!nested_file_parent.status.success());
    let stderr = String::from_utf8_lossy(&nested_file_parent.stderr);
    assert!(
        stderr.contains("output parent not-a-dir is not a directory"),
        "{stderr}"
    );
}

#[test]
fn pack_does_not_fall_back_to_a_sibling_runtime() {
    let directory = TempDir::new("pack-no-sibling-runtime-fallback");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let modules = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let names = modules.iter().map(String::as_str).collect::<Vec<_>>();
    fake_runtime(
        &cli.with_file_name("thinpack-rt"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &modules,
        thinpack_caps::capabilities_hash(&names),
        thinpack_pack::TEMPLATE_API,
    );
    let result = run_pack_raw(&cli, root, &entry, &[]);
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("cannot open link kit"));
}

#[test]
fn selected_runtime_cache_rejects_mismatched_metadata() {
    for (name, version, backend, api, hash_delta, omit_crypto) in [
        (
            "cache-wrong-version",
            "0.0.0",
            "quickjs",
            thinpack_pack::TEMPLATE_API,
            0,
            false,
        ),
        (
            "cache-wrong-api",
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            "legacy",
            0,
            false,
        ),
        (
            "cache-wrong-capabilities",
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            thinpack_pack::TEMPLATE_API,
            1,
            false,
        ),
        (
            "cache-wrong-backend",
            env!("CARGO_PKG_VERSION"),
            "jsc",
            thinpack_pack::TEMPLATE_API,
            0,
            false,
        ),
        (
            "cache-missing-required-capability",
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            thinpack_pack::TEMPLATE_API,
            0,
            true,
        ),
    ] {
        let fixture = packed_runtime_fixture(name, "a", "require('node:crypto');\n");
        let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
            .expect("read packed manifest")
            .expect("packed artifact manifest");
        let expected_hash = manifest.template.capabilities_hash;
        let path = selected_runtime_path(&fixture.cache, &fixture.kit_id, expected_hash);
        let mut capabilities = manifest.capabilities;
        if omit_crypto {
            capabilities.retain(|name| name != "crypto");
        }
        let selected_hash = expected_hash.wrapping_add(hash_delta);
        fake_runtime(&path, version, backend, &capabilities, selected_hash, api);

        let warm_log = fixture.directory.path().join("warm-cache.log");
        let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
        let result = run_warm(
            &fixture.cli,
            fixture.directory.path(),
            &fixture.cache,
            &warm_log,
            &[packed_arg],
        );
        assert!(
            result.status.success(),
            "default adjacent kit did not replace {name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            fs::read_to_string(&warm_log)
                .expect("read warm-cache runtime log")
                .contains("--warm-cache"),
            "fallback runtime did not warm after rejecting {name}"
        );
        let repaired = fs::read_to_string(path).expect("read rebuilt cache runtime");
        assert!(
            repaired.contains(&format!("version {}", manifest.template.version)),
            "cache kept the wrong version after rejecting {name}"
        );
        assert!(
            repaired.contains(&format!("backend {}", manifest.template.backend.name())),
            "cache kept the wrong backend after rejecting {name}"
        );
        assert!(
            repaired.contains(&format!("capabilities-hash 0x{expected_hash:016x}")),
            "cache kept the wrong capability hash after rejecting {name}"
        );
        assert!(
            repaired.contains(&format!("template-api {}", thinpack_pack::TEMPLATE_API)),
            "cache kept the wrong template API after rejecting {name}"
        );
        if omit_crypto {
            assert!(
                repaired.contains("printf 'module crypto\\n'"),
                "cache kept the runtime without its required crypto capability"
            );
        }
    }
}

#[test]
fn warm_cache_requires_the_exact_artifact_capabilities_hash() {
    let fixture = packed_runtime_fixture("warm-cache-exact-hash", "a", "module.exports = 1;\n");
    let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
        .expect("read packed manifest")
        .expect("packed artifact manifest");
    let expected_hash = manifest.template.capabilities_hash;
    let exact = selected_runtime_path(&fixture.cache, &fixture.kit_id, expected_hash);
    fs::remove_file(&exact).expect("remove the exact selected runtime");
    let wrong_hash = expected_hash.wrapping_add(1);
    let wrong_path = selected_runtime_path(&fixture.cache, &fixture.kit_id, wrong_hash);
    fake_runtime(
        &wrong_path,
        &manifest.template.version,
        manifest.template.backend.name(),
        &manifest.capabilities,
        expected_hash,
        thinpack_pack::TEMPLATE_API,
    );

    let warm_log = fixture.directory.path().join("warm-cache.log");
    let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
    let result = run_warm(
        &fixture.cli,
        fixture.directory.path(),
        &fixture.cache,
        &warm_log,
        &[packed_arg],
    );
    assert!(
        result.status.success(),
        "default adjacent kit did not rebuild the exact-hash runtime: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(warm_log.exists(), "default adjacent runtime did not warm");
    let rebuilt = fs::read_to_string(&exact).expect("read exact-hash runtime");
    assert!(
        rebuilt.contains(&format!("capabilities-hash 0x{expected_hash:016x}")),
        "rebuilt cache runtime has the wrong capabilities hash"
    );
    assert!(wrong_path.exists(), "wrong-hash cache entry was removed");
}

#[test]
fn warm_cache_prefers_matching_cache_then_uses_the_adjacent_kit() {
    let fixture = packed_runtime_fixture(
        "warm-cache-selected-kit",
        "a",
        "require('node:fs').writeFileSync('app-ran', 'yes');\n",
    );
    let packed_arg = fixture.packed.to_str().expect("packed path is UTF-8");
    let manifest = thinpack_pack::read_manifest_from_executable(&fixture.packed)
        .expect("read packed manifest")
        .expect("packed artifact manifest");
    let selected = selected_runtime_path(
        &fixture.cache,
        &fixture.kit_id,
        manifest.template.capabilities_hash,
    );
    assert!(
        selected.is_file(),
        "fixture did not seed the matching runtime"
    );
    let link_log = fixture.directory.path().join("link-kit/link.log");
    let links_before_warm = fs::read_to_string(&link_log).unwrap_or_default();
    let default_log = fixture.directory.path().join("warm-default.log");
    let default = run_warm(
        &fixture.cli,
        fixture.directory.path(),
        &fixture.cache,
        &default_log,
        &[packed_arg],
    );
    assert!(
        default.status.success(),
        "default warm failed:\n{}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert_eq!(
        fs::read_to_string(default_log).expect("read default warm log"),
        format!("--warm-cache\n{packed_arg}\n")
    );
    assert_eq!(
        fs::read_to_string(&link_log).unwrap_or_default(),
        links_before_warm,
        "warm-cache did not use the matching cached runtime first"
    );
    assert!(
        !fixture.directory.path().join("app-ran").exists(),
        "warm-cache ran the artifact"
    );

    fs::remove_file(&selected).expect("remove matching cached runtime");
    let fallback_log = fixture.directory.path().join("warm-fallback.log");
    let fallback = run_warm(
        &fixture.cli,
        fixture.directory.path(),
        &fixture.cache,
        &fallback_log,
        &[packed_arg],
    );
    assert!(
        fallback.status.success(),
        "fallback warm failed:\n{}",
        String::from_utf8_lossy(&fallback.stderr)
    );
    assert_eq!(
        fs::read_to_string(fallback_log).expect("read fallback warm log"),
        format!("--warm-cache\n{packed_arg}\n")
    );
    assert!(
        selected.is_file(),
        "adjacent kit did not populate the matching cache entry"
    );
    assert!(
        fs::read_to_string(&link_log)
            .unwrap_or_default()
            .ends_with("bare\n"),
        "adjacent kit was not used after the matching cache entry was removed"
    );
}

struct PackedRuntimeFixture {
    directory: TempDir,
    cli: PathBuf,
    kit_id: String,
    packed: PathBuf,
    cache: PathBuf,
}

fn packed_runtime_fixture(name: &str, kit_prefix: &str, source: &str) -> PackedRuntimeFixture {
    let directory = TempDir::new(name);
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    let packed = root.join("packed-app");
    let kit = root.join("link-kit");
    let kit_id = kit_prefix.repeat(64);
    fs::write(&entry, source).expect("write fixture entry");
    let listed = run_pack_raw(&cli, root, &entry, &["--list-capabilities"]);
    assert!(
        listed.status.success(),
        "capability listing failed:\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let capabilities = listed_capabilities(&listed.stdout);
    let capability_names: Vec<_> = capabilities.iter().map(String::as_str).collect();
    write_fake_link_kit(
        &kit,
        &kit_id,
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capability_names,
        true,
    );
    let output_arg = packed.to_str().expect("packed path is UTF-8");
    let result = run_pack(&cli, root, &entry, &["--output", output_arg]);
    assert!(
        result.status.success(),
        "fixture pack failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let cache = root.join("cache");
    PackedRuntimeFixture {
        directory,
        cli,
        kit_id,
        packed,
        cache,
    }
}

fn selected_runtime_path(cache: &Path, kit_id: &str, hash: u64) -> PathBuf {
    cache
        .join("link-kits")
        .join(kit_id)
        .join(format!("{hash:016x}"))
        .join("thinpack-rt")
}

fn run_cli(cli: &Path, directory: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(cli);
    command.current_dir(directory).args(args);
    run_with_timeout(&mut command)
}

#[cfg(unix)]
#[test]
fn include_rejects_symlink_outside_root_and_fifo_without_hanging() {
    let directory = TempDir::new("include-sandbox-and-fifo");
    let root = directory.path().join("project");
    let outside = directory.path().join("outside-secret.txt");
    fs::create_dir_all(&root).expect("create project root");
    fs::write(&outside, "TOP_SECRET").expect("write outside secret");
    fs::write(root.join("index.js"), "console.log('ok');\n").expect("write entry");

    let leak_link = root.join("leak.txt");
    std::os::unix::fs::symlink(&outside, &leak_link).expect("create symlink outside root");

    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    let symlink_out = run_cli(
        cli,
        &root,
        &["pack", "index.js", "--include", "leak.txt", "--list-files"],
    );
    assert!(
        !symlink_out.status.success(),
        "symlink escaping root must fail:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&symlink_out.stdout),
        String::from_utf8_lossy(&symlink_out.stderr),
    );
    let stderr = String::from_utf8_lossy(&symlink_out.stderr);
    assert!(
        stderr.contains("outside the project root"),
        "expected sandbox error, got: {stderr}"
    );

    // Create a FIFO and verify --include rejects it promptly instead of hanging.
    let fifo = root.join("myfifo");
    let mkfifo_status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(mkfifo_status.success(), "mkfifo failed");

    let fifo_out = run_cli(
        cli,
        &root,
        &["pack", "index.js", "--include", "myfifo", "--list-files"],
    );
    assert!(
        !fifo_out.status.success(),
        "FIFO include must fail:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fifo_out.stdout),
        String::from_utf8_lossy(&fifo_out.stderr),
    );
    let fifo_stderr = String::from_utf8_lossy(&fifo_out.stderr);
    assert!(
        fifo_stderr.contains("not a regular file or directory"),
        "expected special-file rejection, got: {fifo_stderr}"
    );
}

#[cfg(unix)]
#[test]
fn pack_rejects_dev_null_output_early_and_supports_json_and_quiet_flags() {
    let directory = TempDir::new("cli-ops-ux");
    let root = directory.path();
    fs::write(root.join("index.js"), "console.log('hi');\n").expect("write entry");

    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    let dev_null = run_cli(cli, root, &["pack", "index.js", "-o", "/dev/null"]);
    assert!(!dev_null.status.success());
    let stderr = String::from_utf8_lossy(&dev_null.stderr);
    assert!(
        stderr.contains("special file"),
        "expected early /dev/null rejection, got: {stderr}"
    );

    // --json across inspection commands emits valid JSON on stdout.
    for args in [
        &["capabilities", "--json"][..],
        &["cache", "dir", "--json"][..],
        &["cache", "info", "--json"][..],
        &["templates", "--json"][..],
        &["target", "list", "--json"][..],
        &["pack", "index.js", "--list-capabilities", "--json"][..],
        &["pack", "index.js", "--list-files", "--json"][..],
    ] {
        let out = run_cli(cli, root, args);
        assert!(
            out.status.success(),
            "{args:?} failed:\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).expect("utf-8 json stdout");
        let parsed: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{args:?} invalid JSON: {e}\n{stdout}"));
        assert!(
            parsed.is_object(),
            "{args:?} expected JSON object: {parsed}"
        );
    }
}
