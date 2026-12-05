use std::error::Error;
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use object::write::{Object, Relocation, Symbol, SymbolSection};
use object::{
    Architecture, BinaryFormat, Endianness, RelocationFlags, SectionKind, SymbolFlags, SymbolKind,
    SymbolScope, elf,
};
use serde::Deserialize;
use thinpack_caps::Module;
use thinpack_pack::Backend;

use crate::templates::{ResolvedTemplate, inspect};

const FORMAT: u32 = 1;
const TARGET: &str = "x86_64-unknown-linux-gnu";
const ABI: &str = "glibc-2.36";
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct Manifest {
    format: u32,
    target: String,
    abi: String,
    backend: String,
    version: String,
    template_api: String,
    id: String,
    modules: Vec<String>,
}

pub(crate) fn installed() -> Result<Option<PathBuf>, Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    let Some(parent) = exe.parent() else {
        return Ok(None);
    };
    let kit = parent.join("link-kit");
    match fs::symlink_metadata(&kit) {
        Ok(_) => Ok(Some(kit)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", kit.display()).into()),
    }
}

pub(crate) fn resolve(
    directory: &Path,
    required: &[&Module],
    backend: Option<Backend>,
) -> Result<ResolvedTemplate, Box<dyn Error>> {
    let root = directory
        .canonicalize()
        .map_err(|error| format!("{}: cannot open link kit: {error}", directory.display()))?;
    let path = root.join("kit.json");
    let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: invalid link kit manifest: {error}", path.display()))?;
    manifest
        .validate(required, backend)
        .map_err(|error| format!("{}: {error}", path.display()))?;

    let mut modules = required.to_vec();
    modules.sort_unstable_by_key(|module| module.registration_order);
    let names: Vec<&str> = modules.iter().map(|module| module.name).collect();
    let hash = thinpack_caps::capabilities_hash(&names);
    let cache = cache_root(&thinpack_pack::cache_root()?)
        .join(&manifest.id)
        .join(format!("{hash:016x}"));
    let runtime = cache.join("thinpack-rt");
    let matches = |info: &crate::templates::TemplateInfo| {
        info.version == VERSION
            && info.backend == Backend::QuickJs
            && info.capabilities_hash == hash
            && info.capabilities == names
    };
    if runtime.is_file()
        && let Ok(info) = inspect(&runtime)
        && matches(&info)
    {
        return Ok(ResolvedTemplate {
            path: runtime,
            info,
        });
    }

    fs::create_dir_all(&cache)?;
    let staging = tempfile::tempdir_in(cache.canonicalize()?)?;
    let selection = staging.path().join("selection.o");
    let output = staging.path().join("thinpack-rt");
    fs::write(&selection, encode_selection(&modules)?)?;
    link(&root, &selection, &output)?;
    let info = inspect(&output)?;
    if !matches(&info) {
        return Err(format!(
            "{}: linked runtime metadata does not match the selected QuickJS closure ({})",
            root.display(),
            names.join(", ")
        )
        .into());
    }
    fs::rename(output, &runtime)?;
    Ok(ResolvedTemplate {
        path: runtime,
        info,
    })
}

pub(crate) fn cache_root(root: &Path) -> PathBuf {
    root.join("link-kits")
}

pub(crate) fn cached_runtimes(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    let hash = hash.map(|hash| format!("{hash:016x}"));
    fs::read_dir(cache_root(root))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(move |kit| {
            let hash = hash.clone();
            fs::read_dir(kit.path())
                .into_iter()
                .flatten()
                .flatten()
                .filter(move |entry| {
                    hash.as_ref()
                        .is_none_or(|hash| entry.file_name() == hash.as_str())
                })
                .map(|entry| entry.path().join("thinpack-rt"))
                .filter(|path| path.is_file())
        })
}

impl Manifest {
    fn validate(&self, required: &[&Module], backend: Option<Backend>) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!(
                "unsupported link kit format {} (expected {FORMAT})",
                self.format
            ));
        }
        if self.target != TARGET {
            return Err(format!(
                "unsupported link kit target {} (expected {TARGET})",
                self.target
            ));
        }
        if self.abi != ABI {
            return Err(format!(
                "unsupported link kit ABI {} (expected {ABI})",
                self.abi
            ));
        }
        let glibc = glibc_version();
        if glibc
            .split_once('.')
            .and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)))
            .is_none_or(|version: (u32, u32)| version < (2, 36))
        {
            return Err(format!(
                "link kit requires glibc 2.36 or later (host has {glibc})"
            ));
        }
        if self.backend != "quickjs" {
            return Err(format!(
                "unsupported link kit backend {} (expected quickjs)",
                self.backend
            ));
        }
        if let Some(backend) = backend
            && backend != Backend::QuickJs
        {
            return Err(format!(
                "--link-kit requires QuickJS, but --backend {backend} was requested"
            ));
        }
        if self.version != VERSION || self.template_api != thinpack_pack::TEMPLATE_API {
            return Err(format!(
                "link kit is Thinpack {} / template API {}; expected {VERSION} / {}",
                self.version,
                self.template_api,
                thinpack_pack::TEMPLATE_API
            ));
        }
        if self.id.len() != 64 || !self.id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid link kit ID (expected 64 hexadecimal digits)".to_owned());
        }
        let missing: Vec<&str> = required
            .iter()
            .map(|module| module.name)
            .filter(|name| !self.modules.iter().any(|module| module == name))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "link kit is missing capabilities: {}",
                missing.join(", ")
            ));
        }
        Ok(())
    }
}

fn glibc_version() -> &'static str {
    unsafe extern "C" {
        fn gnu_get_libc_version() -> *const std::ffi::c_char;
    }
    // SAFETY: glibc returns a NUL-terminated version string with static storage.
    unsafe { CStr::from_ptr(gnu_get_libc_version()) }
        .to_str()
        .expect("glibc version is ASCII")
}

fn link(root: &Path, selection: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let linker = root.join("bin/rust-lld");
    let args = fs::read_to_string(root.join("link.args"))
        .map_err(|error| format!("{}: cannot read link.args: {error}", root.display()))?;
    let result = Command::new(&linker)
        .current_dir(root)
        .env_clear()
        .env("LD_LIBRARY_PATH", root.join("lib"))
        .args(["-flavor", "gnu"])
        .args(args.lines())
        .arg(selection)
        .arg("-o")
        .arg(output)
        .output()
        .map_err(|error| format!("{}: cannot run kit linker: {error}", linker.display()))?;
    if !result.status.success() {
        return Err(format!(
            "{}: link kit failed ({}): {}",
            root.display(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn encode_selection(modules: &[&Module]) -> Result<Vec<u8>, object::write::Error> {
    let layers = thinpack_caps::LINK_LAYERS
        .iter()
        .filter(|layer| modules.iter().any(|module| module.layers.contains(layer)))
        .map(|layer| {
            format!(
                "THINPACK_LINK_LAYER_{}",
                layer.replace('-', "_").to_ascii_uppercase()
            )
        });
    let modules = modules
        .iter()
        .map(|module| format!("THINPACK_LINK_MODULE_{}", module.name.to_ascii_uppercase()));
    let symbols: Vec<String> = layers.chain(modules).collect();

    // See thinpack-rt's Selection: count, array pointer, then descriptor pointers.
    // The pointer slots start as zeroes and are filled by ELF relocations.
    let mut data = vec![0; 16 + 8 * symbols.len()];
    data[..8].copy_from_slice(&(symbols.len() as u64).to_le_bytes());

    let mut object = Object::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
    let section = object.add_section(
        Vec::new(),
        b".data.rel.ro.thinpack".to_vec(),
        SectionKind::ReadOnlyDataWithRel,
    );
    object.append_section_data(section, &data, 8);
    let section_symbol = object.section_symbol(section);
    let flags = RelocationFlags::Elf {
        r_type: elf::R_X86_64_64,
    };
    object.add_relocation(
        section,
        Relocation {
            offset: 8,
            symbol: section_symbol,
            addend: 16,
            flags,
        },
    )?;
    object.add_symbol(Symbol {
        name: b"THINPACK_LINK_REGISTRY".to_vec(),
        value: 0,
        size: 16,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(section),
        flags: SymbolFlags::None,
    });
    for (index, name) in symbols.into_iter().enumerate() {
        let symbol = object.add_symbol(Symbol {
            name: name.into_bytes(),
            value: 0,
            size: 0,
            kind: SymbolKind::Data,
            scope: SymbolScope::Unknown,
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
        object.add_relocation(
            section,
            Relocation {
                offset: 16 + 8 * index as u64,
                symbol,
                addend: 0,
                flags,
            },
        )?;
    }
    object.write()
}
