use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode};

use anyhow::{Context as _, Result, anyhow, bail};
use object::read::macho::MachOFile64;
use object::read::pe::PeFile64;
use object::{Object, ObjectSymbol, SymbolFlags};

/// Environment variable naming the Python linker-capture driver invoked when `rustc` runs
/// `xtask` via `-C linker=<xtask>`.
pub(crate) const ENV_CAPTURE: &str = "THINPACK_KIT_CAPTURE";

/// Environment variable selecting the Python interpreter used by link-kit helper scripts.
pub(crate) const ENV_PYTHON: &str = "THINPACK_KIT_PYTHON";

/// Default Python executable for the current host OS.
#[must_use]
pub(crate) const fn default_python() -> &'static str {
    if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    }
}

/// Python executable to invoke for link-kit scripts, honoring `THINPACK_KIT_PYTHON`.
#[must_use]
pub(crate) fn python_executable() -> String {
    env::var(ENV_PYTHON)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default_python().to_owned())
}

/// Uniform `rustc -C linker=<xtask>` capture trampoline shared across Linux, macOS, and Windows.
///
/// `rustc -C linker=<exe>` invokes a single executable directly without a shell: Windows cannot
/// run `.py` scripts directly (no shebang support), and routing all platforms through `xtask`
/// keeps one explicit protocol without shebang/PATH ambiguities.
///
/// When `THINPACK_KIT_CAPTURE` is set, `xtask` forwards all linker arguments to
/// `<python> -B -u <driver> capture <args...>` with `THINPACK_KIT_CAPTURE` cleared from the child
/// environment so driver callbacks into `xtask` (`link-selection`, `macho-imports`, `pe-imports`,
/// `napi-exports`) execute normal subcommands instead of recursing into capture mode.
///
/// The driver's stdout and stderr are buffered and forwarded to stderr only on failure: `rustc`'s
/// `#[warn(linker_messages)]` lint turns any linker output into a warning, which fails builds
/// running under `CARGO_BUILD_WARNINGS=deny` (such as GitHub Actions Darwin release jobs).
pub(crate) fn capture() -> Option<ExitCode> {
    let driver = env::var_os(ENV_CAPTURE)?;
    let python = python_executable();
    let mut command = Command::new(python);
    command
        .args(["-B", "-u"])
        .arg(driver)
        .arg("capture")
        .args(env::args_os().skip(1))
        .env_remove(ENV_CAPTURE);
    Some(run_capture(&mut command, &mut io::stderr()))
}

fn run_capture(command: &mut Command, err: &mut impl Write) -> ExitCode {
    match command.output() {
        Ok(output) if output.status.success() => ExitCode::SUCCESS,
        Ok(output) => {
            let _ = err.write_all(&output.stdout);
            let _ = err.write_all(&output.stderr);
            let _ = writeln!(err, "link kit capture failed ({})", output.status);
            ExitCode::FAILURE
        }
        Err(error) => {
            let _ = writeln!(err, "cannot run link kit capture: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn macho_imports(path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    let executable = MachOFile64::<object::LittleEndian, _>::parse(bytes.as_slice())?;
    let endian = executable.endian();
    let mut libraries = Vec::new();
    // Library ordinals are 1-based, and index 0 means no library.
    let mut library_names: Vec<&[u8]> = vec![&[]];
    let mut commands = executable.macho_load_commands()?;
    while let Some(command) = commands.next()? {
        let Some(dylib) = command.dylib()? else {
            continue;
        };
        let name_bytes = command.string(endian, dylib.dylib.name)?;
        let name = std::str::from_utf8(name_bytes)?;
        let flags = command.dylib_use_flags(endian, dylib)?.unwrap_or_default();
        if flags.without(object::macho::DYLIB_USE_WEAK_LINK)
            != object::macho::DylibUseFlags::default()
        {
            bail!("unsupported Mach-O dylib flags {flags:#x} for {name}");
        }
        let weak = match command.cmd() {
            object::macho::LC_LOAD_DYLIB => flags.contains(object::macho::DYLIB_USE_WEAK_LINK),
            object::macho::LC_LOAD_WEAK_DYLIB => true,
            kind => bail!("unsupported Mach-O dylib command {kind:#x} for {name}"),
        };
        libraries.push((
            name.to_owned(),
            dylib.dylib.current_version.get(endian).0,
            dylib.dylib.compatibility_version.get(endian).0,
            weak,
        ));
        library_names.push(name_bytes);
    }
    // object 0.41 reads imports from dyld bind info, where weak lookup bindings have no
    // dylib ordinal. Recover undefined weak imports' libraries from the symbol table's
    // n_desc ordinal, and skip weak-bind entries for weak definitions in the executable.
    let mut symbol_libraries: HashMap<Vec<u8>, &[u8]> = HashMap::new();
    let mut defined_symbols: HashSet<Vec<u8>> = HashSet::new();
    for symbol in executable.symbols() {
        if symbol.is_undefined() {
            let SymbolFlags::MachO { n_desc, .. } = symbol.flags() else {
                continue;
            };
            let Some(index) = n_desc.library().index() else {
                continue;
            };
            let Some(library) = library_names.get(usize::from(index)).copied() else {
                continue;
            };
            if !library.is_empty() {
                symbol_libraries.insert(symbol.name_bytes()?.to_vec(), library);
            }
        } else if symbol.is_definition() {
            defined_symbols.insert(symbol.name_bytes()?.to_vec());
        }
    }
    let mut imports = Vec::new();
    for import in executable.imports()? {
        let import = import?;
        let import_name = import.name();
        let name = import_name
            .name()
            .ok_or_else(|| anyhow!("Mach-O imports identified only by ordinal are unsupported"))?;
        let library = if import.library().is_empty() {
            if defined_symbols.contains(name) {
                // Weak bind entries also cover weak definitions in the executable;
                // those are not imports that need a dylib stub.
                continue;
            }
            *symbol_libraries.get(name).ok_or_else(|| {
                anyhow!(
                    "Mach-O import {} has no library ordinal",
                    String::from_utf8_lossy(name)
                )
            })?
        } else {
            import.library()
        };
        imports.push((
            std::str::from_utf8(library)?.to_owned(),
            std::str::from_utf8(name)?.to_owned(),
        ));
    }
    println!("{}", serde_json::to_string(&(libraries, imports))?);
    Ok(())
}

pub(crate) fn pe_imports(path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    let executable = PeFile64::parse(bytes.as_slice())?;
    let mut libraries = BTreeSet::new();
    for import in executable.imports()? {
        libraries.insert(std::str::from_utf8(import?.library())?);
    }
    println!("{}", serde_json::to_string(&libraries)?);
    Ok(())
}

/// Read the canonical list of Node-API symbols exported by the runtime bridge.
pub(crate) fn expected_napi_exports() -> Result<Vec<String>> {
    let path = crate::repo_root().join("crates/thinpack-napi/napi-symbols.txt");
    let contents = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    Ok(contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Read exported Node-API symbols from an ELF, Mach-O, or PE image.
pub(crate) fn napi_exports(path: &Path) -> Result<Vec<String>> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    let file = object::File::parse(bytes.as_slice())
        .with_context(|| format!("cannot parse {}", path.display()))?;
    let mut names = Vec::new();
    for export in file.exports()? {
        let export = export?;
        let Some(name) = export.name().into_name() else {
            continue;
        };
        let name = std::str::from_utf8(name)?;
        let name = name.strip_prefix('_').unwrap_or(name);
        if name.starts_with("napi_") || name.starts_with("node_api_") {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

pub(crate) fn validate_napi_exports(path: &Path) -> Result<()> {
    let expected = expected_napi_exports()?;
    let actual: HashSet<String> = napi_exports(path)?.into_iter().collect();
    let missing: Vec<&str> = expected
        .iter()
        .map(String::as_str)
        .filter(|symbol| !actual.contains(*symbol))
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} is missing Node-API exports: {}",
            path.display(),
            missing.join(", ")
        );
    }
    Ok(())
}

pub(crate) fn napi_exports_command(path: &Path) -> Result<()> {
    for symbol in napi_exports(path)? {
        println!("{symbol}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::{Command, ExitCode};

    use super::{expected_napi_exports, run_capture};

    fn shell_command(unix_script: &str, windows_script: &str) -> Command {
        if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", windows_script]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", unix_script]);
            command
        }
    }

    #[test]
    fn capture_suppresses_output_on_success_and_forwards_on_failure() {
        let mut ok_cmd = shell_command(
            "printf 'out-ok\\n'; printf 'err-ok\\n' >&2",
            "echo out-ok& echo err-ok 1>&2",
        );
        let mut err_buf = Vec::new();
        assert_eq!(run_capture(&mut ok_cmd, &mut err_buf), ExitCode::SUCCESS);
        assert!(
            err_buf.is_empty(),
            "successful capture must emit no output: {}",
            String::from_utf8_lossy(&err_buf)
        );

        let mut fail_cmd = shell_command(
            "printf 'out-fail\\n'; printf 'err-fail\\n' >&2; exit 1",
            "echo out-fail& echo err-fail 1>&2& exit /b 1",
        );
        err_buf.clear();
        assert_eq!(run_capture(&mut fail_cmd, &mut err_buf), ExitCode::FAILURE);
        let text = String::from_utf8_lossy(&err_buf);
        assert!(text.contains("out-fail"), "missing stdout in:\n{text}");
        assert!(text.contains("err-fail"), "missing stderr in:\n{text}");
        assert!(
            text.contains("link kit capture failed"),
            "missing failure banner in:\n{text}"
        );
    }

    #[test]
    fn canonical_napi_exports_include_new_families() {
        let symbols = expected_napi_exports().expect("canonical symbol list");
        for name in [
            "napi_get_last_error_info",
            "napi_add_finalizer",
            "napi_create_external",
            "napi_create_external_arraybuffer",
            "napi_module_register",
            "node_api_get_module_file_name",
        ] {
            assert!(symbols.iter().any(|symbol| symbol == name), "{name}");
        }
    }
}
