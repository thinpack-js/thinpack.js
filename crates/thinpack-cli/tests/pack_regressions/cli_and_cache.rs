use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[cfg(not(target_os = "macos"))]
use super::support::write_executable_fixture;
use super::support::{
    TempDir, all_capability_names, copy_cli, fake_link_kit, fake_link_kit_with, fake_runtime,
    run_pack, run_pack_raw, run_warm, run_with_timeout, write_fake_link_kit,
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
fn help_documents_module_overrides_and_allow_missing() {
    let directory = TempDir::new("help");
    let result = run_cli(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        directory.path(),
        &["--help"],
    );
    assert!(result.status.success(), "{result:?}");
    let help = String::from_utf8_lossy(&result.stdout);
    assert!(
        help.contains("`--with` adds built-in capability modules and `--without` removes them"),
        "{help}"
    );
    assert!(
        help.contains("`--allow-missing` packs without the named missing packages"),
        "{help}"
    );
    assert!(
        help.contains("`--root <path>` selects the project root explicitly"),
        "{help}"
    );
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
    assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    if cfg!(target_os = "macos") {
        assert!(
            stderr.starts_with("thinpack: linking executable for"),
            "{stderr}"
        );
    } else {
        assert!(stderr.is_empty(), "{result:?}");
    }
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
    assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.starts_with("thinpack: compressing "), "{stderr}");
    assert!(stderr.contains("thinpack: compressed "), "{stderr}");
    assert!(stderr.contains(" bytes in "), "{stderr}");
    if cfg!(target_os = "macos") {
        assert!(
            stderr.contains("thinpack: linking executable for"),
            "{stderr}"
        );
    } else {
        assert!(!stderr.contains("linking"), "{stderr}");
    }
}

#[test]
fn pack_explains_a_runtime_cache_miss_and_reports_link_time() {
    if cfg!(target_os = "macos") {
        return;
    }
    let directory = TempDir::new("runtime-cache-miss");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    let output = root.join("packed-app");
    let roots = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect::<Vec<_>>();
    let mut modules =
        thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
    modules.sort_unstable_by_key(|module| module.registration_order);
    let capabilities: Vec<&str> = modules.into_iter().map(|module| module.name).collect();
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

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn pack_reuses_cached_runtime_when_linker_outputs_writable_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = TempDir::new("runtime-cache-permissive-mode");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let entry = root.join("main.js");
    let output = root.join("packed-app");
    let roots = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect::<Vec<_>>();
    let mut modules =
        thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
    modules.sort_unstable_by_key(|module| module.registration_order);
    let capabilities: Vec<&str> = modules.into_iter().map(|module| module.name).collect();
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
fn removed_pack_overrides_are_rejected() {
    let directory = TempDir::new("pack-template-option-rejected");
    let cli = copy_cli(&directory);
    let entry = directory.path().join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let legacy_runtime = directory.path().join("thinpack-rt");
    fs::write(&legacy_runtime, "legacy runtime\n").expect("write legacy runtime");
    let result = run_pack(
        &cli,
        directory.path(),
        &entry,
        &["--template", legacy_runtime.to_str().unwrap()],
    );
    assert_eq!(result.status.code(), Some(2), "accepted --template");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("unexpected argument '--template'"),
        "unexpected --template error: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let entry_arg = entry.to_str().unwrap();
    for subcommand in [
        vec!["run", entry_arg, "--link-kit", "unused"],
        vec!["warm-cache", entry_arg, "--link-kit", "unused"],
        vec!["run", entry_arg, "--target", "unused"],
        vec!["warm-cache", entry_arg, "--target", "unused"],
    ] {
        let result = run_cli(&cli, directory.path(), &subcommand);
        assert_eq!(result.status.code(), Some(2), "accepted {subcommand:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("unexpected argument"), "{stderr}");
    }
}

#[test]
fn adjacent_link_kit_backend_must_match_request() {
    let directory = TempDir::new("adjacent-link-kit-backend");
    let entry = directory.path().join("main.js");
    fake_link_kit(
        &directory.path().join("link-kit"),
        env!("CARGO_PKG_VERSION"),
    );
    let output = directory.path().join("packed-app");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");

    let result = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        directory.path(),
        &entry,
        &[
            "--backend",
            "jsc",
            "--output",
            output.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("unknown backend `jsc`; expected quickjs"),
        "{error}"
    );
    assert!(!output.exists(), "wrote a pack for an unknown backend");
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
    let listing = String::from_utf8_lossy(&listed.stdout);
    let capabilities: Vec<_> = listing
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .filter_map(|name| thinpack_caps::module(name).map(|module| module.name))
        .collect();
    write_fake_link_kit(
        &kit,
        &kit_id,
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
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
