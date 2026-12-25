use std::fmt;
use std::path::PathBuf;

use object::{Architecture, BinaryFormat};
use thinpack_pack::Backend;

/// Version and template API mismatch reported when validating a link kit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionMismatch {
    pub found_version: String,
    pub found_template_api: String,
    pub expected_version: String,
    pub expected_template_api: String,
}

/// Failure while loading, validating, or invoking a link kit or checking linked output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    Io {
        path: PathBuf,
        message: String,
    },
    ParseBinary {
        path: PathBuf,
        message: String,
    },
    BinaryTargetMismatch {
        path: PathBuf,
        actual_format: BinaryFormat,
        actual_architecture: Architecture,
        expected_format: BinaryFormat,
        expected_architecture: Architecture,
    },
    ReadLinkArgs {
        kit: PathBuf,
        message: String,
    },
    MissingHostLinker {
        path: PathBuf,
    },
    InvalidManifest {
        path: PathBuf,
        message: String,
    },
    UnsupportedFormat {
        found: u32,
        expected: u32,
    },
    UnsupportedTarget {
        found: String,
        expected: &'static str,
    },
    UnsupportedAbi {
        abi: String,
        target: &'static str,
    },
    UnsupportedLinker {
        target: &'static str,
    },
    UnsupportedGlibc {
        required: String,
        host: &'static str,
    },
    UnsupportedBackend {
        backend: String,
        target: &'static str,
    },
    BackendMismatch {
        kit: Backend,
        requested: Backend,
    },
    VersionMismatch(Box<VersionMismatch>),
    InvalidKitId,
    MissingCapabilities(Vec<&'static str>),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => write!(formatter, "{}: {message}", path.display()),
            Self::ParseBinary { path, message } => {
                write!(
                    formatter,
                    "{}: cannot parse linked binary: {message}",
                    path.display()
                )
            }
            Self::BinaryTargetMismatch {
                path,
                actual_format,
                actual_architecture,
                expected_format,
                expected_architecture,
            } => write!(
                formatter,
                "{}: linked binary is {actual_format:?} {actual_architecture:?}, expected {expected_format:?} {expected_architecture:?}",
                path.display(),
            ),
            Self::ReadLinkArgs { kit, message } => {
                write!(
                    formatter,
                    "{}: cannot read link.args: {message}",
                    kit.display()
                )
            }
            Self::MissingHostLinker { path } => write!(
                formatter,
                "{}: missing host linker (install a complete Thinpack distribution)",
                path.display()
            ),
            Self::InvalidManifest { path, message } => {
                write!(
                    formatter,
                    "{}: invalid link kit manifest: {message}",
                    path.display()
                )
            }
            Self::UnsupportedFormat { found, expected } => {
                write!(
                    formatter,
                    "unsupported link kit format {found} (expected {expected})"
                )
            }
            Self::UnsupportedTarget { found, expected } => {
                write!(
                    formatter,
                    "unsupported link kit target {found} (expected {expected})"
                )
            }
            Self::UnsupportedAbi { abi, target } => {
                write!(formatter, "unsupported link kit ABI {abi} for {target}")
            }
            Self::UnsupportedLinker { target } => {
                write!(formatter, "unsupported link kit linker for {target}")
            }
            Self::UnsupportedGlibc { required, host } => {
                write!(
                    formatter,
                    "link kit requires glibc {required} or later (host has {host})"
                )
            }
            Self::UnsupportedBackend { backend, target } => {
                write!(
                    formatter,
                    "unsupported link kit backend {backend} for {target}"
                )
            }
            Self::BackendMismatch { kit, requested } => {
                write!(
                    formatter,
                    "link kit uses {kit}, but --backend {requested} was requested"
                )
            }
            Self::VersionMismatch(mismatch) => write!(
                formatter,
                "link kit is Thinpack {} / template API {}; expected {} / {}",
                mismatch.found_version,
                mismatch.found_template_api,
                mismatch.expected_version,
                mismatch.expected_template_api,
            ),
            Self::InvalidKitId => {
                formatter.write_str("invalid link kit ID (expected 64 hexadecimal digits)")
            }
            Self::MissingCapabilities(missing) => {
                write!(
                    formatter,
                    "link kit is missing capabilities: {}",
                    missing.join(", ")
                )
            }
        }
    }
}

impl std::error::Error for Error {}
