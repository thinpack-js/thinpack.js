use std::fs::File;
use std::path::Path;

use object::Object as _;
use object::write::{Object, Relocation, StandardSection, Symbol, SymbolSection};
use object::{
    Architecture, BinaryFormat, Endianness, ReadCache, RelocationEncoding, RelocationFlags,
    RelocationKind, SymbolFlags, SymbolKind, SymbolScope,
};
use thinpack_caps::Module;
use thinpack_pack::Backend;

mod error;
mod manifest;

pub use error::{Error, VersionMismatch};
pub use manifest::{KitManifest, LinkRequest, Linker};

pub const KIT_FORMAT: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Gnu,
    Musl,
    Darwin,
    GnuPe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Target {
    pub triple: &'static str,
    pub platform: Platform,
    pub architecture: Architecture,
}

impl Target {
    pub const ALL: [Self; 7] = [
        Self::new(
            "x86_64-unknown-linux-gnu",
            Platform::Gnu,
            Architecture::X86_64,
        ),
        Self::new(
            "aarch64-unknown-linux-gnu",
            Platform::Gnu,
            Architecture::Aarch64,
        ),
        Self::new(
            "x86_64-unknown-linux-musl",
            Platform::Musl,
            Architecture::X86_64,
        ),
        Self::new(
            "aarch64-unknown-linux-musl",
            Platform::Musl,
            Architecture::Aarch64,
        ),
        Self::new(
            "x86_64-apple-darwin",
            Platform::Darwin,
            Architecture::X86_64,
        ),
        Self::new(
            "aarch64-apple-darwin",
            Platform::Darwin,
            Architecture::Aarch64,
        ),
        Self::new(
            "x86_64-pc-windows-gnullvm",
            Platform::GnuPe,
            Architecture::X86_64,
        ),
    ];

    const fn new(triple: &'static str, platform: Platform, architecture: Architecture) -> Self {
        Self {
            triple,
            platform,
            architecture,
        }
    }

    #[must_use]
    pub fn parse(triple: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|target| target.triple == triple)
    }

    #[must_use]
    pub fn current() -> Option<Self> {
        let architecture = match std::env::consts::ARCH {
            "x86_64" => Architecture::X86_64,
            "aarch64" => Architecture::Aarch64,
            _ => return None,
        };
        let platform = if cfg!(all(target_os = "linux", target_env = "gnu")) {
            Platform::Gnu
        } else if cfg!(all(target_os = "linux", target_env = "musl")) {
            Platform::Musl
        } else if cfg!(target_os = "macos") {
            Platform::Darwin
        } else if cfg!(all(
            target_os = "windows",
            target_env = "gnu",
            target_abi = "llvm"
        )) {
            Platform::GnuPe
        } else {
            return None;
        };
        Self::ALL
            .into_iter()
            .find(|target| target.platform == platform && target.architecture == architecture)
    }

    #[must_use]
    pub const fn supports(&self, backend: Backend) -> bool {
        match backend {
            Backend::QuickJs => true,
        }
    }

    #[must_use]
    pub const fn executable_suffix(self) -> &'static str {
        match self.platform {
            Platform::GnuPe => ".exe",
            Platform::Gnu | Platform::Musl | Platform::Darwin => "",
        }
    }

    /// Node's `process.platform` name for this target.
    #[must_use]
    pub const fn node_platform(self) -> &'static str {
        match self.platform {
            Platform::Gnu | Platform::Musl => "linux",
            Platform::Darwin => "darwin",
            Platform::GnuPe => "win32",
        }
    }

    /// Node's `process.arch` name for this target.
    #[must_use]
    pub const fn node_arch(self) -> &'static str {
        match self.architecture {
            Architecture::X86_64 => "x64",
            Architecture::Aarch64 => "arm64",
            Architecture::I386 => "ia32",
            Architecture::Arm => "arm",
            _ => "unknown",
        }
    }

    /// `node-gyp-build`'s libc selector for this target.
    #[must_use]
    pub const fn node_libc(self) -> Option<&'static str> {
        match self.platform {
            Platform::Gnu => Some("glibc"),
            Platform::Musl => Some("musl"),
            Platform::Darwin | Platform::GnuPe => None,
        }
    }

    #[must_use]
    pub const fn object_format(self) -> BinaryFormat {
        match self.platform {
            Platform::Gnu | Platform::Musl => BinaryFormat::Elf,
            Platform::Darwin => BinaryFormat::MachO,
            Platform::GnuPe => BinaryFormat::Coff,
        }
    }

    #[must_use]
    pub const fn executable_format(self) -> BinaryFormat {
        match self.platform {
            Platform::Gnu | Platform::Musl => BinaryFormat::Elf,
            Platform::Darwin => BinaryFormat::MachO,
            Platform::GnuPe => BinaryFormat::Pe,
        }
    }

    /// Verify that a linked artifact has this target's executable format and machine type.
    ///
    /// Cross-pack validation cannot execute the linked template, so the image header is the
    /// platform proof available on the host.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or parsed, or describes another target.
    pub fn validate_binary(self, path: &Path) -> Result<(), Error> {
        let cached = ReadCache::new(File::open(path).map_err(|error| Error::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?);
        let file = object::File::parse(&cached).map_err(|error| Error::ParseBinary {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        if file.format() != self.executable_format() || file.architecture() != self.architecture {
            return Err(Error::BinaryTargetMismatch {
                path: path.to_path_buf(),
                actual_format: file.format(),
                actual_architecture: file.architecture(),
                expected_format: self.executable_format(),
                expected_architecture: self.architecture,
            });
        }
        Ok(())
    }

    /// Whether `path` parses as an executable for this target's object format and architecture.
    ///
    /// Returns `None` when the file is not a recognized object (for example a test script).
    #[must_use]
    pub fn binary_target_matches(self, path: &Path) -> Option<bool> {
        let cached = ReadCache::new(File::open(path).ok()?);
        let file = object::File::parse(&cached).ok()?;
        Some(file.format() == self.executable_format() && file.architecture() == self.architecture)
    }
}

/// Emit the native object defining the runtime's `THINPACK_LINK_REGISTRY` symbol.
///
/// Its little-endian 64-bit count is followed immediately by one pointer per opaque
/// descriptor. Modules appear in constructor order, with each shared layer emitted once
/// immediately before its first dependent module.
/// The linker fills the pointer slots using absolute 64-bit relocations.
///
/// # Errors
///
/// Returns an error if the object writer cannot represent the target or relocations.
pub fn selection(target: Target, modules: &[&Module]) -> Result<Vec<u8>, object::write::Error> {
    let mut modules = modules.to_vec();
    modules.sort_unstable_by_key(|module| module.registration_order);
    let mut emitted_layers = Vec::new();
    let mut symbols = Vec::with_capacity(modules.len() + thinpack_caps::LINK_LAYERS.len());
    for module in &modules {
        for &layer in module.layers {
            if !emitted_layers.contains(&layer) {
                emitted_layers.push(layer);
                symbols.push(format!(
                    "THINPACK_LINK_LAYER_{}",
                    layer.replace('-', "_").to_ascii_uppercase()
                ));
            }
        }
        symbols.push(format!(
            "THINPACK_LINK_MODULE_{}",
            module.name.to_ascii_uppercase()
        ));
    }

    let mut object = Object::new(
        target.object_format(),
        target.architecture,
        Endianness::Little,
    );
    let section = object.section_id(StandardSection::ReadOnlyDataWithRel);
    let mut data = vec![0; 8 + 8 * symbols.len()];
    data[..8].copy_from_slice(&(symbols.len() as u64).to_le_bytes());
    object.append_section_data(section, &data, 8);
    object.add_symbol(Symbol {
        name: b"THINPACK_LINK_REGISTRY".to_vec(),
        value: 0,
        size: data.len() as u64,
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
                offset: 8 + 8 * index as u64,
                symbol,
                addend: 0,
                flags: RelocationFlags::Generic {
                    kind: RelocationKind::Absolute,
                    encoding: RelocationEncoding::Generic,
                    size: 64,
                },
            },
        )?;
    }
    object.write()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use object::{Object as _, ObjectSection as _, ObjectSymbol as _, RelocationTarget};

    use super::{Error, Target, selection};

    #[test]
    fn pe_targets_use_coff_inputs_and_pe_executables() {
        let windows = Target::parse("x86_64-pc-windows-gnullvm").expect("Windows target");
        assert_eq!(windows.object_format(), object::BinaryFormat::Coff);
        assert_eq!(windows.executable_format(), object::BinaryFormat::Pe);
        assert_eq!(windows.executable_suffix(), ".exe");
    }

    #[test]
    fn validate_binary_checks_the_requested_object_format_and_architecture() {
        let executable = std::env::current_exe().expect("locate test binary");
        let bytes = fs::read(&executable).expect("read test binary");
        let object = object::File::parse(bytes.as_slice()).expect("parse test binary");
        let format = object.format();
        let architecture = object.architecture();
        let host = Target::ALL
            .into_iter()
            .find(|target| {
                target.executable_format() == format && target.architecture == architecture
            })
            .expect("test binary matches a supported target");
        host.validate_binary(&executable)
            .expect("test binary matches its target");
        let other = Target::ALL
            .into_iter()
            .find(|target| {
                target.executable_format() != format || target.architecture != architecture
            })
            .expect("another target exists");
        let error = other
            .validate_binary(&executable)
            .expect_err("another target must not match the test binary");
        assert!(
            matches!(error, Error::BinaryTargetMismatch { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("expected"), "{error}");
    }

    #[test]
    fn selection_lists_shared_layers_once_and_has_the_same_pointer_abi_on_every_target() {
        let modules = thinpack_caps::closure(&["child_process".to_owned(), "cluster".to_owned()])
            .expect("known builtin modules");
        let mut ordered = modules.clone();
        ordered.sort_unstable_by_key(|module| module.registration_order);
        let mut emitted = Vec::new();
        let mut names = Vec::new();
        for module in &ordered {
            for &layer in module.layers {
                if !emitted.contains(&layer) {
                    emitted.push(layer);
                    names.push(format!(
                        "THINPACK_LINK_LAYER_{}",
                        layer.replace('-', "_").to_ascii_uppercase()
                    ));
                }
            }
            names.push(format!(
                "THINPACK_LINK_MODULE_{}",
                module.name.to_ascii_uppercase()
            ));
        }
        let process_pos = names
            .iter()
            .position(|name| name == "THINPACK_LINK_MODULE_PROCESS")
            .expect("process module");
        let child_layer_pos = names
            .iter()
            .position(|name| name == "THINPACK_LINK_LAYER_THINPACK_CHILD")
            .expect("child layer");
        assert!(process_pos < child_layer_pos);

        for target in Target::ALL {
            let bytes = selection(target, &modules).expect("encode registry");
            let object = object::File::parse(bytes.as_slice()).expect("read native object");
            assert_eq!(object.architecture(), target.architecture);
            assert_eq!(object.format(), target.object_format());

            let section = object
                .sections()
                .find(|section| section.relocations().next().is_some())
                .expect("registry section");
            assert_eq!(section.align(), 8);
            let data = section.data().expect("registry data");
            assert_eq!(data.len(), 8 + names.len() * 8);
            assert_eq!(&data[..8], &(names.len() as u64).to_le_bytes());
            assert!(data[8..].iter().all(|byte| *byte == 0));

            let mut slots: Vec<_> = section.relocations().collect();
            slots.sort_by_key(|(offset, _)| *offset);
            assert_eq!(slots.len(), names.len());
            for ((offset, relocation), (index, name)) in
                slots.into_iter().zip(names.iter().enumerate())
            {
                assert_eq!(offset, 8 + 8 * index as u64);
                let RelocationTarget::Symbol(symbol) = relocation.target() else {
                    panic!("registry pointer must reference a descriptor symbol");
                };
                let symbol = object.symbol_by_index(symbol).expect("descriptor symbol");
                let literal = symbol.name().expect("descriptor name");
                if target.object_format() == object::BinaryFormat::MachO {
                    assert_eq!(literal.strip_prefix('_'), Some(name.as_str()));
                } else {
                    assert_eq!(literal, name);
                }
            }
        }
    }
}
