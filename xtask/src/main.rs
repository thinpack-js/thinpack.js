mod apps;

mod build;

mod capabilities;

mod dist;

mod kit;

mod lint;

mod llhttp;

mod measure;

mod size;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

const USAGE: &str = "\
Usage: cargo xtask gen [--check]
       cargo xtask lint
       cargo xtask size <executable>...
       cargo xtask dist [--backend <quickjs|v8|jsc>] [--target <triple>] [--out <dir>]
       cargo xtask apps [--only <name,...>] [--baseline <path>] [--write-baseline]
                        [--summary <path>] [--dist <unpacked-release-directory>]";

/// The workspace root: the parent directory of the `xtask` package.
///
/// # Panics
///
/// Panics when `xtask` is not nested in a workspace directory.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a workspace member")
        .to_path_buf()
}

fn main() -> ExitCode {
    if let Some(exit) = kit::capture() {
        return exit;
    }
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let rest: Vec<String> = args.collect();

    match command.as_str() {
        "gen" => capabilities::run(&rest),
        "link-selection" => match write_selection(&rest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        "macho-imports" | "pe-imports" => {
            let [path] = rest.as_slice() else {
                return ExitCode::from(2);
            };
            let result = if command == "macho-imports" {
                kit::macho_imports(Path::new(path))
            } else {
                kit::pe_imports(Path::new(path))
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        "lint" => lint::run(&rest),
        "size" => size::run(&rest),
        "dist" => dist::run(&rest),
        "apps" => apps::run(&rest),
        _ => {
            eprintln!("unknown command `{command}`\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn write_selection(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [triple, output, names @ ..] = args else {
        return Err("usage: cargo xtask link-selection <target> <object> [<module> ...]".into());
    };
    let target = thinpack_link::Target::parse(triple).ok_or("unknown link kit target")?;
    let modules = if names.is_empty() {
        thinpack_caps::MODULES.iter().collect()
    } else {
        thinpack_caps::closure(names)?
    };
    fs::write(output, thinpack_link::selection(target, &modules)?)?;
    Ok(())
}
