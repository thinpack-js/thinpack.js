mod bundle;

mod capabilities;

mod commands;

mod link_kit;

mod native;

mod options;

mod templates;

const USAGE: &str = "\
Usage: thinpack pack <entry.js> [-o <output>]
                      [--backend <quickjs|jsc>]
                      [--asset <key>=<path>]... [--with <module[,module...]>]...
                      [--without <module[,module...]>]... [--allow-missing <package[,package...]>]...
                      [--conditions <name[,name...]>]... [--compression <fast|balanced|max>]
                      [--include <path>]... [--strict] [--list-capabilities]
       thinpack pack <entry.js> [-o <output>] --native [--native-ffi <manifest>]
       thinpack run <entry.js>
                     [--backend <quickjs|jsc>]
                     [--with <module[,module...]>]... [--without <module[,module...]>]...
                     [--conditions <name[,name...]>]... [--strict] [-- <args>...]
       thinpack warm-cache <packed-executable>
       thinpack templates
       thinpack capabilities
       thinpack --version

Packs the entry's module graph and the needed built-ins into a single executable.
`thinpack run` executes an entry directly. `thinpack warm-cache` pre-compiles a
packed executable's modules without running its app code. Thinpack finds its
link kit beside the installed executable.
`jsc` is the macOS system JavaScriptCore framework and
has no bundled engine. Assets are exposed through node:sea;
`--list-capabilities` prints the derived capability set and exits. `--include` packs
additional files (data, declarations) and analyzes them when they are JavaScript;
its paths are relative to the project root (the entry's nearest package.json).
`--conditions` adds custom package exports and imports conditions. For
`thinpack run`, these conditions apply during capability analysis.
`--compression` defaults to balanced. Fast reduces pack time, and max uses
solid Brotli for the smallest payload.
A computed module path with a literal `__dirname` directory packs that directory's
matching files; other computed paths need `--include`.
`--native` is experimental. It uses the installed scriptc (THINPACK_SCRIPTC or
PATH) with Node islands disabled. Builds with known deferred runtime failures
are rejected; there is no fallback to a Thinpack runtime.
`--native-ffi` supplies a scriptc native FFI manifest. A native build does not
verify application compatibility at runtime.";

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
