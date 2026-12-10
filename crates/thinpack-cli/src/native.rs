use std::error::Error;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::bundle::{check_output, default_output};
use crate::options::Options;

pub(crate) fn pack(options: &Options) -> Result<(), Box<dyn Error>> {
    let entry = options.entry.as_ref().expect("pack checks for an entry");
    let output = std::path::absolute(options.output.clone().unwrap_or_else(|| {
        let mut path = default_output(entry);
        if cfg!(windows) {
            path.set_extension("exe");
        }
        path
    }))?;
    check_output(entry, &output)?;
    let parent = output.parent().ok_or("output has no parent directory")?;
    let scratch = tempfile::tempdir_in(parent)?;
    let staged = scratch
        .path()
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let compiler = std::env::var_os("THINPACK_SCRIPTC")
        .map_or_else(|| PathBuf::from("scriptc"), PathBuf::from);
    let mut command = Command::new(&compiler);
    command
        .arg("build")
        .arg(entry)
        .args(["--node-islands", "off", "--strip", "-o"])
        .arg(&staged)
        .env_remove("SCRIPTC_LIBNODE")
        .stdout(Stdio::null());
    if let Some(ffi) = &options.native_ffi {
        command.arg("--ffi").arg(ffi);
    }
    let status = command.status().map_err(|error| {
        format!(
            "could not start scriptc ({}): {error}; install scriptc or set THINPACK_SCRIPTC",
            compiler.display()
        )
    })?;
    if !status.success() {
        return Err(format!("scriptc native build failed: {status}").into());
    }
    let size = std::fs::metadata(&staged)?.len();
    std::fs::rename(staged, &output)?;
    println!(
        "compiled native executable ({size} bytes) -> {}",
        output.display()
    );
    Ok(())
}
