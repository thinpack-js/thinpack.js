use std::path::PathBuf;

use object::{Architecture, BinaryFormat};
use thinpack_pack::Backend;
use thiserror::Error;

/// Version and template API mismatch reported when validating a link kit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionMismatch {
    pub found_version: String,
    pub found_template_api: String,
    pub expected_version: String,
    pub expected_template_api: String,
}

/// Failure while loading, validating, or invoking a link kit or checking linked output.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum Error {
    #[error("{}: {message}", path.display())]
    Io { path: PathBuf, message: String },
    #[error("{}: cannot parse linked binary: {message}", path.display())]
    ParseBinary { path: PathBuf, message: String },
    #[error(
        "{}: linked binary is {actual_format:?} {actual_architecture:?}, expected {expected_format:?} {expected_architecture:?}",
        path.display()
    )]
    BinaryTargetMismatch {
        path: PathBuf,
        actual_format: BinaryFormat,
        actual_architecture: Architecture,
        expected_format: BinaryFormat,
        expected_architecture: Architecture,
    },
    #[error("{}: cannot read link.args: {message}", kit.display())]
    ReadLinkArgs { kit: PathBuf, message: String },
    #[error(
        "{}: missing host linker (install a complete Thinpack distribution)",
        path.display()
    )]
    MissingHostLinker { path: PathBuf },
    #[error("{}: invalid link kit manifest: {message}", path.display())]
    InvalidManifest { path: PathBuf, message: String },
    #[error("unsupported link kit format {found} (expected {expected})")]
    UnsupportedFormat { found: u32, expected: u32 },
    #[error("unsupported link kit target {found} (expected {expected})")]
    UnsupportedTarget {
        found: String,
        expected: &'static str,
    },
    #[error("unsupported link kit ABI {abi} for {target}")]
    UnsupportedAbi { abi: String, target: &'static str },
    #[error("unsupported link kit linker for {target}")]
    UnsupportedLinker { target: &'static str },
    #[error("link kit requires glibc {required} or later (host has {host})")]
    UnsupportedGlibc {
        required: String,
        host: &'static str,
    },
    #[error("unsupported link kit backend {backend} for {target}")]
    UnsupportedBackend {
        backend: String,
        target: &'static str,
    },
    #[error("link kit uses {kit}, but --backend {requested} was requested")]
    BackendMismatch { kit: Backend, requested: Backend },
    #[error(
        "link kit is Thinpack {} / template API {}; expected {} / {}",
        .0.found_version,
        .0.found_template_api,
        .0.expected_version,
        .0.expected_template_api
    )]
    VersionMismatch(Box<VersionMismatch>),
    #[error("invalid link kit ID (expected 64 hexadecimal digits)")]
    InvalidKitId,
    #[error("link kit is missing capabilities: {}", .0.join(", "))]
    MissingCapabilities(Vec<&'static str>),
}
