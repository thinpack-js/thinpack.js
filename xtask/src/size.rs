use std::fs;
use std::path::Path;
use std::process::ExitCode;

use crate::measure::{gzip_size, mib};

pub(crate) fn run(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("Usage: cargo xtask size <executable>...");
        return ExitCode::from(2);
    }

    for path in args.iter().map(Path::new) {
        if let Err(error) = measure(path) {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn measure(path: &Path) -> Result<(), String> {
    let raw = fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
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
