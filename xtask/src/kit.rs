use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

use object::Object;
use object::read::macho::MachOFile64;
use object::read::pe::PeFile64;

pub(crate) fn capture() -> Option<ExitCode> {
    let driver = env::var_os("THINPACK_KIT_CAPTURE")?;
    let python = env::var_os("THINPACK_KIT_PYTHON").unwrap_or_else(|| "python3".into());
    let status = Command::new(python)
        .arg(driver)
        .arg("capture")
        .args(env::args_os().skip(1))
        .status();
    Some(match status {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("link kit capture failed ({status})");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("cannot run link kit capture: {error}");
            ExitCode::FAILURE
        }
    })
}

pub(crate) fn macho_imports(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let executable = MachOFile64::<object::LittleEndian, _>::parse(bytes.as_slice())?;
    let imports = executable
        .imports()?
        .map(|import| {
            let import = import?;
            Ok::<_, Box<dyn std::error::Error>>((
                std::str::from_utf8(import.library())?.to_owned(),
                std::str::from_utf8(
                    import
                        .name()
                        .name()
                        .ok_or("Mach-O imports identified only by ordinal are unsupported")?,
                )?
                .to_owned(),
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let endian = executable.endian();
    let mut libraries = Vec::new();
    let mut commands = executable.macho_load_commands()?;
    while let Some(command) = commands.next()? {
        let Some(dylib) = command.dylib()? else {
            continue;
        };
        let name = std::str::from_utf8(command.string(endian, dylib.dylib.name)?)?;
        let flags = command.dylib_use_flags(endian, dylib)?.unwrap_or_default();
        if flags.without(object::macho::DYLIB_USE_WEAK_LINK)
            != object::macho::DylibUseFlags::default()
        {
            return Err(format!("unsupported Mach-O dylib flags {flags:#x} for {name}").into());
        }
        let weak = match command.cmd() {
            object::macho::LC_LOAD_DYLIB => flags.contains(object::macho::DYLIB_USE_WEAK_LINK),
            object::macho::LC_LOAD_WEAK_DYLIB => true,
            kind => {
                return Err(
                    format!("unsupported Mach-O dylib command {kind:#x} for {name}").into(),
                );
            }
        };
        libraries.push((
            name,
            dylib.dylib.current_version.get(endian).0,
            dylib.dylib.compatibility_version.get(endian).0,
            weak,
        ));
    }
    println!("{}", serde_json::to_string(&(libraries, imports))?);
    Ok(())
}

pub(crate) fn pe_imports(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let executable = PeFile64::parse(bytes.as_slice())?;
    let mut libraries = std::collections::BTreeSet::new();
    for import in executable.imports()? {
        libraries.insert(std::str::from_utf8(import?.library())?);
    }
    println!("{}", serde_json::to_string(&libraries)?);
    Ok(())
}
