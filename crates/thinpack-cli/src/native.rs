use std::error::Error;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use serde::Deserialize;

use crate::bundle::{check_output, default_output};
use crate::options::Options;

const VERIFIED_COMPILER: &str = "0.5.2";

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
        .args([
            "--node-islands",
            "off",
            "--strip",
            "--print",
            "diagnostics",
            "-o",
        ])
        .arg(&staged)
        .env_remove("SCRIPTC_LIBNODE")
        .stderr(Stdio::inherit());
    if let Some(ffi) = &options.native_ffi {
        command.arg("--ffi").arg(ffi);
    }
    let report = command.output().map_err(|error| {
        format!(
            "could not start scriptc ({}): {error}; install scriptc or set THINPACK_SCRIPTC",
            compiler.display()
        )
    })?;
    accept_build(report.status, &report.stdout)?;
    let size = std::fs::metadata(&staged)?.len();
    std::fs::rename(staged, &output)?;
    println!(
        "compiled native executable ({size} bytes) -> {}",
        output.display()
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Diagnostics {
    schema: String,
    schema_version: u32,
    compiler_version: String,
    success: bool,
    groups: Vec<Diagnostic>,
}

#[derive(Deserialize)]
struct Diagnostic {
    code: String,
    severity: String,
    message: String,
    primary: Option<Location>,
}

#[derive(Deserialize)]
struct Location {
    file: String,
    line: u32,
    column: u32,
}

fn accept_build(status: ExitStatus, stdout: &[u8]) -> Result<(), Box<dyn Error>> {
    let report: Diagnostics = serde_json::from_slice(stdout).map_err(|error| {
        format!("scriptc did not return valid build diagnostics ({status}): {error}")
    })?;
    if report.schema != "scriptc-diagnostics" || report.schema_version != 1 {
        return Err(format!(
            "unsupported scriptc diagnostics schema {} version {}",
            report.schema, report.schema_version
        )
        .into());
    }
    if report.compiler_version != VERIFIED_COMPILER {
        return Err(format!(
            "experimental native packing requires scriptc {VERIFIED_COMPILER}; scriptc {} has an unverified deferred diagnostic contract",
            report.compiler_version
        )
        .into());
    }
    if let Some(diagnostic) = report
        .groups
        .iter()
        .find(|group| group.severity == "error" || group.code == "SC6015")
    {
        let location = diagnostic
            .primary
            .as_ref()
            .map_or_else(String::new, |site| {
                format!("{}:{}:{}: ", site.file, site.line, site.column)
            });
        return Err(format!(
            "{location}scriptc {}: {}",
            diagnostic.code, diagnostic.message
        )
        .into());
    }
    if !status.success() || !report.success {
        return Err(format!("scriptc native build failed: {status}").into());
    }
    Ok(())
}
