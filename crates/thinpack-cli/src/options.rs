use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use thinpack_link::Target;
use thinpack_pack::Backend;

/// Pack a JavaScript/TypeScript entry's module graph and needed built-ins into a single executable.
#[derive(Debug, Parser)]
#[command(
    name = "thinpack",
    version,
    about = "Pack a JavaScript/TypeScript app and its needed Node built-ins into a single executable.",
    after_long_help = "Thinpack finds its link kit beside the installed executable.\n\n\
        `--with` adds built-in capability modules and `--without` removes them from the\n\
        derived set; both accept comma-separated names or repeated flags.\n\
        `--allow-missing` packs without the named missing packages and turns those\n\
        resolution failures into warnings; use it only for dependencies an inactive\n\
        feature branch loads.\n\n\
        By default the project root is the entry package's workspace root (declared by\n\
        `workspaces` in package.json or pnpm-workspace.yaml), or the entry's nearest\n\
        package.json. `--root <path>` selects the project root explicitly; it must be a\n\
        directory containing the entry."
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Pack the entry's module graph and needed built-ins into a single executable.
    Pack(Box<PackArgs>),
    /// Execute an entry directly using a cached runtime template.
    Run(Box<RunArgs>),
    /// Pre-compile a packed executable's modules without running its app code.
    WarmCache(WarmCacheArgs),
    /// Inspect and manage the Thinpack cache.
    Cache(CacheArgs),
    /// Manage cross-compilation target link kits.
    Target(TargetArgs),
    /// List cached runtime templates.
    Templates,
    /// List the capability modules supported by this CLI.
    Capabilities,
}

#[derive(Debug, Args)]
pub(crate) struct CacheArgs {
    #[command(subcommand)]
    pub command: CacheCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CacheCommand {
    /// Print the resolved cache root directory.
    Dir,
    /// Show disk usage breakdown across cache buckets.
    #[command(alias = "status")]
    Info,
    /// Remove stale runtime templates, unused kits, and trim the bytecode cache.
    Prune,
    /// Clear selected or all cache buckets.
    Clean(CacheCleanArgs),
}

#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI clean bucket flags map directly to cache categories"
)]
pub(crate) struct CacheCleanArgs {
    /// Clear cached linked runtime templates.
    #[arg(long)]
    pub templates: bool,

    /// Clear cached `QuickJS` bytecode (`.qbc`) files.
    #[arg(long)]
    pub bytecode: bool,

    /// Clear cached WAMR WebAssembly shared libraries.
    #[arg(long)]
    pub wasm: bool,

    /// Clear all cache buckets.
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetArgs {
    #[command(subcommand)]
    pub command: TargetCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TargetCommand {
    /// List supported targets and whether their link kits are installed.
    List,
    /// Download and install a target's standalone link kit into the cache.
    Add(TargetAddArgs),
    /// Remove a cached target link kit.
    Remove(TargetRemoveArgs),
}

#[derive(Debug, Args)]
pub(crate) struct TargetAddArgs {
    /// Target triple or alias (e.g. linux-x64, darwin-arm64, windows-x64).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,

    /// Refuse network downloads and fail if the target kit is not already cached.
    #[arg(long)]
    pub offline: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetRemoveArgs {
    /// Target triple or alias (e.g. linux-x64, darwin-arm64, windows-x64).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,
}

#[derive(Debug, Args)]
pub(crate) struct CommonArgs {
    /// Additional capability modules to include (comma-delimited, repeatable).
    #[arg(long, value_name = "module[,module...]", value_parser = parse_module_list)]
    pub with: Vec<ModuleList>,

    /// Capability modules to exclude (comma-delimited, repeatable).
    #[arg(long, value_name = "module[,module...]", value_parser = parse_module_list)]
    pub without: Vec<ModuleList>,

    /// Packages allowed to be missing during static analysis (comma-delimited, repeatable).
    #[arg(
        long,
        value_name = "package[,package...]",
        value_parser = parse_module_list
    )]
    pub allow_missing: Vec<ModuleList>,

    /// Custom package exports and imports conditions (comma-delimited, repeatable).
    #[arg(
        short = 'C',
        long,
        value_name = "name[,name...]",
        value_parser = parse_module_list
    )]
    pub conditions: Vec<ModuleList>,

    /// JavaScript runtime backend.
    #[arg(long, value_name = "quickjs", value_parser = parse_backend)]
    pub backend: Option<Backend>,

    /// Turn analyzer warnings about dynamic or unverified imports into errors.
    #[arg(long)]
    pub strict: bool,

    /// Project root directory (defaults to the entry's workspace or package root).
    #[arg(long, value_name = "path")]
    pub root: Option<PathBuf>,

    /// Explicit path to a project configuration file (`thinpack.json` or `package.json`).
    #[arg(long, value_name = "path", conflicts_with = "no_config")]
    pub config: Option<PathBuf>,

    /// Ignore `thinpack.json` and `package.json#thinpack` configuration files.
    #[arg(long, conflicts_with = "config")]
    pub no_config: bool,
}

#[derive(Debug, Args)]
#[command(
    after_long_help = "A computed module path with a literal `__dirname` directory packs that \
                       directory's matching files; other computed paths need `--include`."
)]
pub(crate) struct PackArgs {
    /// Entry JavaScript/TypeScript module or package directory (defaults to config `entry`).
    #[arg(value_name = "entry.js")]
    pub entry: Option<PathBuf>,

    #[command(flatten)]
    pub common: CommonArgs,

    /// Output executable path (defaults to the entry file stem).
    #[arg(short = 'o', long, value_name = "output")]
    pub output: Option<PathBuf>,

    /// Pack an additional asset exposed through `node:sea` (`<key>=<path>`).
    #[arg(long = "asset", value_name = "key=path", value_parser = parse_asset)]
    pub assets: Vec<AssetInput>,

    /// Payload compression level (`fast` reduces pack time; `balanced` is default; `max` uses solid Brotli).
    #[arg(long, value_enum)]
    pub compression: Option<CompressionLevel>,

    /// Additional files, directories, or glob patterns relative to the project root to pack and analyze.
    #[arg(long, value_name = "path")]
    pub include: Vec<PathBuf>,

    /// Target platform triple or alias (e.g. linux-x64, darwin-arm64, windows-x64; defaults to the host).
    #[arg(long, value_name = "target", value_parser = parse_target)]
    pub target: Option<Target>,

    /// Link kit directory for the target (defaults to the adjacent kit, link-kits/<triple>, or cached kit).
    #[arg(long, value_name = "path")]
    pub link_kit: Option<PathBuf>,

    /// Refuse automatic network downloads of missing cross-compilation link kits.
    #[arg(long)]
    pub offline: bool,

    /// Print the derived capability set and exit.
    #[arg(long)]
    pub list_capabilities: bool,

    /// Disable the end-user on-disk bytecode cache for the packed executable.
    #[arg(long)]
    pub no_bytecode_cache: bool,
}

#[derive(Debug, Args)]
pub(crate) struct RunArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Link and run with only the entry's exact derived capability closure instead of the shared dev runtime.
    #[arg(long)]
    pub exact_capabilities: bool,

    /// Entry JavaScript/TypeScript module followed by arguments forwarded to the script.
    #[arg(trailing_var_arg = true, value_name = "entry.js [args...]")]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct WarmCacheArgs {
    /// Path to a packed executable.
    #[arg(value_name = "packed-executable")]
    pub packed: PathBuf,
}

#[derive(Debug)]
pub(crate) struct CommonOptions {
    pub entry: Option<PathBuf>,
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub allow_missing: Vec<String>,
    pub conditions: Vec<String>,
    pub backend: Option<Backend>,
    pub strict: bool,
    pub root: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub no_config: bool,
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "pack options mirror distinct CLI flags directly"
)]
pub(crate) struct PackOptions {
    pub common: CommonOptions,
    pub output: Option<PathBuf>,
    pub assets: Vec<AssetInput>,
    pub compression: Option<CompressionLevel>,
    pub include: Vec<PathBuf>,
    pub target: Option<Target>,
    pub link_kit: Option<PathBuf>,
    pub offline: bool,
    pub list_capabilities: bool,
    pub no_bytecode_cache: bool,
    pub bytecode_cache: bool,
}

impl PackOptions {
    pub(crate) fn compression(&self) -> CompressionLevel {
        self.compression.unwrap_or_default()
    }
}

#[derive(Debug)]
pub(crate) struct RunOptions {
    pub common: CommonOptions,
    pub exact_capabilities: bool,
    pub rest: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CompressionLevel {
    Fast,
    #[default]
    Balanced,
    Max,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AssetInput {
    pub key: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct ModuleList(Vec<String>);

impl CommonArgs {
    fn into_options(self, entry: Option<PathBuf>) -> CommonOptions {
        let mut conditions = flatten_lists(self.conditions);
        conditions.sort_unstable();
        conditions.dedup();
        CommonOptions {
            entry,
            with: flatten_lists(self.with),
            without: flatten_lists(self.without),
            allow_missing: flatten_lists(self.allow_missing),
            conditions,
            backend: self.backend,
            strict: self.strict,
            root: self.root,
            config: self.config,
            no_config: self.no_config,
        }
    }
}

impl PackArgs {
    pub(crate) fn into_options(self) -> PackOptions {
        let bytecode_cache = !self.no_bytecode_cache;
        PackOptions {
            common: self.common.into_options(self.entry),
            output: self.output,
            assets: self.assets,
            compression: self.compression,
            include: self.include,
            target: self.target,
            link_kit: self.link_kit,
            offline: self.offline,
            list_capabilities: self.list_capabilities,
            no_bytecode_cache: self.no_bytecode_cache,
            bytecode_cache,
        }
    }
}

impl RunArgs {
    pub(crate) fn into_options(self) -> RunOptions {
        let mut iter = self.command.into_iter();
        let entry = iter.next().map(PathBuf::from);
        let mut rest: Vec<String> = iter.collect();
        if rest.first().is_some_and(|arg| arg == "--") {
            rest.remove(0);
        }
        RunOptions {
            common: self.common.into_options(entry),
            exact_capabilities: self.exact_capabilities,
            rest,
        }
    }
}

fn flatten_lists(lists: Vec<ModuleList>) -> Vec<String> {
    lists.into_iter().flat_map(|list| list.0).collect()
}

pub(crate) fn validate_asset_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("asset key must not be empty".to_owned());
    }
    if key.starts_with(thinpack_pack::INTERNAL_ASSET_PREFIX) {
        return Err(format!(
            "asset key must not start with the reserved prefix `{}`",
            thinpack_pack::INTERNAL_ASSET_PREFIX
        ));
    }
    Ok(())
}

fn parse_asset(value: &str) -> Result<AssetInput, String> {
    let (key, path) = value
        .split_once('=')
        .ok_or_else(|| format!("`--asset` expects <key>=<path>, got `{value}`"))?;
    validate_asset_key(key)?;
    Ok(AssetInput {
        key: key.to_owned(),
        path: PathBuf::from(path),
    })
}

fn parse_backend(value: &str) -> Result<Backend, String> {
    Backend::parse(value).ok_or_else(|| format!("unknown backend `{value}`; expected quickjs"))
}

fn parse_target(value: &str) -> Result<Target, String> {
    Target::parse(value).ok_or_else(|| Target::unsupported_target_message(value))
}

fn parse_module_list(value: &str) -> Result<ModuleList, String> {
    value
        .split(',')
        .map(str::trim)
        .map(|module| {
            if module.is_empty() {
                Err(format!("contains an empty module name in `{value}`"))
            } else {
                Ok(module.to_owned())
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(ModuleList)
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("thinpack").chain(args.iter().copied()))
    }

    #[test]
    fn pack_normalizes_conditions_and_parses_equals_flags() {
        let cli = parse(&[
            "pack",
            "app.js",
            "--output=out.bin",
            "--asset=cfg=config.json",
            "--with=fs,path",
            "--with",
            "os",
            "--conditions=workerd,browser,workerd",
            "--compression=max",
            "--backend=quickjs",
            "--root=packages/app",
            "--strict",
        ])
        .expect("parse pack");

        let Command::Pack(args) = cli.command else {
            panic!("expected pack subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(options.output, Some(PathBuf::from("out.bin")));
        assert_eq!(options.target, None);
        assert_eq!(options.link_kit, None);
        assert_eq!(options.common.root, Some(PathBuf::from("packages/app")));
        assert_eq!(
            options.assets,
            vec![AssetInput {
                key: "cfg".to_owned(),
                path: PathBuf::from("config.json"),
            }]
        );
        assert_eq!(options.common.with, vec!["fs", "path", "os"]);
        assert_eq!(options.common.conditions, vec!["browser", "workerd"]);
        assert_eq!(options.compression(), CompressionLevel::Max);
        assert_eq!(options.common.backend, Some(Backend::QuickJs));
        assert!(options.common.strict);
        assert!(!options.no_bytecode_cache);
        assert!(options.bytecode_cache);
    }

    #[test]
    fn pack_parses_no_bytecode_cache_flag() {
        let cli = parse(&["pack", "app.js", "--no-bytecode-cache"])
            .expect("parse pack --no-bytecode-cache");
        let Command::Pack(args) = cli.command else {
            panic!("expected pack subcommand");
        };
        let options = args.into_options();
        assert!(options.no_bytecode_cache);
        assert!(!options.bytecode_cache);

        for args in [
            ["run", "--no-bytecode-cache", "app.js"],
            ["warm-cache", "app", "--no-bytecode-cache"],
        ] {
            let err = parse(&args).expect_err(&format!("accepted {args:?}"));
            assert_eq!(err.kind(), ErrorKind::UnknownArgument);
        }

        let help = parse(&["pack", "--help"]).expect_err("pack help");
        assert!(help.to_string().contains("--no-bytecode-cache"), "{help}");
    }

    #[test]
    fn conditions_accepts_short_c_and_repeatable_forms() {
        let cli = parse(&[
            "run",
            "-C",
            "custom",
            "-C=extra",
            "--conditions",
            "alpha",
            "--conditions=beta",
            "app.js",
        ])
        .expect("parse run conditions");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(
            options.common.conditions,
            vec!["alpha", "beta", "custom", "extra"]
        );
        assert_eq!(options.rest, Vec::<String>::new());

        let cli =
            parse(&["pack", "app.js", "-C", "custom", "-C", "custom"]).expect("parse pack -C");
        let Command::Pack(args) = cli.command else {
            panic!("expected pack subcommand");
        };
        assert_eq!(args.into_options().common.conditions, vec!["custom"]);
    }

    #[test]
    fn pack_parses_target_and_link_kit_options() {
        let cli = parse(&[
            "pack",
            "app.js",
            "--target",
            "aarch64-apple-darwin",
            "--link-kit",
            "kits/macos",
        ])
        .expect("parse cross target");
        let Command::Pack(args) = cli.command else {
            panic!("expected pack subcommand");
        };
        let options = args.into_options();
        assert_eq!(
            options.target.map(|target| target.triple),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(options.link_kit, Some(PathBuf::from("kits/macos")));

        let err =
            parse(&["pack", "app.js", "--target", "unknown-target"]).expect_err("unknown target");
        let rendered = err.to_string();
        assert!(
            rendered.contains("unsupported target `unknown-target`"),
            "{rendered}"
        );
        assert!(rendered.contains("x86_64-unknown-linux-gnu"), "{rendered}");
        assert!(rendered.contains("linux-x64"), "{rendered}");

        for (alias, expected) in [
            ("linux-x64", "x86_64-unknown-linux-gnu"),
            ("linux-arm64", "aarch64-unknown-linux-gnu"),
            ("linux-x64-musl", "x86_64-unknown-linux-musl"),
            ("darwin-arm64", "aarch64-apple-darwin"),
            ("macos-x64", "x86_64-apple-darwin"),
            ("windows-x64", "x86_64-pc-windows-gnullvm"),
            ("x86_64-pc-windows-msvc", "x86_64-pc-windows-gnullvm"),
        ] {
            let cli = parse(&["pack", "app.js", "--target", alias, "--offline"])
                .expect("parse target alias");
            let Command::Pack(args) = cli.command else {
                panic!("expected pack subcommand");
            };
            let options = args.into_options();
            assert_eq!(options.target.map(|t| t.triple), Some(expected));
            assert!(options.offline);
        }

        assert!(matches!(
            parse(&["target", "list"]).expect("target list").command,
            Command::Target(TargetArgs {
                command: TargetCommand::List
            })
        ));
        let Command::Target(TargetArgs {
            command: TargetCommand::Add(add),
        }) = parse(&["target", "add", "darwin-arm64", "--offline"])
            .expect("target add")
            .command
        else {
            panic!("expected target add");
        };
        assert_eq!(add.target.triple, "aarch64-apple-darwin");
        assert!(add.offline);

        let Command::Target(TargetArgs {
            command: TargetCommand::Remove(remove),
        }) = parse(&["target", "remove", "windows-x64"])
            .expect("target remove")
            .command
        else {
            panic!("expected target remove");
        };
        assert_eq!(remove.target.triple, "x86_64-pc-windows-gnullvm");
    }

    #[test]
    fn run_forwards_trailing_args_with_or_without_double_dash() {
        // Thinpack flags go before `<entry>`; explicit `--` right after `<entry>` is stripped.
        let cli = parse(&["run", "--strict", "app.js", "--", "--flag", "value"]).expect("parse");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert!(options.common.strict);
        assert_eq!(options.rest, vec!["--flag", "value"]);

        // Trailing positional + hyphen script arguments work without `--`,
        // including flags that share names with thinpack flags.
        let cli = parse(&["run", "app.js", "foo", "--bar", "--strict", "--baz=1"])
            .expect("parse trailing");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert!(!options.common.strict);
        assert_eq!(options.rest, vec!["foo", "--bar", "--strict", "--baz=1"]);

        // EVERY flag after `<entry>` — including `--help`, `--strict`, `--root`, `--config`,
        // `-C`, and `--allow-missing` — forwards verbatim to the script.
        let cli = parse(&[
            "run", "app.js", "--help", "--config", "foo.yml", "--root", "/tmp", "--strict", "-C",
            "/dir",
        ])
        .expect("parse script flags matching thinpack flags");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert!(!options.common.strict);
        assert_eq!(options.common.config, None);
        assert_eq!(options.common.root, None);
        assert_eq!(options.common.conditions, Vec::<String>::new());
        assert_eq!(
            options.rest,
            vec![
                "--help", "--config", "foo.yml", "--root", "/tmp", "--strict", "-C", "/dir"
            ]
        );

        // Thinpack flags before `<entry>` + trailing args without `--`.
        let cli = parse(&[
            "run",
            "--allow-missing",
            "optional-dep",
            "--exact-capabilities",
            "--with",
            "fs",
            "--conditions",
            "custom",
            "app.js",
            "serve",
            "--port",
            "8080",
        ])
        .expect("parse run flags + trailing args");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(options.common.allow_missing, vec!["optional-dep"]);
        assert_eq!(options.common.with, vec!["fs"]);
        assert_eq!(options.common.conditions, vec!["custom"]);
        assert!(options.exact_capabilities);
        assert_eq!(options.rest, vec!["serve", "--port", "8080"]);

        // `thinpack run --help` before `<entry>` still displays thinpack help.
        assert_eq!(
            parse(&["run", "--help"]).expect_err("run help").kind(),
            ErrorKind::DisplayHelp
        );
    }

    #[test]
    fn config_and_cache_subcommands_parse_cleanly() {
        let cli = parse(&["pack", "--config", "custom.json"]).expect("parse pack --config");
        let Command::Pack(args) = cli.command else {
            panic!("expected pack");
        };
        let options = args.into_options();
        assert_eq!(options.common.entry, None);
        assert_eq!(options.common.config, Some(PathBuf::from("custom.json")));
        assert!(!options.common.no_config);

        let err = parse(&["pack", "--config", "a.json", "--no-config"])
            .expect_err("--config and --no-config must conflict");
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict);

        assert!(matches!(
            parse(&["cache", "dir"]).expect("cache dir").command,
            Command::Cache(CacheArgs {
                command: CacheCommand::Dir
            })
        ));
        assert!(matches!(
            parse(&["cache", "info"]).expect("cache info").command,
            Command::Cache(CacheArgs {
                command: CacheCommand::Info
            })
        ));
        assert!(matches!(
            parse(&["cache", "status"]).expect("cache status").command,
            Command::Cache(CacheArgs {
                command: CacheCommand::Info
            })
        ));
        assert!(matches!(
            parse(&["cache", "prune"]).expect("cache prune").command,
            Command::Cache(CacheArgs {
                command: CacheCommand::Prune
            })
        ));
        let Command::Cache(CacheArgs {
            command: CacheCommand::Clean(clean),
        }) = parse(&["cache", "clean", "--templates", "--bytecode"])
            .expect("cache clean")
            .command
        else {
            panic!("expected cache clean");
        };
        assert!(clean.templates && clean.bytecode && !clean.wasm && !clean.all);
    }

    #[test]
    fn unit_subcommands_reject_trailing_arguments() {
        for subcommand in ["templates", "capabilities"] {
            let err = parse(&[subcommand, "extra"]).expect_err("must reject trailing arg");
            assert_eq!(err.kind(), ErrorKind::UnknownArgument);
        }
    }

    #[test]
    fn validates_empty_module_names_and_asset_syntax() {
        let err = parse(&["pack", "app.js", "--with", "dns,,os"]).expect_err("empty module");
        let rendered = err.to_string();
        assert!(rendered.contains("--with"), "{rendered}");
        assert!(rendered.contains("empty module name"), "{rendered}");
        assert!(rendered.contains("dns,,os"), "{rendered}");

        let err =
            parse(&["pack", "app.js", "--without", ",dns"]).expect_err("leading empty module");
        let rendered = err.to_string();
        assert!(rendered.contains("--without"), "{rendered}");
        assert!(rendered.contains("empty module name"), "{rendered}");
        assert!(rendered.contains(",dns"), "{rendered}");

        let err = parse(&["pack", "app.js", "--backend", "jsc"]).expect_err("unknown backend");
        assert!(
            err.to_string()
                .contains("unknown backend `jsc`; expected quickjs"),
            "{err}"
        );

        let err = parse(&["pack", "app.js", "--asset", "missing-equals"]).expect_err("bad asset");
        assert!(err.to_string().contains("<key>=<path>"));

        let err = parse(&["pack", "app.js", "--asset", "=file.txt"]).expect_err("empty key");
        assert!(err.to_string().contains("asset key must not be empty"));
    }

    #[test]
    fn removed_pack_overrides_are_rejected() {
        let err = parse(&["pack", "main.js", "--template", "thinpack-rt"])
            .expect_err("accepted --template");
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
        let rendered = err.to_string();
        assert!(
            rendered.contains("unexpected argument '--template'"),
            "{rendered}"
        );

        for args in [
            ["run", "--link-kit", "unused", "main.js"],
            ["warm-cache", "main.js", "--link-kit", "unused"],
            ["run", "--target", "unused", "main.js"],
            ["warm-cache", "main.js", "--target", "unused"],
        ] {
            let err = parse(&args).expect_err(&format!("accepted {args:?}"));
            assert_eq!(err.kind(), ErrorKind::UnknownArgument);
            let rendered = err.to_string();
            assert!(rendered.contains("unexpected argument"), "{rendered}");
        }
    }

    #[test]
    fn help_and_version_report_display_error_kinds() {
        let help = parse(&["--help"]).expect_err("help");
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        let rendered = help.to_string();
        assert!(
            rendered
                .contains("`--with` adds built-in capability modules and `--without` removes them"),
            "{rendered}"
        );
        assert!(
            rendered.contains("`--allow-missing` packs without the named missing packages"),
            "{rendered}"
        );
        assert!(
            rendered.contains("`--root <path>` selects the project root explicitly"),
            "{rendered}"
        );
        assert_eq!(
            parse(&["pack", "--help"]).expect_err("pack help").kind(),
            ErrorKind::DisplayHelp
        );
        assert_eq!(
            parse(&["--version"]).expect_err("version").kind(),
            ErrorKind::DisplayVersion
        );
        assert_eq!(
            parse(&[]).expect_err("no args").kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }
}
