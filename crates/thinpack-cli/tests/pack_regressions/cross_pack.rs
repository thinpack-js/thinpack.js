use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::process::Command;

use super::support::{
    TempDir, copy_cli, run_pack, run_with_timeout, write_fake_host_linker, write_fake_kit_manifest,
    write_fake_kit_manifest_with_linker,
};
#[cfg(target_os = "macos")]
use super::support::{
    all_capability_names, ambient_capabilities, fake_runtime, run_pack_raw, run_warm,
    write_fake_link_kit,
};
use object::{Object as _, ObjectSection as _, ObjectSegment as _};

#[test]
fn cross_pack_uses_an_explicit_target_kit_and_host_linker() {
    let directory = TempDir::new("cross-pack-explicit-kit");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("macos-kit");
    let target = cross_darwin_target();
    let alias = thinpack_link::Target::parse(target)
        .expect("supported Darwin target")
        .short_name();
    write_fake_kit_manifest(
        &kit,
        &"c".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
    );
    let output = root.join("packed-macos");
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            target,
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            output.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(
        result.status.success(),
        "cross pack failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.is_file(), "cross pack wrote no executable");
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n"
    );
    let pack = thinpack_pack::read_from_executable(&output)
        .expect("read injected Mach-O artifact")
        .expect("Mach-O artifact carries a payload");
    assert_eq!(pack.manifest.entry, "/__thinpack__/main.js");
    let bytes = fs::read(&output).expect("read Mach-O bytes");
    let macho = object::read::macho::MachOFile64::<object::LittleEndian>::parse(bytes.as_slice())
        .expect("parse injected Mach-O");
    assert!(
        macho
            .segments()
            .any(|seg| seg.name().ok().flatten() == Some(thinpack_pack::MACHO_INJECTED_SEGMENT)),
        "expected __THINPACK segment"
    );
    assert!(
        macho
            .sections()
            .any(|sec| sec.name().ok() == Some(thinpack_pack::MACHO_PAYLOAD_SECTION)),
        "expected __thinpack section"
    );

    // A second pack reuses the cached Darwin runtime template without invoking the linker again.
    let second = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            alias,
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            output.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(
        second.status.success(),
        "second Darwin cross pack failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n",
        "cached Darwin runtime template must not invoke the host linker again"
    );
}

#[test]
fn cross_pack_infers_the_target_from_an_explicit_kit() {
    let directory = TempDir::new("cross-pack-inferred-target");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("macos-kit");
    let target = cross_darwin_target();
    write_fake_kit_manifest(
        &kit,
        &"d".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
    );
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            "packed-macos",
        ],
    );
    assert!(
        result.status.success(),
        "cross pack failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n"
    );
    let pack = thinpack_pack::read_manifest_from_executable(&root.join("packed-macos"))
        .expect("read Mach-O manifest")
        .expect("Mach-O artifact carries a payload");
    assert_eq!(pack.entry, "/__thinpack__/main.js");
}

#[test]
fn cross_pack_caches_a_target_runtime_without_executing_it() {
    let directory = TempDir::new("cross-pack-cached-target");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("arm-kit");
    let kit_id = "2".repeat(64);
    let (target, architecture) = cross_elf_target();
    write_fake_kit_manifest(
        &kit,
        &kit_id,
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
    );
    let runtime = elf_object(architecture);
    fs::write(kit.join("runtime-template"), &runtime).expect("write synthetic runtime");
    let args = [
        "--target",
        target,
        "--link-kit",
        kit.to_str().expect("kit path is UTF-8"),
        "--output",
        "packed-arm",
    ];
    let result = run_pack(&cli, root, &entry, &args);
    assert!(
        result.status.success(),
        "cross pack failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = root.join("packed-arm");
    let manifest = thinpack_pack::read_manifest_from_executable(&output)
        .expect("read cross artifact")
        .expect("cross artifact carries a payload");
    assert_eq!(manifest.entry, "/__thinpack__/main.js");
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n"
    );
    let cache = root.join("cache");
    let [cached] = fs::read_dir(cache.join("link-kits").join(&kit_id))
        .expect("kit cache directory")
        .map(|entry| entry.expect("cache entry").path().join("thinpack-rt"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("one cached target runtime");
    assert!(cached.is_file(), "{}", cached.display());
    let metadata: serde_json::Value = serde_json::from_slice(
        &fs::read(cached.with_file_name("meta.json")).expect("read cache metadata"),
    )
    .expect("decode cache metadata");
    assert_eq!(metadata["target"], target);

    let second = run_pack(&cli, root, &entry, &args);
    assert!(
        second.status.success(),
        "cached cross pack failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n",
        "a cached cross runtime must not invoke the host linker again"
    );
}

#[test]
fn cross_pack_musl_kit_falls_back_to_host_lld() {
    let directory = TempDir::new("cross-pack-musl-fallback");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("musl-kit");
    let (target, architecture) = cross_musl_target();
    write_fake_kit_manifest_with_linker(
        &kit,
        &"3".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
        "gnu-ld",
    );
    fs::write(kit.join("runtime-template"), elf_object(architecture))
        .expect("write synthetic runtime");
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            target,
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            "packed-musl",
        ],
    );
    assert!(
        result.status.success(),
        "cross musl pack failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n"
    );
}

#[test]
fn cross_pack_finds_a_target_kit_in_link_kits() {
    let directory = TempDir::new("cross-pack-sibling-kits");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let target = cross_darwin_target();
    let kit = root.join("link-kits").join(target);
    write_fake_kit_manifest(
        &kit,
        &"e".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
    );
    let result = run_pack(
        &cli,
        root,
        &entry,
        &["--target", target, "--output", "packed-macos"],
    );
    assert!(
        result.status.success(),
        "cross pack failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(kit.join("link.log")).expect("linker log"),
        "bare\n"
    );
    let pack = thinpack_pack::read_manifest_from_executable(&root.join("packed-macos"))
        .expect("read Mach-O manifest")
        .expect("Mach-O artifact carries a payload");
    assert_eq!(pack.entry, "/__thinpack__/main.js");
}

#[test]
fn cross_pack_rejects_malformed_macho_output() {
    let directory = TempDir::new("cross-pack-malformed-macho");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("macos-kit");
    let target = cross_darwin_target();
    write_fake_kit_manifest(
        &kit,
        &"7".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        target,
    );
    fs::write(kit.join("runtime-template"), b"not-a-macho-image")
        .expect("corrupt synthetic Mach-O runtime");
    let output = root.join("packed-macos");
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            target,
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
            "--output",
            output.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("cannot parse linked binary"), "{stderr}");
    assert!(!output.exists(), "wrote an unvalidated cross artifact");
}

#[test]
fn cross_pack_rejects_a_kit_for_another_target() {
    let directory = TempDir::new("cross-pack-target-mismatch");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);
    let kit = root.join("macos-kit");
    write_fake_kit_manifest(
        &kit,
        &"f".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        "aarch64-apple-darwin",
    );
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            "x86_64-unknown-linux-gnu",
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
        ],
    );
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("unsupported link kit target"), "{stderr}");
    assert!(!kit.join("link.log").exists(), "linked with mismatched kit");
}

#[test]
fn cross_pack_explains_a_missing_host_linker() {
    let directory = TempDir::new("cross-pack-missing-host-linker");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let kit = root.join("macos-kit");
    write_fake_kit_manifest(
        &kit,
        &"1".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        "aarch64-apple-darwin",
    );
    let result = run_pack(
        &cli,
        root,
        &entry,
        &[
            "--target",
            "aarch64-apple-darwin",
            "--link-kit",
            kit.to_str().expect("kit path is UTF-8"),
        ],
    );
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("cannot open host linker tool"), "{stderr}");
}

#[test]
fn cross_pack_explains_how_to_obtain_a_missing_target_kit() {
    let directory = TempDir::new("cross-pack-missing-target-kit");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let target = cross_darwin_target();
    let short = thinpack_link::Target::parse(target)
        .expect("parse target")
        .short_name();

    let result = run_pack(&cli, root, &entry, &["--target", short, "--offline"]);
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains(&format!("link kit for {target}")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("thinpack target add {short}")),
        "{stderr}"
    );
    assert!(stderr.contains("--link-kit <dir>"), "{stderr}");
    assert!(
        stderr.contains(thinpack_link::LINK_KIT_DOCS_URL),
        "{stderr}"
    );
    assert!(
        !stderr.contains("Install the matching Thinpack distribution."),
        "{stderr}"
    );

    let win_result = run_pack(
        &cli,
        root,
        &entry,
        &["--target", "windows-x64", "--offline"],
    );
    assert!(!win_result.status.success());
    let win_stderr = String::from_utf8_lossy(&win_result.stderr);
    assert!(
        win_stderr.contains("x86_64-pc-windows-gnullvm")
            && win_stderr.contains("thinpack target add windows-x64")
            && win_stderr.contains(thinpack_link::LINK_KIT_DOCS_URL),
        "{win_stderr}"
    );
}

fn write_standalone_kit_mirror(
    root: &Path,
    target: thinpack_link::Target,
    version: &str,
) -> String {
    use std::fmt::Write as _;

    use flate2::Compression as GzCompression;
    use flate2::write::GzEncoder;
    use sha2::{Digest as _, Sha256};

    let sha256_hex = |bytes: &[u8]| {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    };

    let mirror = root.join("mirror");
    fs::create_dir_all(&mirror).expect("create mirror dir");
    let kit_src = root.join("kit-build");
    write_fake_kit_manifest(
        &kit_src,
        &"0".repeat(64),
        version,
        "quickjs",
        true,
        target.triple,
    );
    let mut checksums = String::new();
    for rel in ["link.args", "runtime-template"] {
        let hash = sha256_hex(&fs::read(kit_src.join(rel)).expect("read kit file"));
        let _ = writeln!(checksums, "{hash}  {rel}");
    }
    let kit_id = sha256_hex(checksums.as_bytes());
    let mut manifest_json: serde_json::Value =
        serde_json::from_slice(&fs::read(kit_src.join("kit.json")).expect("read kit.json"))
            .expect("parse kit.json");
    manifest_json["id"] = serde_json::Value::String(kit_id);
    fs::write(
        kit_src.join("kit.json"),
        serde_json::to_vec_pretty(&manifest_json).expect("serialize kit.json"),
    )
    .expect("rewrite kit.json");
    fs::write(kit_src.join("SHA256SUMS"), &checksums).expect("write kit SHA256SUMS");

    let archive_name = thinpack_link::kit_fetch::kit_archive_name(version, target);
    let archive_path = mirror.join(&archive_name);
    {
        let file = fs::File::create(&archive_path).expect("create archive");
        let encoder = GzEncoder::new(file, GzCompression::fast());
        let mut tar = tar::Builder::new(encoder);
        for rel in ["kit.json", "SHA256SUMS", "link.args", "runtime-template"] {
            tar.append_path_with_name(kit_src.join(rel), format!("link-kit/{rel}"))
                .expect("append kit entry");
        }
        let encoder = tar.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip");
    }
    let archive_sha = sha256_hex(&fs::read(&archive_path).expect("read archive"));
    fs::write(
        mirror.join("SHA256SUMS"),
        format!("{archive_sha}  {archive_name}\n"),
    )
    .expect("write mirror SHA256SUMS");
    format!("file://{}", mirror.display())
}

#[test]
fn target_subcommands_manage_cached_kits_and_pack_auto_downloads_from_mirror() {
    let directory = TempDir::new("target-subcommands-mirror");
    let cli = copy_cli(&directory);
    let root = directory.path();
    let cache = root.join("cache");
    let entry = root.join("main.js");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    write_fake_host_linker(root);

    let target_triple = cross_darwin_target();
    let target = thinpack_link::Target::parse(target_triple).expect("parse darwin target");
    let short = target.short_name();
    let version = env!("CARGO_PKG_VERSION");
    let base_url = write_standalone_kit_mirror(root, target, version);

    let run_cli = |args: &[&str]| {
        let mut command = Command::new(&cli);
        command
            .current_dir(root)
            .env("THINPACK_CACHE", &cache)
            .env("THINPACK_BASE_URL", &base_url)
            .args(args);
        run_with_timeout(&mut command)
    };

    let listed = run_cli(&["target", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let list_stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_stdout.contains(target_triple)
            && list_stdout.contains(short)
            && list_stdout.contains("not installed"),
        "{list_stdout}"
    );

    let added = run_cli(&["target", "add", short]);
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    assert!(
        String::from_utf8_lossy(&added.stdout).contains(&format!("installed {target_triple}")),
        "{}",
        String::from_utf8_lossy(&added.stdout)
    );

    let listed_cached = run_cli(&["target", "list"]);
    assert!(listed_cached.status.success());
    assert!(
        String::from_utf8_lossy(&listed_cached.stdout).contains("installed (cached)"),
        "{}",
        String::from_utf8_lossy(&listed_cached.stdout)
    );

    let removed = run_cli(&["target", "remove", short]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&removed.stdout).contains(&format!("removed {target_triple}")),
        "{}",
        String::from_utf8_lossy(&removed.stdout)
    );

    let output = root.join("auto-fetched-darwin");
    let packed = run_cli(&[
        "pack",
        entry.to_str().expect("entry UTF-8"),
        "--target",
        short,
        "-o",
        output.to_str().expect("output UTF-8"),
    ]);
    assert!(
        packed.status.success(),
        "auto-download cross pack failed:\n{}",
        String::from_utf8_lossy(&packed.stderr)
    );
    let pack = thinpack_pack::read_manifest_from_executable(&output)
        .expect("read auto-fetched Mach-O manifest")
        .expect("auto-fetched Mach-O carries payload");
    assert_eq!(pack.entry, "/__thinpack__/main.js");
}

#[cfg(target_os = "macos")]
#[test]
fn quickjs_darwin_distribution_pack_caches_runtime_and_reuses_it() {
    let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-pack");
    assert_eq!(
        fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log"),
        "bare\n",
        "cold QuickJS pack on Darwin should link and cache the bare runtime template once"
    );
    assert!(
        fixture.link_cache().join("thinpack-rt").is_file(),
        "cold distribution pack did not cache the Darwin runtime template"
    );

    let artifact_pack = thinpack_pack::read_from_executable(&fixture.output)
        .expect("read packed Darwin artifact")
        .expect("artifact carries a payload");
    assert_eq!(artifact_pack.manifest.entry, "/__thinpack__/main.cjs");
    assert_eq!(
        artifact_pack.manifest.template.capabilities_hash,
        fixture.capabilities_hash
    );
    assert_eq!(
        artifact_pack.manifest.template.backend,
        thinpack_pack::Backend::QuickJs
    );

    let second_output = fixture.output.with_file_name("packed-app-second");
    let second = run_pack_raw(
        &fixture.cli,
        fixture.directory.path(),
        &fixture.directory.path().join("main.cjs"),
        &[
            "--output",
            second_output.to_str().expect("output path is UTF-8"),
        ],
    );
    assert!(
        second.status.success(),
        "second Darwin pack failed:\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log after warm pack"),
        "bare\n",
        "warm Darwin pack must reuse the cached runtime template without relinking"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn quickjs_darwin_distribution_warm_cache_reuses_cached_runtime() {
    let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-warm-cache");
    fixture.assert_warm_cache();
    assert_eq!(
        fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log after warm"),
        "bare\n",
        "warm-cache should reuse the runtime already cached during pack"
    );
    assert!(
        fixture.link_cache().join("thinpack-rt").is_file(),
        "pack did not store the standalone runtime"
    );
    fs::remove_dir_all(&fixture.kit).expect("remove distribution kit after warming");
    fixture.assert_warm_cache();
}

#[cfg(target_os = "macos")]
#[test]
fn invalid_darwin_kit_does_not_invoke_its_linker() {
    let directory = TempDir::new("darwin-invalid-kit");
    let entry = directory.path().join("main.cjs");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let kit = directory.path().join("link-kit");
    let capabilities: Vec<String> = all_capability_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    write_fake_kit_manifest(
        &kit,
        &"e".repeat(64),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        true,
        "unsupported-darwin-target",
    );
    fake_runtime(
        &kit.join("runtime-template"),
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
        0,
        thinpack_pack::TEMPLATE_API,
    );
    write_fake_host_linker(directory.path());
    let result = run_pack(
        std::path::Path::new(env!("CARGO_BIN_EXE_thinpack")),
        directory.path(),
        &entry,
        &[],
    );
    assert!(
        !result.status.success(),
        "accepted an invalid link-kit target"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("unsupported link kit target"),
        "unexpected invalid-kit error: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !kit.join("link.log").exists(),
        "invalid kit invoked its linker"
    );
}

fn elf_object(architecture: object::Architecture) -> Vec<u8> {
    use object::write::{Object, StandardSection};
    use object::{BinaryFormat, Endianness};

    let mut object = Object::new(BinaryFormat::Elf, architecture, Endianness::Little);
    let text = object.section_id(StandardSection::Text);
    object.append_section_data(text, &[0xc3], 1);
    object.write().expect("write synthetic ELF")
}

fn cross_elf_target() -> (&'static str, object::Architecture) {
    if thinpack_link::Target::current().map(|target| target.triple)
        == Some("aarch64-unknown-linux-gnu")
    {
        ("x86_64-unknown-linux-gnu", object::Architecture::X86_64)
    } else {
        ("aarch64-unknown-linux-gnu", object::Architecture::Aarch64)
    }
}

fn cross_musl_target() -> (&'static str, object::Architecture) {
    if thinpack_link::Target::current().map(|target| target.triple)
        == Some("x86_64-unknown-linux-musl")
    {
        ("aarch64-unknown-linux-musl", object::Architecture::Aarch64)
    } else {
        ("x86_64-unknown-linux-musl", object::Architecture::X86_64)
    }
}

fn cross_darwin_target() -> &'static str {
    if thinpack_link::Target::current().map(|target| target.triple) == Some("aarch64-apple-darwin")
    {
        "x86_64-apple-darwin"
    } else {
        "aarch64-apple-darwin"
    }
}

#[cfg(target_os = "macos")]
struct DarwinPackFixture {
    directory: TempDir,
    cli: PathBuf,
    kit: PathBuf,
    output: PathBuf,
    cache: PathBuf,
    kit_id: String,
    capabilities_hash: u64,
}

#[cfg(target_os = "macos")]
impl DarwinPackFixture {
    fn link_cache(&self) -> PathBuf {
        self.cache
            .join("link-kits")
            .join(&self.kit_id)
            .join(format!("{:016x}", self.capabilities_hash))
    }

    fn assert_warm_cache(&self) {
        let packed = self.output.with_file_name("warm-app");
        fs::copy(&self.output, &packed).expect("copy trailer-bearing artifact fixture");

        let warm_log = self.directory.path().join("warm-cache.log");
        let packed_arg = packed.to_str().expect("packed path is UTF-8");
        let warm = run_warm(
            &self.cli,
            self.directory.path(),
            &self.cache,
            &warm_log,
            &[packed_arg],
        );
        assert!(
            warm.status.success(),
            "warm-cache failed:\n{}",
            String::from_utf8_lossy(&warm.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&warm.stdout), "warmed 0 modules\n");
        assert_eq!(
            fs::read_to_string(warm_log).expect("read warm-cache runtime log"),
            format!("--warm-cache\n{packed_arg}\n")
        );
    }
}

#[cfg(target_os = "macos")]
fn quickjs_darwin_pack_fixture(name: &str) -> DarwinPackFixture {
    let directory = TempDir::new(name);
    let cli = copy_cli(&directory);
    let root = directory.path();
    let entry = root.join("main.cjs");
    let output = root.join("packed-app");
    fs::write(&entry, "module.exports = 1;\n").expect("write entry");
    let capabilities = ambient_capabilities();
    let capabilities_hash = thinpack_caps::capabilities_hash(&capabilities);
    let kit_id = "d".repeat(64);
    let kit = root.join("link-kit");
    write_fake_link_kit(
        &kit,
        &kit_id,
        env!("CARGO_PKG_VERSION"),
        "quickjs",
        &capabilities,
        true,
    );

    let output_arg = output.to_str().expect("output path is UTF-8");
    let result = run_pack_raw(&cli, root, &entry, &["--output", output_arg]);
    assert!(
        result.status.success(),
        "pack failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let cache = root.join("cache");
    DarwinPackFixture {
        directory,
        cli,
        kit,
        output,
        cache,
        kit_id,
        capabilities_hash,
    }
}
