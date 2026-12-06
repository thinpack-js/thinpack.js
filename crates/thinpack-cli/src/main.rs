mod bundle;

mod capabilities;

mod commands;

mod link_kit;

mod options;

mod templates;

const USAGE: &str = "\
Usage: thinpack pack <entry.js> [-o <output>]
                      [--link-kit <dir>] [--backend <quickjs|jsc>]
                      [--asset <key>=<path>]... [--with <module[,module...]>]...
                      [--without <module[,module...]>]... [--allow-missing <package[,package...]>]...\n                      [--include <path>]... [--strict] [--list-capabilities]
       thinpack run <entry.js> [--link-kit <dir>]
                     [--backend <quickjs|jsc>]
                     [--with <module[,module...]>]... [--without <module[,module...]>]... [-- <args>...]
       thinpack warm-cache <packed-executable> [--link-kit <dir>]
       thinpack templates
       thinpack capabilities
       thinpack --version

Packs the entry's module graph and the needed built-ins into a single executable.
`thinpack run` executes an entry directly. `thinpack warm-cache` pre-compiles a
packed executable's modules without running its app code. Use `--link-kit <dir>`
to select a kit other than the one beside Thinpack.
`jsc` is the macOS system JavaScriptCore framework and
has no bundled engine. Assets are exposed through node:sea;
`--list-capabilities` prints the derived capability set and exits. `--include` packs
additional files (data, declarations) and analyzes them when they are JavaScript;
its paths are relative to the project root (the entry's nearest package.json). A
computed module path with a literal `__dirname` directory packs that directory's
matching files; other computed paths need `--include`.";

fn main() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return std::process::ExitCode::from(2);
    };

    let result = match command.as_str() {
        "pack" => commands::pack_command(args.collect()).map(|()| std::process::ExitCode::SUCCESS),
        "run" => commands::run_command(args.collect())
            .map(|code| std::process::ExitCode::from(u8::try_from(code).unwrap_or(1))),
        "warm-cache" => commands::warm_cache_command(args.collect())
            .map(|code| std::process::ExitCode::from(u8::try_from(code).unwrap_or(1))),
        "templates" => commands::templates_command().map(|()| std::process::ExitCode::SUCCESS),
        "capabilities" => {
            for module in thinpack_caps::MODULES {
                println!("{}", module.name);
            }
            Ok(std::process::ExitCode::SUCCESS)
        }
        "-V" | "--version" => {
            println!("thinpack {}", env!("CARGO_PKG_VERSION"));
            Ok(std::process::ExitCode::SUCCESS)
        }
        "-h" | "--help" => {
            println!("{USAGE}");
            Ok(std::process::ExitCode::SUCCESS)
        }
        other => {
            eprintln!("unknown command `{other}`\n{USAGE}");
            Ok(std::process::ExitCode::from(2))
        }
    };

    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            if error.downcast_ref::<options::Usage>().is_some() {
                std::process::ExitCode::from(2)
            } else {
                std::process::ExitCode::FAILURE
            }
        }
    }
}
