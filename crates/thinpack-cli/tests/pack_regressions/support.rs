use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_START: Duration = Duration::from_millis(1);
const POLL_LIMIT: Duration = Duration::from_millis(25);

// A concurrent fork can keep a fixture executable's writer open until exec,
// causing ETXTBSY when another test tries to run that executable.
static EXECUTABLE_FIXTURES: Mutex<()> = Mutex::new(());

pub(super) fn fake_link_kit(path: &Path, version: &str) {
    let capabilities = all_capability_names();
    fake_link_kit_with(path, version, "quickjs", &capabilities, true);
}

pub(super) fn fake_link_kit_with(
    path: &Path,
    version: &str,
    backend: &str,
    capabilities: &[&str],
    template_api: bool,
) {
    let id = "a".repeat(64);
    write_fake_link_kit(path, &id, version, backend, capabilities, template_api);
}

pub(super) fn write_fake_link_kit(
    path: &Path,
    id: &str,
    version: &str,
    backend: &str,
    capabilities: &[&str],
    template_api: bool,
) {
    write_fake_kit_manifest(path, id, version, backend, template_api, current_target());
    let mut modules = capabilities
        .iter()
        .map(|module| (*module).to_owned())
        .collect::<Vec<_>>();
    modules.sort_unstable_by_key(|name| {
        thinpack_caps::module(name)
            .expect("fake runtime module exists in the capability table")
            .registration_order
    });
    let names = modules.iter().map(String::as_str).collect::<Vec<_>>();
    let hash = thinpack_caps::capabilities_hash(&names);
    let api = if template_api {
        thinpack_pack::TEMPLATE_API
    } else {
        "legacy"
    };
    fake_runtime(
        &path.join("runtime-template"),
        version,
        backend,
        &modules,
        hash,
        api,
    );
    write_fake_host_linker(path.parent().expect("kit has a parent directory"));
}

pub(super) fn write_fake_kit_manifest(
    path: &Path,
    id: &str,
    version: &str,
    backend: &str,
    template_api: bool,
    target: &str,
) {
    write_fake_kit_manifest_with_linker(path, id, version, backend, template_api, target, "lld");
}

pub(super) fn write_fake_kit_manifest_with_linker(
    path: &Path,
    id: &str,
    version: &str,
    backend: &str,
    template_api: bool,
    target: &str,
    linker: &str,
) {
    fs::create_dir_all(path).expect("create fake link kit directory");
    fs::write(path.join("link.args"), "").expect("write fake link arguments");
    let manifest_modules = all_capability_names()
        .iter()
        .map(|module| format!("\"{module}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let api = if template_api {
        thinpack_pack::TEMPLATE_API
    } else {
        "legacy"
    };
    let abi = abi_for(target);
    let manifest = format!(
        "{{\n  \"format\": 3,\n  \"target\": \"{target}\",\n  \"abi\": \"{abi}\",\n  \"backend\": \"{backend}\",\n  \"version\": \"{version}\",\n  \"template_api\": \"{api}\",\n  \"id\": \"{id}\",\n  \"modules\": [{manifest_modules}],\n  \"linker\": \"{linker}\"\n}}\n"
    );
    fs::write(path.join("kit.json"), manifest).expect("write fake kit manifest");
    if let Some(macho) = synthetic_macho_runtime(target) {
        fs::write(path.join("runtime-template"), macho).expect("write synthetic Mach-O runtime");
    }
}

pub(super) fn write_fake_host_linker(cli_directory: &Path) {
    let host = cli_directory.join("host");
    fs::create_dir_all(host.join("bin")).expect("create fake host linker directory");
    write_executable_fixture(&host.join("bin/lld"), &fake_linker_script());
}

pub(super) fn fake_runtime(
    path: &Path,
    version: &str,
    backend: &str,
    capabilities: &[String],
    capabilities_hash: u64,
    template_api: &str,
) {
    let mut module_output = String::new();
    for module in capabilities {
        writeln!(module_output, "    printf 'module {module}\\n'")
            .expect("writing to a String cannot fail");
    }
    fs::create_dir_all(path.parent().expect("runtime fixture directory"))
        .expect("create runtime fixture directory");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --template-info)\n    printf 'version {version}\\nbackend {backend}\\ntemplate-api {template_api}\\ncapabilities-hash 0x{capabilities_hash:016x}\\n'\n    ;;\n  --capabilities)\n{module_output}    ;;\n  --warm-cache)\n    if [ -z \"$THINPACK_TEST_WARM_LOG\" ]; then exit 2; fi\n    printf '%s\\n' \"$@\" > \"$THINPACK_TEST_WARM_LOG\"\n    printf 'warmed 0 modules\\n'\n    ;;\n  *)\n    if [ -n \"$THINPACK_TEST_RUNTIME_LOG\" ]; then printf '%s\\n' \"$@\" >> \"$THINPACK_TEST_RUNTIME_LOG\"; fi\n    exit 0\n    ;;\nesac\n"
    );
    write_executable_fixture(path, &script);
}

fn fake_linker_script() -> String {
    let [b0, b1, b2, b3] = thinpack_pack::FORMAT_VERSION.to_le_bytes();
    let format_version_octal = format!("\\{b0:03o}\\{b1:03o}\\{b2:03o}\\{b3:03o}");
    let (init_extra, sectcreate_case, extra_cases, payload_body) = if cfg!(target_os = "macos") {
        // This trailer lets projection tests inspect the payload; distribution
        // acceptance still checks the real Mach-O section payload.
        (
            "codesign=false\n",
            "      [ \"$2\" = \"__DATA_CONST\" ] && [ \"$3\" = \"__thinpack\" ] || exit 3\n      payload=$4\n      shift 4",
            "    -adhoc_codesign)\n      codesign=true\n      shift\n      ;;\n",
            format!(
                r#"  [ "$codesign" = true ] || exit 4
  printf 'payload\n' >> "$kit/link.log"
  /bin/cat "$payload" > "$kit/observed-payload"
  payload_size=$(/usr/bin/wc -c < "$payload")
  {{
    if [ -f "$kit/macho-header" ]; then
      /bin/cat "$kit/macho-header"
    else
      printf 'fake Mach-O image'
    fi
    /bin/cat "$payload"
    printf '%b' "$(printf '\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o\\%03o' \
      "$((payload_size & 255))" "$(((payload_size >> 8) & 255))" \
      "$(((payload_size >> 16) & 255))" "$(((payload_size >> 24) & 255))" \
      "$(((payload_size >> 32) & 255))" "$(((payload_size >> 40) & 255))" \
      "$(((payload_size >> 48) & 255))" "$(((payload_size >> 56) & 255))")"
    printf 'THINPACK'
    printf '{format_version_octal}\000\000\000\000'
  }} > "$output""#
            ),
        )
    } else {
        (
            "",
            "      payload=$4\n      shift 4",
            "",
            r#"  printf 'payload\n' >> "$kit/link.log"
  if [ -f "$kit/macho-header" ]; then
    /bin/cat "$kit/macho-header" > "$output"
  else
    /bin/cat "$payload" > "$output"
  fi"#
            .to_owned(),
        )
    };
    format!(
        r#"#!/bin/sh
set -eu
kit=$PWD
payload=
output=
{init_extra}while [ "$#" -gt 0 ]; do
  case "$1" in
    -sectcreate)
{sectcreate_case}
      ;;
{extra_cases}    -o)
      output=$2
      shift 2
      ;;
    *) shift ;;
  esac
done
[ -n "$output" ] || exit 4
if [ -n "$payload" ]; then
{payload_body}
else
  printf 'bare\n' >> "$kit/link.log"
  /bin/cp "$kit/runtime-template" "$output"
  /bin/chmod 755 "$output"
fi
"#
    )
}

fn push_macho_name(out: &mut Vec<u8>, name: &str) {
    let mut buf = [0u8; 16];
    buf[..name.len()].copy_from_slice(name.as_bytes());
    out.extend_from_slice(&buf);
}

fn macho_section_bytes(
    sectname: &str,
    segname: &str,
    addr: u64,
    size: u64,
    offset: u32,
) -> Vec<u8> {
    let mut sect = Vec::with_capacity(80);
    push_macho_name(&mut sect, sectname);
    push_macho_name(&mut sect, segname);
    sect.extend_from_slice(&addr.to_le_bytes());
    sect.extend_from_slice(&size.to_le_bytes());
    sect.extend_from_slice(&offset.to_le_bytes());
    sect.extend_from_slice(&2u32.to_le_bytes()); // align
    sect.extend_from_slice(&[0u8; 24]); // reloff, nreloc, flags, reserved1..3
    sect
}

fn macho_segment_cmd(
    segname: &str,
    vmaddr: u64,
    vmsize: u64,
    fileoff: u64,
    filesize: u64,
    prot: u32,
    sections: &[Vec<u8>],
) -> Vec<u8> {
    let cmdsize = 72 + sections.len() * 80;
    let mut cmd = Vec::with_capacity(cmdsize);
    cmd.extend_from_slice(&object::macho::LC_SEGMENT_64.0.to_le_bytes());
    cmd.extend_from_slice(&u32::try_from(cmdsize).unwrap().to_le_bytes());
    push_macho_name(&mut cmd, segname);
    cmd.extend_from_slice(&vmaddr.to_le_bytes());
    cmd.extend_from_slice(&vmsize.to_le_bytes());
    cmd.extend_from_slice(&fileoff.to_le_bytes());
    cmd.extend_from_slice(&filesize.to_le_bytes());
    cmd.extend_from_slice(&prot.to_le_bytes()); // maxprot
    cmd.extend_from_slice(&prot.to_le_bytes()); // initprot
    cmd.extend_from_slice(&u32::try_from(sections.len()).unwrap().to_le_bytes());
    cmd.extend_from_slice(&0u32.to_le_bytes()); // flags
    for sect in sections {
        cmd.extend_from_slice(sect);
    }
    cmd
}

fn synthetic_macho_runtime(target: &str) -> Option<Vec<u8>> {
    use object::macho;

    let (cputype, cpusubtype, page_size): (u32, u32, u64) = match target {
        "x86_64-apple-darwin" => (
            macho::CPU_TYPE_X86_64.0,
            macho::CPU_SUBTYPE_X86_64_ALL.0,
            0x1000,
        ),
        "aarch64-apple-darwin" => (
            macho::CPU_TYPE_ARM64.0,
            macho::CPU_SUBTYPE_ARM64_ALL.0,
            0x4000,
        ),
        _ => return None,
    };

    let text_vmaddr: u64 = 0x0001_0000_0000;
    let text_sect_off = u32::try_from(page_size / 2).unwrap();
    let text_sect = macho_section_bytes(
        "__text",
        "__TEXT",
        text_vmaddr + u64::from(text_sect_off),
        16,
        text_sect_off,
    );
    let data_const_vmaddr = text_vmaddr + page_size;
    let data_const_sect = macho_section_bytes(
        "__const",
        "__DATA_CONST",
        data_const_vmaddr,
        16,
        u32::try_from(page_size).unwrap(),
    );
    let linkedit_vmaddr = data_const_vmaddr + page_size;
    let linkedit_fileoff = 2 * page_size;
    let linkedit_filesize: u64 = 32;

    let cmds = [
        macho_segment_cmd(
            "__TEXT",
            text_vmaddr,
            page_size,
            0,
            page_size,
            5,
            &[text_sect],
        ),
        macho_segment_cmd(
            "__DATA_CONST",
            data_const_vmaddr,
            page_size,
            page_size,
            page_size,
            3,
            &[data_const_sect],
        ),
        macho_segment_cmd(
            "__LINKEDIT",
            linkedit_vmaddr,
            page_size,
            linkedit_fileoff,
            linkedit_filesize,
            1,
            &[],
        ),
    ];
    let sizeofcmds: usize = cmds.iter().map(Vec::len).sum();
    let total_len = usize::try_from(linkedit_fileoff + linkedit_filesize).unwrap();
    let mut image = vec![0u8; total_len];
    image[0..4].copy_from_slice(&macho::MH_MAGIC_64.to_le_bytes());
    image[4..8].copy_from_slice(&cputype.to_le_bytes());
    image[8..12].copy_from_slice(&cpusubtype.to_le_bytes());
    image[12..16].copy_from_slice(&macho::MH_EXECUTE.0.to_le_bytes());
    image[16..20].copy_from_slice(&u32::try_from(cmds.len()).unwrap().to_le_bytes());
    image[20..24].copy_from_slice(&u32::try_from(sizeofcmds).unwrap().to_le_bytes());
    let mut cursor = 32usize;
    for cmd in &cmds {
        image[cursor..cursor + cmd.len()].copy_from_slice(cmd);
        cursor += cmd.len();
    }
    Some(image)
}

fn current_target() -> &'static str {
    thinpack_link::Target::current()
        .expect("link-kit test target is supported")
        .triple
}

fn abi_for(target: &str) -> &'static str {
    match thinpack_link::Target::parse(target).map(|target| target.platform) {
        Some(thinpack_link::Platform::Musl) => "musl-static",
        Some(thinpack_link::Platform::Darwin) => "darwin",
        Some(thinpack_link::Platform::GnuPe) => "gnu-pe-ucrt",
        _ => "glibc-2.17",
    }
}

pub(super) fn write_executable_fixture(path: &Path, contents: &str) {
    let _guard = EXECUTABLE_FIXTURES
        .lock()
        .expect("lock executable fixtures");
    fs::write(path, contents).expect("write executable fixture");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("make fixture executable");
}

pub(super) fn all_capability_names() -> Vec<&'static str> {
    thinpack_caps::MODULES
        .iter()
        .map(|module| module.name)
        .collect()
}

pub(super) fn ambient_capabilities() -> Vec<&'static str> {
    let roots = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect::<Vec<_>>();
    let mut modules =
        thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
    modules.sort_unstable_by_key(|module| module.registration_order);
    modules.into_iter().map(|module| module.name).collect()
}

pub(super) fn run_pack(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) -> Output {
    let cli = stage_cli(cli, directory);
    preseed_selected_runtime(&cli, directory, entry, args);
    run_pack_raw(&cli, directory, entry, args)
}

pub(super) fn run_pack_raw(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(cli);
    command
        .current_dir(directory)
        .env("THINPACK_CACHE", directory.join("cache"))
        .args(["pack"])
        .arg(entry)
        .args(args);
    let output = run_with_timeout(&mut command);
    if output.status.success() {
        remember_capabilities(cli, directory, entry, args, &output.stdout);
    }
    output
}

pub(super) fn preseed_selected_runtime(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) {
    let Some(invocation) = analysis_invocation(args) else {
        return;
    };
    // `--list-capabilities` exits before runtime selection, so it never
    // reads the seeded runtime.
    if invocation.lists_capabilities {
        return;
    }

    let kit = cli.with_file_name("link-kit");
    let Ok(manifest_bytes) = fs::read(kit.join("kit.json")) else {
        return;
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&manifest_bytes) else {
        return;
    };
    let Some(id) = manifest.get("id").and_then(serde_json::Value::as_str) else {
        return;
    };
    let Some(version) = manifest.get("version").and_then(serde_json::Value::as_str) else {
        return;
    };
    let Some(backend) = manifest.get("backend").and_then(serde_json::Value::as_str) else {
        return;
    };
    let Some(template_api) = manifest
        .get("template_api")
        .and_then(serde_json::Value::as_str)
    else {
        return;
    };

    let key = preseed_key(cli, directory, entry, &invocation);
    let cached = key.as_ref().and_then(|key| {
        PRESEED_CACHE
            .lock()
            .expect("preseed cache lock")
            .get(key)
            .cloned()
    });
    let capabilities = if let Some(capabilities) = cached {
        capabilities
    } else {
        let mut listing_args = args.to_vec();
        listing_args.push("--list-capabilities");
        let listed = run_pack_raw(cli, directory, entry, &listing_args);
        if !listed.status.success() {
            return;
        }
        let capabilities = listed_capabilities(&listed.stdout);
        if let Some(key) = key {
            PRESEED_CACHE
                .lock()
                .expect("preseed cache lock")
                .insert(key, capabilities.clone());
        }
        capabilities
    };
    let names: Vec<_> = capabilities.iter().map(String::as_str).collect();
    let hash = thinpack_caps::capabilities_hash(&names);
    let runtime = directory
        .join("cache")
        .join("link-kits")
        .join(id)
        .join(format!("{hash:016x}"))
        .join("thinpack-rt");
    fake_runtime(
        &runtime,
        version,
        backend,
        &capabilities,
        hash,
        template_api,
    );
}

// `--list-capabilities` analyzes the fixture's source graph, so cache the
// result per fixture and capability-affecting invocation. Each test owns a
// unique temporary directory; the project content fingerprint also prevents
// reuse after a test edits its sources between commands.
static PRESEED_CACHE: LazyLock<Mutex<HashMap<PreseedKey, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, PartialEq, Eq, Hash)]
struct PreseedKey {
    cli: PathBuf,
    directory: PathBuf,
    entry: PathBuf,
    arguments: Vec<String>,
    project: u64,
}

struct AnalysisInvocation {
    arguments: Vec<String>,
    output: Option<PathBuf>,
    lists_capabilities: bool,
}

fn analysis_invocation(args: &[&str]) -> Option<AnalysisInvocation> {
    let mut arguments = Vec::new();
    let mut output = None;
    let mut lists_capabilities = false;
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--list-capabilities" => lists_capabilities = true,
            "--no-bytecode-cache" | "--no-config" | "--offline" => {}
            "-o" | "--output" => output = Some(PathBuf::from(args.next()?)),
            "--compression" => {
                let value = *args.next()?;
                if !matches!(value, "fast" | "balanced" | "max") {
                    return None;
                }
            }
            "--asset" | "--with" | "--without" | "--allow-missing" | "--conditions"
            | "--include" | "--backend" | "--root" | "--target" | "--link-kit" | "--config" => {
                arguments.push(arg.to_owned());
                arguments.push((*args.next()?).to_owned());
            }
            "-h" | "--help" => return None,
            other => arguments.push(other.to_owned()),
        }
    }
    Some(AnalysisInvocation {
        arguments,
        output,
        lists_capabilities,
    })
}

pub(super) fn listed_capabilities(output: &[u8]) -> Vec<String> {
    let mut capabilities: Vec<_> = String::from_utf8_lossy(output)
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .map(|name| {
            thinpack_caps::module(name)
                .unwrap_or_else(|| panic!("unknown capability listed: {name}"))
                .name
                .to_owned()
        })
        .collect();
    capabilities.sort_unstable_by_key(|name| {
        thinpack_caps::module(name)
            .expect("listed module exists in the capability table")
            .registration_order
    });
    capabilities
}

fn remember_capabilities(cli: &Path, directory: &Path, entry: &Path, args: &[&str], stdout: &[u8]) {
    if !args.contains(&"--list-capabilities") {
        return;
    }
    let Some(invocation) = analysis_invocation(args) else {
        return;
    };
    if !invocation.lists_capabilities {
        return;
    }
    let Some(key) = preseed_key(cli, directory, entry, &invocation) else {
        return;
    };
    PRESEED_CACHE
        .lock()
        .expect("preseed cache lock")
        .insert(key, listed_capabilities(stdout));
}

fn preseed_key(
    cli: &Path,
    directory: &Path,
    entry: &Path,
    invocation: &AnalysisInvocation,
) -> Option<PreseedKey> {
    let skipped = skipped_fixture_paths(cli, directory, entry, invocation);
    let project = project_fingerprint(directory, &skipped)?;
    Some(PreseedKey {
        cli: cli.to_owned(),
        directory: directory.to_owned(),
        entry: entry.to_owned(),
        arguments: invocation.arguments.clone(),
        project,
    })
}

fn skipped_fixture_paths(
    cli: &Path,
    directory: &Path,
    entry: &Path,
    invocation: &AnalysisInvocation,
) -> Vec<PathBuf> {
    let mut skipped = vec![
        cli.to_owned(),
        directory.join("cache"),
        directory.join("link-kit"),
    ];
    let output = invocation.output.clone().unwrap_or_else(|| {
        let name = entry.file_stem().map_or_else(
            || "app".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        PathBuf::from(name)
    });
    skipped.push(if output.is_absolute() {
        output
    } else {
        directory.join(output)
    });
    skipped
}

fn project_fingerprint(directory: &Path, skipped: &[PathBuf]) -> Option<u64> {
    fn visit(
        root: &Path,
        directory: &Path,
        skipped: &[PathBuf],
        hasher: &mut DefaultHasher,
    ) -> Option<()> {
        let mut entries: Vec<_> = fs::read_dir(directory)
            .ok()?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            if skipped
                .iter()
                .any(|skipped| path == *skipped || path.starts_with(skipped))
            {
                continue;
            }
            path.strip_prefix(root).ok()?.hash(hasher);
            let metadata = fs::symlink_metadata(&path).ok()?;
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                fs::read_link(&path).ok()?.hash(hasher);
            } else if file_type.is_dir() {
                visit(root, &path, skipped, hasher)?;
            } else if file_type.is_file() {
                fs::read(&path).ok()?.hash(hasher);
            } else {
                metadata.len().hash(hasher);
            }
        }
        Some(())
    }

    let mut hasher = DefaultHasher::new();
    visit(directory, directory, skipped, &mut hasher)?;
    Some(hasher.finish())
}

pub(super) fn run_warm(
    cli: &Path,
    directory: &Path,
    cache: &Path,
    log: &Path,
    args: &[&str],
) -> Output {
    let mut command = Command::new(cli);
    command
        .current_dir(directory)
        .env("THINPACK_CACHE", cache)
        .env("THINPACK_TEST_WARM_LOG", log)
        .arg("warm-cache")
        .args(args);
    run_with_timeout(&mut command)
}

pub(super) fn copy_cli(directory: &TempDir) -> PathBuf {
    let source = Path::new(env!("CARGO_BIN_EXE_thinpack"));
    stage_cli(source, directory.path())
}

fn stage_cli(source: &Path, directory: &Path) -> PathBuf {
    let destination = directory.join("thinpack");
    if source == destination || destination.exists() {
        return destination;
    }
    let _guard = EXECUTABLE_FIXTURES
        .lock()
        .expect("lock executable fixtures");
    if fs::hard_link(source, &destination).is_err() {
        fs::copy(source, &destination).expect("stage thinpack CLI into isolated directory");
        fs::set_permissions(
            &destination,
            fs::metadata(source).expect("CLI metadata").permissions(),
        )
        .expect("preserve CLI executable permissions");
    }
    destination
}

pub(super) fn run_with_timeout(command: &mut Command) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = {
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        command.spawn().expect("spawn thinpack CLI")
    };
    let stdout = child.stdout.take().expect("capture CLI stdout");
    let stderr = child.stderr.take().expect("capture CLI stderr");
    let stdout = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stdout = stdout;
        stdout.read_to_end(&mut bytes).expect("read CLI stdout");
        bytes
    });
    let stderr = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stderr = stderr;
        stderr.read_to_end(&mut bytes).expect("read CLI stderr");
        bytes
    });

    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut poll_delay = POLL_START;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for thinpack CLI") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let stdout = join_output(stdout, "stdout");
            let stderr = join_output(stderr, "stderr");
            panic!(
                "thinpack CLI timed out after {} ms\nstdout: {}\nstderr: {}",
                COMMAND_TIMEOUT.as_millis(),
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            );
        }
        thread::sleep(poll_delay);
        poll_delay = (poll_delay * 2).min(POLL_LIMIT);
    };

    Output {
        status,
        stdout: join_output(stdout, "stdout"),
        stderr: join_output(stderr, "stderr"),
    }
}

fn join_output(reader: thread::JoinHandle<Vec<u8>>, stream: &str) -> Vec<u8> {
    reader
        .join()
        .unwrap_or_else(|_| panic!("{stream} reader panicked"))
}

pub(super) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(super) fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-cli-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create temporary test directory");
        Self { path }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
