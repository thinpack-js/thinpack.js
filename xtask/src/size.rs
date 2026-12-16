use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::Args as ClapArgs;

use crate::measure::{gzip_size, mib};

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Executables to measure.
    #[arg(required = true, value_name = "executable")]
    pub executables: Vec<PathBuf>,
}

pub(crate) fn run(args: &Args) -> Result<()> {
    for path in &args.executables {
        measure(path)?;
    }
    Ok(())
}

fn measure(path: &Path) -> Result<()> {
    let raw = fs::metadata(path)
        .with_context(|| path.display().to_string())?
        .len();
    let gzip = gzip_size(path)?;
    println!(
        "{}  {:.2} MiB ({raw} bytes), gzip {:.2} MiB ({gzip} bytes)",
        path.display(),
        mib(raw),
        mib(gzip),
    );
    Ok(())
}
