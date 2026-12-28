#![allow(
    unused_crate_dependencies,
    reason = "these integration cases invoke the CLI binary and inspect packs; other dependencies belong to the CLI implementation"
)]

#[cfg(unix)]
mod assets_discovery;
#[cfg(unix)]
mod cli_and_cache;
#[cfg(unix)]
mod cli_dx;
#[cfg(unix)]
mod cross_pack;
#[cfg(unix)]
mod native_and_runtime;
#[cfg(unix)]
mod resolution;
#[cfg(unix)]
mod support;
#[cfg(unix)]
mod trace_and_parity;
#[cfg(unix)]
mod typescript_and_caps;
