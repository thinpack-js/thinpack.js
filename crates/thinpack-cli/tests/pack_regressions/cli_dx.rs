use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use super::support::{
    TempDir, all_capability_names, ambient_capabilities, copy_cli, fake_link_kit, fake_runtime,
    listed_capabilities, run_pack, run_pack_raw, run_with_timeout,
};

const VER: &str = env!("CARGO_PKG_VERSION");

struct Harness {
    dir: TempDir,
    cli: PathBuf,
    cache: PathBuf,
}

impl Harness {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let cli = copy_cli(&dir);
        let cache = dir.path().join("cache");
        Self { dir, cli, cache }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn run_env(&self, cwd: &Path, env: Option<(&str, &OsStr)>, args: &str) -> Output {
        let mut cmd = Command::new(&self.cli);
        cmd.current_dir(cwd).env("THINPACK_CACHE", &self.cache);
        cmd.args(args.split_whitespace());
        if let Some((k, v)) = env {
            cmd.env(k, v);
        }
        run_with_timeout(&mut cmd)
    }

    fn ok(&self, cwd: &Path, args: &str) -> String {
        assert_ok(&self.run_env(cwd, None, args))
    }

    fn err(&self, cwd: &Path, args: &str, needle: &str) {
        assert_err(&self.run_env(cwd, None, args), needle);
    }

    fn logged(&self, cwd: &Path, args: &str) -> Vec<String> {
        let p = self.root().join("runtime.log");
        let _ = fs::remove_file(&p);
        let env = Some(("THINPACK_TEST_RUNTIME_LOG", p.as_os_str()));
        assert_ok(&self.run_env(cwd, env, args));
        fs::read_to_string(&p)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn pack(&self, cwd: &Path, entry: &str, extra: &str) {
        let args: Vec<_> = extra.split_whitespace().collect();
        assert_ok(&run_pack(&self.cli, cwd, Path::new(entry), &args));
    }

    fn seed(&self, list_stdout: &str) {
        let caps = listed_capabilities(list_stdout.as_bytes());
        let refs: Vec<_> = caps.iter().map(String::as_str).collect();
        let hash = thinpack_caps::capabilities_hash(&refs);
        let rel = format!("link-kits/{}/{hash:016x}/thinpack-rt", "a".repeat(64));
        write_runtime(&self.cache.join(rel), &caps, hash);
    }
}

fn write_runtime(path: &Path, caps: &[String], hash: u64) {
    fake_runtime(
        path,
        VER,
        "quickjs",
        caps,
        hash,
        thinpack_pack::TEMPLATE_API,
    );
}

fn put(path: &Path, data: impl AsRef<[u8]>) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, data).unwrap();
}

fn assert_ok(out: &Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_err(out: &Output, needle: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains(needle),
        "expected {needle:?} in:\n{err}"
    );
}

fn read_pack(path: &Path) -> thinpack_pack::Pack {
    thinpack_pack::read_from_executable(path).unwrap().unwrap()
}

#[test]
fn pack_auto_creates_missing_output_parent_directories() {
    let dir = TempDir::new("auto-create-output-dirs");
    let r = dir.path();
    let entry = r.join("main.js");
    put(&entry, "console.log('nested-ok');\n");
    fake_link_kit(&r.join("link-kit"), VER);

    let out = r.join("dist/sub/deep/my-cli");
    assert!(!r.join("dist").exists());
    let bin = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    assert_ok(&run_pack(bin, r, &entry, &["-o", "dist/sub/deep/my-cli"]));
    assert!(out.is_file() && read_pack(&out).manifest.entry == "/__thinpack__/main.js");

    // Non-existent `..` parent pointing back at entry must not overwrite entry.
    let res = run_pack_raw(bin, r, &entry, &["-o", "nonexistent/../main.js"]);
    assert_err(&res, "would overwrite the input");
    assert_eq!(
        fs::read_to_string(&entry).unwrap(),
        "console.log('nested-ok');\n"
    );
}

#[test]
fn pack_refuses_to_overwrite_any_input() {
    let dir = TempDir::new("output-overwrites-input");
    let r = dir.path();
    let entry = r.join("main.cjs");
    let files = [
        ("main.cjs", "console.log(require('./lib.cjs'));\n"),
        ("lib.cjs", "module.exports = 'lib ok';\n"),
        ("data.txt", "data\n"),
        ("asset.bin", "asset\n"),
        ("package.json", r#"{ "name": "app" }"#),
        ("thinpack.json", r#"{ "include": ["data.txt"] }"#),
        (
            "thinpack.trace.json",
            r#"{ "version": 1, "modules": [], "assets": [], "capabilities": [] }"#,
        ),
    ];
    for (name, contents) in files {
        put(&r.join(name), contents);
    }
    fake_link_kit(&r.join("link-kit"), VER);
    let bin = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    for (name, contents) in files {
        let res = run_pack_raw(
            bin,
            r,
            &entry,
            &[
                "--asset",
                "blob=asset.bin",
                "--trace-file",
                "thinpack.trace.json",
                "-o",
                name,
            ],
        );
        assert_err(&res, "would overwrite the input");
        assert_eq!(
            fs::read_to_string(r.join(name)).unwrap(),
            contents,
            "{name}"
        );
    }
}

#[test]
fn pack_include_supports_glob_patterns_and_rejects_empty_or_escaping_globs() {
    let h = Harness::new("include-globs");
    let proj = h.root().join("project");
    put(&h.root().join("outside.json"), r#"{"secret":true}"#);
    for (rel, body) in [
        ("package.json", r#"{"name":"glob-demo"}"#),
        ("main.js", "module.exports = 1;\n"),
        ("assets/one.json", r#"{"id":1}"#),
        ("assets/two.json", r#"{"id":2}"#),
        ("assets/ignore.txt", "skip"),
        ("assets/nested/deep.json", r#"{"deep":true}"#),
    ] {
        put(&proj.join(rel), body);
    }

    fake_link_kit(&proj.join("link-kit"), VER);
    h.pack(
        &proj,
        "main.js",
        "--include assets/*.json -o ../packed-glob",
    );
    let pack = read_pack(&h.root().join("packed-glob"));
    let has = |p: &str| pack.manifest.files.iter().any(|f| f.path == p);
    assert!(has("/__thinpack__/assets/one.json") && has("/__thinpack__/assets/two.json"));
    assert!(
        !has("/__thinpack__/assets/ignore.txt") && !has("/__thinpack__/assets/nested/deep.json")
    );

    let empty = "pack main.js --list-capabilities --include assets/*.yaml";
    let escape = "pack main.js --list-capabilities --include ../*.json";
    h.err(&proj, empty, "matched no files");
    h.err(&proj, escape, "outside the project root");
}

#[test]
fn list_capabilities_aligns_columns_dynamically_and_reports_full_provenance() {
    let dir = TempDir::new("list-capabilities-provenance");
    let r = dir.path();
    let entry = r.join("src/cli.js");
    put(&r.join("package.json"), r#"{"name":"caps-demo"}"#);
    put(
        &entry,
        "const fs = require('node:fs');\n\
         console.log(fs, fetch, WebAssembly, performance);\n\
         new TextDecoder('shift_jis');\n",
    );

    let bin = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    let args = ["--list-capabilities", "--with", "dns"];
    let stdout = assert_ok(&run_pack(bin, r, &entry, &args));
    let lines: Vec<_> = stdout.lines().collect();
    let col = lines[0].find("required by").expect("required by column");
    for line in &lines[1..] {
        let ok = !line.trim_end().ends_with("  -") && &line[col - 2..col] == "  ";
        assert!(ok, "{line}\n{stdout}");
    }
    let cli = Path::new("src").join("cli.js").display().to_string();
    let fetch_reason = format!("global fetch ({cli})");
    let wasm_reason = format!("global WebAssembly ({cli})");
    let encoding_reason = format!("TextDecoder(encoding) ({cli})");
    let perf_reason = format!("global performance ({cli})");
    for s in [
        cli.as_str(),
        fetch_reason.as_str(),
        wasm_reason.as_str(),
        encoding_reason.as_str(),
        perf_reason.as_str(),
        "(--with)",
        "(ambient)",
        "via fetch",
    ] {
        assert!(stdout.contains(s), "missing {s:?} in:\n{stdout}");
    }
}

#[test]
fn pack_directory_entry_resolves_bin_main_and_multi_bin_errors() {
    let h = Harness::new("directory-entry");
    let r = h.root();
    fake_link_kit(&r.join("link-kit"), VER);

    let single = r.join("single-bin");
    fake_link_kit(&single.join("link-kit"), VER);
    let spkg = r#"{"name":"single","bin":{"tool":"./bin/tool.js"}}"#;
    put(&single.join("package.json"), spkg);
    put(&single.join("bin/tool.js"), "console.log('tool');\n");
    h.pack(&single, ".", "-o ../out-single");
    let got = read_pack(&r.join("out-single")).manifest.entry;
    assert_eq!(got, "/__thinpack__/bin/tool.js");

    let multi = r.join("multi-bin");
    let mpkg = r#"{"name":"multi","bin":{"cli-b":"./bin/b.js","cli-a":"./bin/a.js"}}"#;
    put(&multi.join("package.json"), mpkg);
    let res = h.run_env(&multi, None, "pack . --list-capabilities");
    for s in [
        "multiple `bin` entries",
        "cli-a: ./bin/a.js",
        "cli-b: ./bin/b.js",
    ] {
        assert_err(&res, s);
    }

    let main_pkg = r.join("main-pkg");
    let main_json = r#"{"name":"main-pkg","main":"lib/index.js"}"#;
    put(&main_pkg.join("package.json"), main_json);
    put(&main_pkg.join("lib/index.js"), "module.exports = 42;\n");
    h.ok(&main_pkg, "pack . --list-capabilities");

    // `thinpack.json` `entry` works without `package.json` and disambiguates multi-bin.
    let tp = r.join("tp-only");
    fake_link_kit(&tp.join("link-kit"), VER);
    put(&tp.join("thinpack.json"), r#"{"entry":"src/a.js"}"#);
    put(&tp.join("src/a.js"), "console.log('tp-only');\n");
    h.pack(&tp, ".", "-o ../out-tp-only");
    let got = read_pack(&r.join("out-tp-only")).manifest.entry;
    assert_eq!(got, "/__thinpack__/src/a.js");

    put(&multi.join("bin/a.js"), "console.log('disambiguated');\n");
    put(&multi.join("thinpack.json"), r#"{"entry":"bin/a.js"}"#);
    h.ok(&multi, "pack . --list-capabilities");
}

#[test]
fn pack_and_run_honor_thinpack_json_package_json_and_cli_overrides() {
    let h = Harness::new("project-config");
    let proj = h.root().join("app");
    fake_link_kit(&h.root().join("link-kit"), VER);
    let src = "require('missing-optional-pkg');\nconsole.log('configured');\n";
    for (rel, body) in [
        ("src/cli.js", src),
        ("data/info.json", r#"{"ok":true}"#),
        ("data/sea.txt", "from-config"),
        ("data/override.txt", "from-cli"),
    ] {
        put(&proj.join(rel), body);
    }
    let pkg = r#"{"name":"cfg-app","thinpack":{"entry":"src/cli.js","output":"dist/from-pkg",
        "compression":"max","allowMissing":["missing-optional-pkg"],"include":["data/*.json"],
        "assets":{"msg":"data/sea.txt"},"bytecodeCache":false}}"#;
    put(&proj.join("package.json"), pkg);

    // 1. `package.json#thinpack` drives bare `thinpack pack`.
    let listed = h.ok(&proj, "pack --list-capabilities");
    h.seed(&listed);
    h.ok(&proj, "pack");
    let pack = read_pack(&proj.join("dist/from-pkg"));
    assert!(
        !pack.manifest.bytecode_cache
            && pack.manifest.bytecode.is_empty()
            && pack.asset("msg").as_deref() == Some(&b"from-config"[..])
    );
    assert!(
        pack.manifest
            .files
            .iter()
            .any(|f| f.path == "/__thinpack__/data/info.json")
    );

    // 2. `thinpack.json` beats `package.json#thinpack`, and CLI overrides config.
    let tp = r#"{"entry":"src/cli.js","output":"dist/from-tp","allowMissing":["missing-optional-pkg"],"assets":{"msg":"data/sea.txt"}}"#;
    put(&proj.join("thinpack.json"), tp);
    h.ok(
        &proj,
        "pack -o dist/from-cli --bytecode-cache --asset msg=data/override.txt",
    );
    let pack = read_pack(&proj.join("dist/from-cli"));
    assert!(
        pack.manifest.bytecode_cache
            && !pack.manifest.bytecode.is_empty()
            && pack.asset("msg").as_deref() == Some(&b"from-cli"[..])
    );

    // 3. `--no-config` ignores config; `--config <path>` validates unknown fields strictly.
    let no_cfg = "pack src/cli.js --no-config --list-capabilities";
    h.err(&proj, no_cfg, "missing-optional-pkg");
    put(&h.root().join("bad.json"), r#"{"unknownOption":true}"#);
    let bad_cmd = "pack --config ../bad.json --list-capabilities";
    h.err(&proj, bad_cmd, "unknown field `unknownOption`");

    // 4. `thinpack run` honors shared config fields and forwards trailing args.
    let lines = h.logged(&proj, "run src/cli.js serve --port 3000");
    assert!(
        lines.len() == 4 && lines[0].ends_with("src/cli.js"),
        "{lines:?}"
    );
    assert_eq!(&lines[1..], ["serve", "--port", "3000"]);
}

#[test]
fn run_reuses_dev_runtime_across_capability_changes_and_supports_exact_opt_in() {
    let h = Harness::new("fast-dev-run");
    let r = h.root();
    let entry = r.join("app.js");
    let log = r.join("link-kit/link.log");
    fake_link_kit(&r.join("link-kit"), VER);

    put(&entry, "console.log('v1');\n");
    h.ok(r, "run app.js");
    assert_eq!(fs::read_to_string(&log).unwrap(), "bare\n");

    // Adding Node built-ins must not trigger a relink.
    let v2 =
        "require('node:fs');\nrequire('node:crypto');\nrequire('node:path');\nconsole.log('v2');\n";
    put(&entry, v2);
    h.ok(r, "run app.js");
    assert_eq!(fs::read_to_string(&log).unwrap(), "bare\n");

    // `--exact-capabilities` opts into linking/running the exact closure.
    let listed = h.ok(r, "pack app.js --list-capabilities");
    h.seed(&listed);
    h.ok(r, "run --exact-capabilities app.js");
}

#[test]
fn run_falls_back_to_sibling_dev_runtime_without_link_kit() {
    let h = Harness::new("run-sibling-fallback");
    let r = h.root();
    let caps: Vec<_> = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let refs: Vec<_> = caps.iter().map(String::as_str).collect();
    write_runtime(
        &h.cli.with_file_name("thinpack-rt"),
        &caps,
        thinpack_caps::capabilities_hash(&refs),
    );
    put(&r.join("main.js"), "require('node:os');\n");

    let lines = h.logged(r, "run --allow-missing unused-pkg main.js -- arg1");
    assert!(lines.iter().any(|l| l == "arg1"), "{lines:?}");

    // Flags matching thinpack options after `<entry>` forward directly to the script.
    let lines = h.logged(r, "run main.js --help --config app.yml --strict");
    assert_eq!(&lines[1..], ["--help", "--config", "app.yml", "--strict"]);
}

#[test]
fn cache_subcommands_dir_info_prune_and_clean_manage_cache_buckets() {
    let h = Harness::new("cache-subcommand");
    let r = h.root();
    fake_link_kit(&r.join("link-kit"), VER);
    assert_eq!(h.ok(r, "cache dir").trim(), h.cache.to_string_lossy());

    let (active, stale) = ("a".repeat(64), "b".repeat(64));
    let keep = h.cache.join(format!("link-kits/{active}/0000000000000001"));
    let old_ver = h.cache.join(format!("link-kits/{active}/0000000000000002"));
    let unused = h.cache.join(format!("link-kits/{stale}/0000000000000003"));
    for tpl in [&keep, &old_ver, &unused] {
        put(&tpl.join("thinpack-rt"), vec![0u8; 2048]);
    }
    let api = thinpack_pack::TEMPLATE_API;
    put(
        &keep.join("meta.json"),
        format!(r#"{{"version":"{VER}","template_api":"{api}"}}"#),
    );
    put(
        &old_ver.join("meta.json"),
        r#"{"version":"0.1.0","template_api":"2"}"#,
    );

    let (old_qbc, new_qbc) = (
        h.cache.join("bytecode/old.qbc"),
        h.cache.join("bytecode/new.qbc"),
    );
    put(&old_qbc, vec![1u8; 600 * 1024]);
    let old_t = SystemTime::now() - Duration::from_secs(300);
    fs::File::options()
        .write(true)
        .open(&old_qbc)
        .unwrap()
        .set_modified(old_t)
        .unwrap();
    put(&new_qbc, vec![2u8; 600 * 1024]);
    put(&h.cache.join("wasm/libiwasm.so"), vec![3u8; 4096]);
    put(
        &h.cache
            .join(format!("kits/{VER}/aarch64-apple-darwin/kit.json")),
        vec![4u8; 2048],
    );
    put(
        &h.cache.join(format!(
            "launcher/thinpack-{VER}-x86_64-unknown-linux-gnu/thinpack"
        )),
        vec![5u8; 4096],
    );

    let info = h.ok(r, "cache info");
    for s in ["templates", "bytecode", "wasm", "kits", "launcher", "total"] {
        assert!(info.contains(s), "{info}");
    }
    let env = Some(("THINPACK_BC_CACHE_MAX_MB", OsStr::new("1")));
    let pruned = assert_ok(&h.run_env(r, env, "cache prune"));
    assert!(pruned.contains("pruned ") && keep.exists() && !old_ver.exists() && !unused.exists());
    assert!(!old_qbc.exists() && new_qbc.exists());

    h.ok(r, "cache clean --wasm");
    assert!(!h.cache.join("wasm").exists() && h.cache.join("bytecode").exists());
    assert!(
        h.cache.join("link-kits").exists()
            && h.cache.join("kits").exists()
            && h.cache.join("launcher").exists()
    );
    let cleaned_kits = h.ok(r, "cache clean --kits");
    assert!(cleaned_kits.contains("cleaned kits") && !h.cache.join("kits").exists());
    assert!(h.cache.join("launcher").exists() && h.cache.join("bytecode").exists());
    let cleaned_launcher = h.ok(r, "cache clean --launcher");
    assert!(cleaned_launcher.contains("cleaned launcher") && !h.cache.join("launcher").exists());
    assert!(h.cache.join("bytecode").exists() && h.cache.join("link-kits").exists());
    h.ok(r, "cache clean --all");
    assert!(!h.cache.join("bytecode").exists() && !h.cache.join("link-kits").exists());
}

#[test]
fn templates_command_displays_human_readable_sizes_and_capabilities() {
    let h = Harness::new("templates-display");
    let r = h.root();

    assert_eq!(h.ok(r, "templates").trim(), "no templates cached yet");

    let kit_id = "a".repeat(64);
    let ambient: Vec<String> = ambient_capabilities()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut with_extras = ambient.clone();
    with_extras.push("fs".to_owned());
    with_extras.push("crypto".to_owned());
    let all_caps: Vec<String> = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect();

    for caps in [&ambient, &with_extras, &all_caps] {
        let refs: Vec<_> = caps.iter().map(String::as_str).collect();
        let hash = thinpack_caps::capabilities_hash(&refs);
        let dir = h.cache.join(format!("link-kits/{kit_id}/{hash:016x}"));
        let path = dir.join("thinpack-rt");
        write_runtime(&path, caps, hash);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            for d in [
                h.cache.as_path(),
                &h.cache.join("link-kits"),
                &h.cache.join(format!("link-kits/{kit_id}")),
                &dir,
            ] {
                fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    let out = h.ok(r, "templates");
    let lines: Vec<_> = out.lines().collect();
    assert!(
        lines[0].contains("version")
            && lines[0].contains("backend")
            && lines[0].contains("target")
            && lines[0].contains("size")
            && lines[0].contains("modules")
            && lines[0].contains("capabilities"),
        "unexpected header:\n{out}"
    );
    assert!(out.contains("ambient ("), "missing ambient summary:\n{out}");
    assert!(
        out.contains("ambient + crypto, fs"),
        "missing extras summary:\n{out}"
    );
    assert!(
        lines.iter().any(|l| l.ends_with("  all")),
        "missing all-capabilities row:\n{out}"
    );
    assert!(
        out.contains("3 templates, ") && out.contains(" total (cache: "),
        "missing summary footer:\n{out}"
    );
    assert!(
        !out.contains(&kit_id),
        "raw 64-char kit hash should not clutter template rows:\n{out}"
    );
}

#[test]
fn pack_full_includes_all_capabilities_and_shares_dev_runtime_template() {
    let h = Harness::new("pack-full-mode");
    let r = h.root();
    let entry = r.join("main.js");
    let log = r.join("link-kit/link.log");
    fake_link_kit(&r.join("link-kit"), VER);
    put(&entry, "console.log('hello-full');\n");

    let listed = h.ok(r, "pack main.js --full --list-capabilities");
    let caps = listed_capabilities(listed.as_bytes());
    let mut expected_all: Vec<String> = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    expected_all
        .sort_unstable_by_key(|name| thinpack_caps::module(name).unwrap().registration_order);
    assert_eq!(caps, expected_all);
    assert!(listed.contains("(--full)"), "{listed}");

    // `thinpack run` links and caches the full dev runtime once; `pack --full` reuses it.
    h.ok(r, "run main.js");
    assert_eq!(fs::read_to_string(&log).unwrap(), "bare\n");

    h.ok(r, "pack main.js --full -o full-app");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "bare\n",
        "pack --full should reuse the cached dev runtime without relinking"
    );
    let pack = read_pack(&r.join("full-app"));
    let mut packed_caps = pack.manifest.capabilities;
    packed_caps.sort_unstable();
    let mut sorted_all = expected_all;
    sorted_all.sort_unstable();
    assert_eq!(packed_caps, sorted_all);

    // `--full --without sqlite` removes `sqlite` while keeping the rest.
    let without_sqlite = h.ok(
        r,
        "pack main.js --full --without sqlite --list-capabilities",
    );
    let reduced = listed_capabilities(without_sqlite.as_bytes());
    assert!(!reduced.iter().any(|c| c == "sqlite"));
    assert_eq!(reduced.len(), sorted_all.len() - 1);
}

#[test]
fn cache_prune_and_post_link_evict_templates_by_lru() {
    let h = Harness::new("template-cache-lru");
    let r = h.root();
    let kit = "a".repeat(64);
    let api = thinpack_pack::TEMPLATE_API;
    fake_link_kit(&r.join("link-kit"), VER);

    let now = SystemTime::now();
    let seed_tpl = |hash: &str, age_secs: u64| {
        let dir = h.cache.join(format!("link-kits/{kit}/{hash}"));
        let bin = dir.join("thinpack-rt");
        let meta = dir.join("meta.json");
        put(&bin, vec![7u8; 4096]);
        put(
            &meta,
            format!(r#"{{"version":"{VER}","template_api":"{api}"}}"#),
        );
        let stamp = now - Duration::from_secs(age_secs);
        for p in [&bin, &meta] {
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }
        dir
    };

    let t1 = seed_tpl("0000000000000001", 900);
    let t2 = seed_tpl("0000000000000002", 600);
    let t3 = seed_tpl("0000000000000003", 300);

    // `cache prune --max-templates 2` evicts the oldest template (`t1`) and keeps `t2`, `t3`.
    let out = h.ok(r, "cache prune --max-templates 2");
    assert!(out.contains("pruned 1 template"), "{out}");
    assert!(!t1.exists() && t2.exists() && t3.exists());

    // Automatic post-link pruning enforces `THINPACK_TEMPLATE_CACHE_MAX_ENTRIES` while keeping
    // the freshly linked template.
    let entry = r.join("app.js");
    put(&entry, "console.log('lru');\n");
    let env = Some(("THINPACK_TEMPLATE_CACHE_MAX_ENTRIES", OsStr::new("2")));
    assert_ok(&h.run_env(r, env, "pack app.js --full -o out-lru"));
    let remaining: Vec<_> = fs::read_dir(h.cache.join(format!("link-kits/{kit}")))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(remaining.len(), 2, "remaining={remaining:?}");
    assert!(!t2.exists() && t3.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn thinpack_run_supports_eval_print_stdin_and_typeless_esm() {
    use std::io::Write as _;
    use std::process::Stdio;

    let dir = TempDir::new("run-dx-eval-stdin-esm");
    let root = dir.path();
    let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

    // Locate sibling debug `thinpack-rt` so `thinpack run` uses the real runtime directly.
    let rt_dir = cli.parent().expect("cli parent");
    assert!(
        rt_dir.join("thinpack-rt").is_file(),
        "expected sibling thinpack-rt beside {}",
        cli.display()
    );

    let run_cli = |args: &[&str]| {
        let mut cmd = Command::new(cli);
        cmd.current_dir(root)
            .env("THINPACK_CACHE", root.join("cache"))
            .env("NO_COLOR", "1")
            .args(args);
        run_with_timeout(&mut cmd)
    };

    let eval_out = run_cli(&["run", "-e", "console.log(10 + 5)"]);
    assert!(eval_out.status.success(), "{eval_out:?}");
    assert_eq!(String::from_utf8_lossy(&eval_out.stdout), "15\n");

    let print_out = run_cli(&["run", "-p", "'thin' + 'pack'"]);
    assert!(print_out.status.success(), "{print_out:?}");
    assert_eq!(String::from_utf8_lossy(&print_out.stdout), "'thinpack'\n");

    let esm_eval = run_cli(&[
        "run",
        "--input-type=module",
        "-e",
        "import os from 'node:os'; console.log(typeof os.platform);",
    ]);
    assert!(esm_eval.status.success(), "{esm_eval:?}");
    assert_eq!(String::from_utf8_lossy(&esm_eval.stdout), "function\n");

    // Typeless ESM `.js` and `.ts` without `package.json`.
    let js_entry = root.join("app.js");
    let ts_entry = root.join("app.ts");
    put(
        &js_entry,
        "import os from 'node:os';\nconsole.log('esm-js:' + typeof os.platform);\n",
    );
    put(
        &ts_entry,
        "import os from 'node:os';\nconst k: string = typeof os.platform;\nconsole.log('esm-ts:' + k);\n",
    );
    let js_out = run_cli(&["run", js_entry.to_str().unwrap()]);
    assert!(js_out.status.success(), "{js_out:?}");
    assert_eq!(String::from_utf8_lossy(&js_out.stdout), "esm-js:function\n");

    let ts_out = run_cli(&["run", ts_entry.to_str().unwrap()]);
    assert!(ts_out.status.success(), "{ts_out:?}");
    assert_eq!(String::from_utf8_lossy(&ts_out.stdout), "esm-ts:function\n");

    // Piped stdin with `-`.
    let mut child = Command::new(cli)
        .current_dir(root)
        .env("THINPACK_CACHE", root.join("cache"))
        .env("NO_COLOR", "1")
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn thinpack run -");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"console.log('piped-run-ok');\n")
        .expect("write stdin");
    let piped = child.wait_with_output().expect("wait thinpack run -");
    assert!(piped.status.success(), "{piped:?}");
    assert_eq!(String::from_utf8_lossy(&piped.stdout), "piped-run-ok\n");
}
