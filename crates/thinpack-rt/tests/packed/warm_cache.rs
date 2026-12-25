//! A packed executable reserves no argument, and the separate template warms it
//! without evaluating its app code.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::super::{Cli, Outcome};
use super::{TempDir, build_packed_payload, run_command};

pub(super) const NAME: &str = "packed::warm-cache-argv";

const ENTRY: &str = "/__thinpack__/main.mjs";
const FILES: &[(&str, &str)] = &[
    (
        ENTRY,
        r"
import fs from 'node:fs';
import './lib.cjs';

// Running app code leaves this marker; warming must not create it.
fs.writeFileSync('ran-marker', JSON.stringify(process.argv.slice(2)));
console.log('APP RAN', JSON.stringify(process.argv.slice(2)));
",
    ),
    (
        "/__thinpack__/lib.cjs",
        "globalThis.__warmCacheLib = true;\n",
    ),
];

pub(super) fn print_list(cli: &Cli) {
    if cli.matches(NAME) {
        println!("{NAME}");
    }
}

pub(super) fn matches(cli: &Cli) -> bool {
    cli.matches(NAME)
}

pub(super) fn run_test() -> Outcome {
    let directory = match TempDir::new("warm-cache-argv") {
        Ok(directory) => directory,
        Err(error) => return Outcome::Failed(format!("cannot create test directory: {error}")),
    };
    let binary = match build_packed_payload(ENTRY, FILES, &["fs"], directory.path()) {
        Ok(binary) => binary,
        Err(error) => {
            return Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };
    match exercise(directory.path(), &binary) {
        Ok(()) => Outcome::Passed,
        Err(error) => Outcome::Failed(error),
    }
}

fn exercise(root: &Path, binary: &Path) -> Result<(), String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    command.arg("--warm-cache").arg(binary);
    let warm = run_in(root, "warm", command, "warmed 2 modules")?;
    if warm.join("ran-marker").exists() {
        return Err("warming evaluated app code".to_owned());
    }
    let bytecode = root.join("cache").join("bytecode");
    let populated = fs::read_dir(&bytecode).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            entry
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
        })
    });
    if !populated {
        return Err(format!(
            "warm-cache did not create QuickJS bytecode files in {}",
            bytecode.display()
        ));
    }

    run_packed(
        root,
        binary,
        "--warm-cache-alone",
        &["--warm-cache"],
        r#"["--warm-cache"]"#,
    )?;
    run_packed(
        root,
        binary,
        "--warm-cache-first",
        &["--warm-cache", "app-argument"],
        r#"["--warm-cache","app-argument"]"#,
    )?;
    run_packed(
        root,
        binary,
        "normal",
        &["app-argument"],
        r#"["app-argument"]"#,
    )?;
    Ok(())
}

fn run_packed(
    root: &Path,
    binary: &Path,
    name: &str,
    args: &[&str],
    expected_argv: &str,
) -> Result<(), String> {
    let mut command = Command::new(binary);
    command.args(args);
    let directory = run_in(root, name, command, &format!("APP RAN {expected_argv}"))?;
    let marker = fs::read_to_string(directory.join("ran-marker"))
        .map_err(|error| format!("{name}: app did not write its marker: {error}"))?;
    if marker != expected_argv {
        return Err(format!(
            "{name}: app saw argv {marker}, expected {expected_argv}"
        ));
    }
    Ok(())
}

fn run_in(
    root: &Path,
    name: &str,
    mut command: Command,
    expected_stdout: &str,
) -> Result<PathBuf, String> {
    let directory = root.join(name);
    fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    command
        .current_dir(&directory)
        .env("THINPACK_CACHE", root.join("cache"))
        .env_remove("THINPACK_BC_CACHE_DIR")
        .env_remove("THINPACK_NO_BC_CACHE")
        .stdin(Stdio::null());
    match run_command(command, None, Some(expected_stdout), None) {
        Outcome::Passed => Ok(directory),
        Outcome::Failed(report) => Err(report),
    }
}
