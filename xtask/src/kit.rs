use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

use object::read::macho::MachOFile64;
use object::read::pe::PeFile64;
use object::{Object, ObjectSymbol, SymbolFlags};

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
            .ok_or("Mach-O imports identified only by ordinal are unsupported")?;
        let library = if import.library().is_empty() {
            if defined_symbols.contains(name) {
                // Weak bind entries also cover weak definitions in the executable;
                // those are not imports that need a dylib stub.
                continue;
            }
            *symbol_libraries.get(name).ok_or_else(|| {
                format!(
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
