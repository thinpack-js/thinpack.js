use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use super::support::{
    TempDir, all_capability_names, copy_cli, fake_link_kit, fake_runtime, run_pack, run_pack_raw,
    run_with_timeout,
};

fn run_cli_with_cache(cli: &Path, cwd: &Path, cache: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(cli);
    command
        .current_dir(cwd)
        .env("THINPACK_CACHE", cache)
        .args(args);
    run_with_timeout(&mut command)
}

#[test]
fn pack_auto_creates_missing_output_parent_directories() {
    let directory = TempDir::new("auto-create-output-dirs");
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "console.log('nested-ok');\n").expect("write entry");
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));

    let output = root.join("dist/sub/deep/my-cli");
    assert!(!root.join("dist").exists());
    let result = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &["-o", output.to_str().expect("UTF-8 output path")],
    );
    assert!(
        result.status.success(),
        "pack with missing parent dirs failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.is_file(), "nested output artifact not written");
    let pack = thinpack_pack::read_from_executable(&output)
        .expect("read packed artifact")
        .expect("packed payload");
    assert_eq!(pack.manifest.entry, "/__thinpack__/main.js");

    // Non-existent `..` parent pointing back at entry must not overwrite entry.
    let dotdot = run_pack_raw(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &["-o", "nonexistent/../main.js"],
    );
    assert!(!dotdot.status.success());
    assert!(
        String::from_utf8_lossy(&dotdot.stderr).contains("would overwrite the entry"),
        "{}",
        String::from_utf8_lossy(&dotdot.stderr)
    );
    assert_eq!(
        fs::read_to_string(&entry).expect("entry preserved"),
        "console.log('nested-ok');\n"
    );
}

#[test]
fn pack_include_supports_glob_patterns_and_rejects_empty_or_escaping_globs() {
    let directory = TempDir::new("include-globs");
    let root = directory.path();
    let project = root.join("project");
    fs::create_dir_all(project.join("assets/nested")).expect("create assets");
    fs::write(project.join("package.json"), r#"{ "name": "glob-demo" }"#).expect("write manifest");
    fs::write(root.join("outside.json"), r#"{ "secret": true }"#).expect("write outside file");
    let entry = project.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    fs::write(project.join("assets/one.json"), r#"{"id":1}"#).expect("write one.json");
    fs::write(project.join("assets/two.json"), r#"{"id":2}"#).expect("write two.json");
    fs::write(project.join("assets/ignore.txt"), "skip").expect("write ignore.txt");
    fs::write(project.join("assets/nested/deep.json"), r#"{"deep":true}"#)
        .expect("write deep.json");

    let cli = copy_cli(&directory);
    fake_link_kit(&project.join("link-kit"), env!("CARGO_PKG_VERSION"));
    let output = root.join("packed-glob");
    let result = run_pack(
        &cli,
        &project,
        &entry,
        &[
            "--include",
            "assets/*.json",
            "-o",
            output.to_str().expect("UTF-8 output path"),
        ],
    );
    assert!(
        result.status.success(),
        "glob pack failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pack = thinpack_pack::read_from_executable(&output)
        .expect("read packed artifact")
        .expect("packed payload");
    let paths: Vec<&str> = pack
        .manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert!(
        paths.contains(&"/__thinpack__/assets/one.json"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"/__thinpack__/assets/two.json"),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"/__thinpack__/assets/ignore.txt"),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"/__thinpack__/assets/nested/deep.json"),
        "{paths:?}"
    );

    let empty = run_pack_raw(
        &cli,
        &project,
        &entry,
        &["--list-capabilities", "--include", "assets/*.yaml"],
    );
    assert!(!empty.status.success());
    let stderr = String::from_utf8_lossy(&empty.stderr);
    assert!(stderr.contains("matched no files"), "{stderr}");

    let escape = run_pack_raw(
        &cli,
        &project,
        &entry,
        &["--list-capabilities", "--include", "../*.json"],
    );
    assert!(!escape.status.success());
    let stderr = String::from_utf8_lossy(&escape.stderr);
    assert!(stderr.contains("outside the project root"), "{stderr}");
}

#[test]
fn list_capabilities_aligns_columns_dynamically_and_reports_full_provenance() {
    let directory = TempDir::new("list-capabilities-provenance");
    let root = directory.path();
    fs::create_dir_all(root.join("src")).expect("create src");
    fs::write(root.join("package.json"), r#"{ "name": "caps-demo" }"#).expect("write manifest");
    let entry = root.join("src/cli.js");
    fs::write(
        &entry,
        "const fs = require('node:fs');\n\
         console.log(typeof fs, typeof fetch, typeof WebAssembly, typeof performance);\n\
         new TextDecoder('shift_jis');\n",
    )
    .expect("write entry");

    let listed = run_pack(
        Path::new(env!("CARGO_BIN_EXE_thinpack")),
        root,
        &entry,
        &["--list-capabilities", "--with", "dns"],
    );
    assert!(
        listed.status.success(),
        "list-capabilities failed:\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let header_col = lines[0].find("required by").expect("required by column");
    for line in &lines[1..] {
        assert!(
            !line.trim_end().ends_with("  -"),
            "module printed unknown `-` provenance:\n{stdout}"
        );
        assert_eq!(
            &line[header_col - 2..header_col],
            "  ",
            "misaligned row: {line}\n{stdout}"
        );
    }
    assert!(stdout.contains("src/cli.js"), "{stdout}");
    assert!(stdout.contains("analyzer (fetch)"), "{stdout}");
    assert!(stdout.contains("analyzer (wasm)"), "{stdout}");
    assert!(stdout.contains("analyzer (encoding)"), "{stdout}");
    assert!(stdout.contains("global performance"), "{stdout}");
    assert!(stdout.contains("(--with)"), "{stdout}");
    assert!(stdout.contains("(ambient)"), "{stdout}");
    assert!(stdout.contains("via fetch"), "{stdout}");
}

#[test]
fn pack_directory_entry_resolves_bin_main_and_multi_bin_errors() {
    let directory = TempDir::new("directory-entry");
    let root = directory.path();
    let cli = copy_cli(&directory);
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));

    // 1. Single-key bin object.
    let single_bin = root.join("single-bin");
    fs::create_dir_all(single_bin.join("bin")).expect("create bin dir");
    fake_link_kit(&single_bin.join("link-kit"), env!("CARGO_PKG_VERSION"));
    fs::write(
        single_bin.join("package.json"),
        r#"{ "name": "single-tool", "bin": { "tool": "./bin/tool.js" } }"#,
    )
    .expect("write single-bin manifest");
    fs::write(single_bin.join("bin/tool.js"), "console.log('tool');\n").expect("write tool.js");
    let out = root.join("out-single");
    let res = run_pack(
        &cli,
        &single_bin,
        Path::new("."),
        &["-o", out.to_str().expect("UTF-8")],
    );
    assert!(
        res.status.success(),
        "pack . with single bin failed:\n{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let pack = thinpack_pack::read_from_executable(&out)
        .expect("read pack")
        .expect("payload");
    assert_eq!(pack.manifest.entry, "/__thinpack__/bin/tool.js");

    // 2. Multi-key bin object fails listing all available bin paths.
    let multi_bin = root.join("multi-bin");
    fs::create_dir_all(multi_bin.join("bin")).expect("create multi bin dir");
    fs::write(
        multi_bin.join("package.json"),
        r#"{ "name": "multi", "bin": { "cli-b": "./bin/b.js", "cli-a": "./bin/a.js" } }"#,
    )
    .expect("write multi-bin manifest");
    let res = run_pack_raw(&cli, &multi_bin, Path::new("."), &["--list-capabilities"]);
    assert!(!res.status.success());
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(stderr.contains("multiple `bin` entries"), "{stderr}");
    assert!(stderr.contains("cli-a: ./bin/a.js"), "{stderr}");
    assert!(stderr.contains("cli-b: ./bin/b.js"), "{stderr}");

    // 3. Fallback to `main`.
    let main_pkg = root.join("main-pkg");
    fs::create_dir_all(main_pkg.join("lib")).expect("create lib dir");
    fs::write(
        main_pkg.join("package.json"),
        r#"{ "name": "main-pkg", "main": "lib/index.js" }"#,
    )
    .expect("write main manifest");
    fs::write(main_pkg.join("lib/index.js"), "module.exports = 42;\n").expect("write lib/index.js");
    let res = run_pack_raw(&cli, &main_pkg, Path::new("."), &["--list-capabilities"]);
    assert!(
        res.status.success(),
        "pack . with main failed:\n{}",
        String::from_utf8_lossy(&res.stderr)
    );

    // 4. `thinpack.json` `entry` works with `thinpack pack .` even without `package.json` or with multi-bin `package.json`.
    let tp_only = root.join("tp-only");
    fs::create_dir_all(tp_only.join("src")).expect("create tp-only src");
    fake_link_kit(&tp_only.join("link-kit"), env!("CARGO_PKG_VERSION"));
    fs::write(tp_only.join("thinpack.json"), r#"{ "entry": "src/a.js" }"#)
        .expect("write thinpack.json");
    fs::write(tp_only.join("src/a.js"), "console.log('tp-only');\n").expect("write a.js");
    let tp_out = root.join("out-tp-only");
    let res = run_pack(
        &cli,
        &tp_only,
        Path::new("."),
        &["-o", tp_out.to_str().expect("UTF-8")],
    );
    assert!(
        res.status.success(),
        "pack . with thinpack.json only failed:\n{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let pack = thinpack_pack::read_from_executable(&tp_out)
        .expect("read tp-only pack")
        .expect("payload");
    assert_eq!(pack.manifest.entry, "/__thinpack__/src/a.js");

    // Multi-bin package.json is disambiguated when thinpack.json sets `entry`.
    fs::write(
        multi_bin.join("bin/a.js"),
        "console.log('disambiguated');\n",
    )
    .expect("write bin/a.js");
    fs::write(
        multi_bin.join("thinpack.json"),
        r#"{ "entry": "bin/a.js" }"#,
    )
    .expect("write multi-bin thinpack.json");
    let disamb = run_pack_raw(&cli, &multi_bin, Path::new("."), &["--list-capabilities"]);
    assert!(
        disamb.status.success(),
        "pack . with multi-bin + thinpack.json entry failed:\n{}",
        String::from_utf8_lossy(&disamb.stderr)
    );
}

#[test]
fn pack_and_run_honor_thinpack_json_package_json_and_cli_overrides() {
    let directory = TempDir::new("project-config");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let cache = root.join("cache");
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));

    let project = root.join("app");
    fs::create_dir_all(project.join("src")).expect("create src");
    fs::create_dir_all(project.join("data")).expect("create data");
    fs::write(
        project.join("src/cli.js"),
        "require('missing-optional-pkg');\nconsole.log('configured');\n",
    )
    .expect("write entry");
    fs::write(project.join("data/info.json"), r#"{"ok":true}"#).expect("write data file");
    fs::write(project.join("data/sea.txt"), "from-config").expect("write sea asset");
    fs::write(project.join("data/override.txt"), "from-cli").expect("write cli asset");

    // 1. `package.json#thinpack` works when no `thinpack.json` exists.
    fs::write(
        project.join("package.json"),
        r#"{
            "name": "cfg-app",
            "thinpack": {
                "entry": "src/cli.js",
                "output": "dist/from-pkg",
                "compression": "max",
                "allowMissing": ["missing-optional-pkg"],
                "include": ["data/*.json"],
                "assets": { "msg": "data/sea.txt" },
                "bytecodeCache": false
            }
        }"#,
    )
    .expect("write package.json");

    // Pre-seed runtime for pack.
    let listed = run_cli_with_cache(&cli, &project, &cache, &["pack", "--list-capabilities"]);
    assert!(
        listed.status.success(),
        "pack --list-capabilities via package.json#thinpack failed:\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let caps = super::support::listed_capabilities(&listed.stdout);
    let cap_refs: Vec<_> = caps.iter().map(String::as_str).collect();
    let hash = thinpack_caps::capabilities_hash(&cap_refs);
    fake_runtime(
        &cache
            .join("link-kits")
            .join("a".repeat(64))
            .join(format!("{hash:016x}"))
            .join("thinpack-rt"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &caps,
        hash,
        thinpack_pack::TEMPLATE_API,
    );

    let packed_pkg = run_cli_with_cache(&cli, &project, &cache, &["pack"]);
    assert!(
        packed_pkg.status.success(),
        "bare `thinpack pack` using package.json#thinpack failed:\n{}",
        String::from_utf8_lossy(&packed_pkg.stderr)
    );
    let out_pkg = project.join("dist/from-pkg");
    assert!(
        out_pkg.is_file(),
        "output from package.json#thinpack missing"
    );
    let pack = thinpack_pack::read_from_executable(&out_pkg)
        .expect("read pack")
        .expect("payload");
    assert!(!pack.manifest.bytecode_cache);
    assert_eq!(
        pack.asset("msg").as_deref(),
        Some(b"from-config".as_slice())
    );
    assert!(
        pack.manifest
            .files
            .iter()
            .any(|file| file.path == "/__thinpack__/data/info.json")
    );

    // 2. `thinpack.json` takes precedence over `package.json#thinpack`, and CLI overrides config.
    fs::write(
        project.join("thinpack.json"),
        r#"{
            "entry": "src/cli.js",
            "output": "dist/from-thinpack-json",
            "allowMissing": ["missing-optional-pkg"],
            "assets": { "msg": "data/sea.txt" }
        }"#,
    )
    .expect("write thinpack.json");

    let packed_override = run_cli_with_cache(
        &cli,
        &project,
        &cache,
        &[
            "pack",
            "-o",
            "dist/from-cli",
            "--asset",
            "msg=data/override.txt",
        ],
    );
    assert!(
        packed_override.status.success(),
        "pack with thinpack.json + CLI override failed:\n{}",
        String::from_utf8_lossy(&packed_override.stderr)
    );
    let out_cli = project.join("dist/from-cli");
    assert!(out_cli.is_file());
    let pack = thinpack_pack::read_from_executable(&out_cli)
        .expect("read cli-override pack")
        .expect("payload");
    assert!(pack.manifest.bytecode_cache);
    assert_eq!(pack.asset("msg").as_deref(), Some(b"from-cli".as_slice()));

    // 3. `--no-config` ignores config (so missing-optional-pkg fails when not on CLI).
    let no_cfg = run_cli_with_cache(
        &cli,
        &project,
        &cache,
        &["pack", "src/cli.js", "--no-config", "--list-capabilities"],
    );
    assert!(!no_cfg.status.success());
    assert!(
        String::from_utf8_lossy(&no_cfg.stderr).contains("missing-optional-pkg"),
        "{}",
        String::from_utf8_lossy(&no_cfg.stderr)
    );

    // 4. `--config <path>` loads explicit config and validates unknown fields strictly.
    let bad_cfg = root.join("bad.json");
    fs::write(&bad_cfg, r#"{ "unknownOption": true }"#).expect("write bad config");
    let bad_res = run_cli_with_cache(
        &cli,
        &project,
        &cache,
        &[
            "pack",
            "--config",
            bad_cfg.to_str().expect("UTF-8"),
            "--list-capabilities",
        ],
    );
    assert!(!bad_res.status.success());
    assert!(
        String::from_utf8_lossy(&bad_res.stderr).contains("unknown field `unknownOption`"),
        "{}",
        String::from_utf8_lossy(&bad_res.stderr)
    );

    // 5. `thinpack run` honors shared config fields (`entry`, `allowMissing`) AND forwards trailing args.
    let runtime_log = root.join("run-args.log");
    let mut cmd = Command::new(&cli);
    cmd.current_dir(&project)
        .env("THINPACK_CACHE", &cache)
        .env("THINPACK_TEST_RUNTIME_LOG", &runtime_log)
        .args(["run", "src/cli.js", "serve", "--port", "3000"]);
    let run_res = run_with_timeout(&mut cmd);
    assert!(
        run_res.status.success(),
        "thinpack run with config allowMissing and trailing args failed:\n{}",
        String::from_utf8_lossy(&run_res.stderr)
    );
    let logged = fs::read_to_string(&runtime_log).expect("read runtime log");
    let logged_lines: Vec<&str> = logged.lines().collect();
    assert_eq!(logged_lines.len(), 4, "{logged}");
    assert!(logged_lines[0].ends_with("src/cli.js"), "{logged}");
    assert_eq!(&logged_lines[1..], ["serve", "--port", "3000"]);
}

#[test]
fn run_reuses_dev_runtime_across_capability_changes_and_supports_exact_opt_in() {
    let directory = TempDir::new("fast-dev-run");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let cache = root.join("cache");
    let entry = root.join("app.js");

    // 1. With link kit: default `thinpack run` links full-kit dev runtime ONCE.
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));
    fs::write(&entry, "console.log('v1');\n").expect("write v1");
    let first = run_cli_with_cache(&cli, root, &cache, &["run", "app.js"]);
    assert!(
        first.status.success(),
        "first dev run failed:\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("link-kit/link.log")).expect("link log after v1"),
        "bare\n"
    );

    // 2. Adding new Node built-ins (`fs`, `crypto`, `path`) does NOT trigger a relink!
    fs::write(
        &entry,
        "require('node:fs');\nrequire('node:crypto');\nrequire('node:path');\nconsole.log('v2');\n",
    )
    .expect("write v2");
    let second = run_cli_with_cache(&cli, root, &cache, &["run", "app.js"]);
    assert!(
        second.status.success(),
        "second dev run failed:\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("link-kit/link.log")).expect("link log after v2"),
        "bare\n",
        "adding built-in imports must not relink the dev runtime"
    );

    // 3. `--exact-capabilities` opts into linking the exact closure.
    let listed = run_pack_raw(&cli, root, &entry, &["--list-capabilities"]);
    let exact_caps = super::support::listed_capabilities(&listed.stdout);
    let exact_refs: Vec<_> = exact_caps.iter().map(String::as_str).collect();
    let exact_hash = thinpack_caps::capabilities_hash(&exact_refs);
    let exact_runtime = cache
        .join("link-kits")
        .join("a".repeat(64))
        .join(format!("{exact_hash:016x}"))
        .join("thinpack-rt");
    fake_runtime(
        &exact_runtime,
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &exact_caps,
        exact_hash,
        thinpack_pack::TEMPLATE_API,
    );
    let exact_run = run_cli_with_cache(
        &cli,
        root,
        &cache,
        &["run", "--exact-capabilities", "app.js"],
    );
    assert!(
        exact_run.status.success(),
        "exact-capabilities run failed:\n{}",
        String::from_utf8_lossy(&exact_run.stderr)
    );
}

#[test]
fn run_falls_back_to_sibling_dev_runtime_without_link_kit() {
    let no_kit_dir = TempDir::new("run-sibling-fallback");
    let no_kit_root = no_kit_dir.path();
    let no_kit_cli = copy_cli(&no_kit_dir);
    let all_caps: Vec<String> = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let all_refs: Vec<&str> = all_caps.iter().map(String::as_str).collect();
    fake_runtime(
        &no_kit_cli.with_file_name("thinpack-rt"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &all_caps,
        thinpack_caps::capabilities_hash(&all_refs),
        thinpack_pack::TEMPLATE_API,
    );
    let fallback_entry = no_kit_root.join("main.js");
    fs::write(&fallback_entry, "require('node:os');\n").expect("write fallback entry");
    let log = no_kit_root.join("sibling.log");
    let mut cmd = Command::new(&no_kit_cli);
    cmd.current_dir(no_kit_root)
        .env("THINPACK_CACHE", no_kit_root.join("cache"))
        .env("THINPACK_TEST_RUNTIME_LOG", &log)
        .args([
            "run",
            "--allow-missing",
            "unused-pkg",
            "main.js",
            "--",
            "arg1",
        ]);
    let fallback = run_with_timeout(&mut cmd);
    assert!(
        fallback.status.success(),
        "sibling runtime fallback failed:\n{}",
        String::from_utf8_lossy(&fallback.stderr)
    );
    assert!(
        fs::read_to_string(&log)
            .expect("read sibling log")
            .contains("arg1")
    );

    // Flags matching thinpack options after `<entry>` forward directly to the script!
    let flags_log = no_kit_root.join("script-flags.log");
    let mut cmd = Command::new(&no_kit_cli);
    cmd.current_dir(no_kit_root)
        .env("THINPACK_CACHE", no_kit_root.join("cache"))
        .env("THINPACK_TEST_RUNTIME_LOG", &flags_log)
        .args([
            "run", "main.js", "--help", "--config", "app.yml", "--strict",
        ]);
    let forwarded = run_with_timeout(&mut cmd);
    assert!(
        forwarded.status.success(),
        "run forwarding script flags matching thinpack flags failed:\n{}",
        String::from_utf8_lossy(&forwarded.stderr)
    );
    let logged = fs::read_to_string(&flags_log).expect("read script flags log");
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(&lines[1..], ["--help", "--config", "app.yml", "--strict"]);
}

#[test]
fn cache_subcommands_dir_info_prune_and_clean_manage_cache_buckets() {
    let directory = TempDir::new("cache-subcommand");
    let root = directory.path();
    let cli = copy_cli(&directory);
    let cache = root.join("cache");
    fake_link_kit(&root.join("link-kit"), env!("CARGO_PKG_VERSION"));

    // `thinpack cache dir`
    let dir_out = run_cli_with_cache(&cli, root, &cache, &["cache", "dir"]);
    assert!(dir_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&dir_out.stdout).trim(),
        cache.to_string_lossy()
    );

    // Populate cache buckets.
    let active_kit = "a".repeat(64);
    let stale_kit = "b".repeat(64);
    let keep_tpl = cache
        .join("link-kits")
        .join(&active_kit)
        .join("0000000000000001");
    let old_ver_tpl = cache
        .join("link-kits")
        .join(&active_kit)
        .join("0000000000000002");
    let unused_kit_tpl = cache
        .join("link-kits")
        .join(&stale_kit)
        .join("0000000000000003");
    for path in [&keep_tpl, &old_ver_tpl, &unused_kit_tpl] {
        fs::create_dir_all(path).expect("create template dir");
        fs::write(path.join("thinpack-rt"), vec![0u8; 2048]).expect("write fake template");
    }
    fs::write(
        keep_tpl.join("meta.json"),
        format!(
            r#"{{"version":"{}","template_api":"{}"}}"#,
            env!("CARGO_PKG_VERSION"),
            thinpack_pack::TEMPLATE_API
        ),
    )
    .expect("write keep meta");
    fs::write(
        old_ver_tpl.join("meta.json"),
        r#"{"version":"0.1.0","template_api":"2"}"#,
    )
    .expect("write old meta");

    fs::create_dir_all(cache.join("bytecode")).expect("create bytecode dir");
    let old_qbc = cache.join("bytecode/old.qbc");
    let new_qbc = cache.join("bytecode/new.qbc");
    fs::write(&old_qbc, vec![1u8; 600 * 1024]).expect("write old qbc");
    fs::File::options()
        .write(true)
        .open(&old_qbc)
        .expect("open old qbc")
        .set_modified(SystemTime::now() - Duration::from_secs(300))
        .expect("set old mtime");
    fs::write(&new_qbc, vec![2u8; 600 * 1024]).expect("write new qbc");

    fs::create_dir_all(cache.join("wasm")).expect("create wasm dir");
    fs::write(cache.join("wasm/libiwasm.so"), vec![3u8; 4096]).expect("write wasm lib");

    // `thinpack cache info`
    let info = run_cli_with_cache(&cli, root, &cache, &["cache", "info"]);
    assert!(info.status.success());
    let info_stdout = String::from_utf8_lossy(&info.stdout);
    assert!(info_stdout.contains("templates"), "{info_stdout}");
    assert!(info_stdout.contains("bytecode"), "{info_stdout}");
    assert!(info_stdout.contains("wasm"), "{info_stdout}");
    assert!(info_stdout.contains("total"), "{info_stdout}");

    // `thinpack cache prune` with THINPACK_BC_CACHE_MAX_MB=1 trims old.qbc + stale templates.
    let mut prune_cmd = Command::new(&cli);
    prune_cmd
        .current_dir(root)
        .env("THINPACK_CACHE", &cache)
        .env("THINPACK_BC_CACHE_MAX_MB", "1")
        .args(["cache", "prune"]);
    let pruned = run_with_timeout(&mut prune_cmd);
    assert!(
        pruned.status.success(),
        "cache prune failed:\n{}",
        String::from_utf8_lossy(&pruned.stderr)
    );
    let prune_stdout = String::from_utf8_lossy(&pruned.stdout);
    assert!(prune_stdout.contains("pruned "), "{prune_stdout}");
    assert!(keep_tpl.exists(), "active current template must survive");
    assert!(!old_ver_tpl.exists(), "old-version template must be pruned");
    assert!(
        !unused_kit_tpl.exists(),
        "unused-kit template must be pruned"
    );
    assert!(!old_qbc.exists(), "oldest qbc exceeding cap must be pruned");
    assert!(new_qbc.exists(), "newest qbc within cap must survive");

    // `thinpack cache clean --wasm` clears only wasm.
    let clean_wasm = run_cli_with_cache(&cli, root, &cache, &["cache", "clean", "--wasm"]);
    assert!(clean_wasm.status.success());
    assert!(!cache.join("wasm").exists());
    assert!(cache.join("bytecode").exists());
    assert!(cache.join("link-kits").exists());

    // `thinpack cache clean --all` clears remaining buckets.
    let clean_all = run_cli_with_cache(&cli, root, &cache, &["cache", "clean", "--all"]);
    assert!(clean_all.status.success());
    assert!(!cache.join("bytecode").exists());
    assert!(!cache.join("link-kits").exists());
}
