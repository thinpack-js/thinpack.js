use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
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
    /// List cached runtime templates.
    Templates,
    /// Manage cross-compilation target link kits (`list`, `add`, `remove`).
    Target(TargetArgs),
    /// List the capability modules supported by this CLI.
    Capabilities,
}

#[derive(Debug, Args)]
pub(crate) struct TargetArgs {
    #[command(subcommand)]
    pub command: TargetCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TargetCommand {
    /// List supported cross-pack targets, aliases, and install status.
    List,
    /// Download and cache a standalone target link kit.
    Add(TargetAddArgs),
    /// Remove a cached target link kit.
    Remove(TargetRemoveArgs),
}

#[derive(Debug, Args)]
pub(crate) struct TargetAddArgs {
    /// Target triple or alias (e.g. `linux-x64`, `darwin-arm64`, `windows-x64`).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,

    /// Fail instead of downloading from the network.
    #[arg(long)]
    pub offline: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetRemoveArgs {
    /// Target triple or alias (e.g. `linux-x64`, `darwin-arm64`, `windows-x64`).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,
}

#[derive(Debug, Args)]
pub(crate) struct CommonArgs {
    /// Entry JavaScript or TypeScript module.
    #[arg(value_name = "entry.js")]
    pub entry: PathBuf,

    /// Additional capability modules to include (comma-delimited, repeatable).
    #[arg(long, value_name = "module[,module...]", value_parser = parse_module_list)]
    pub with: Vec<ModuleList>,

    /// Capability modules to exclude (comma-delimited, repeatable).
    #[arg(long, value_name = "module[,module...]", value_parser = parse_module_list)]
    pub without: Vec<ModuleList>,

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
}

#[derive(Debug, Args)]
#[command(
    after_long_help = "A computed module path with a literal `__dirname` directory packs that \
                       directory's matching files; other computed paths need `--include`."
)]
pub(crate) struct PackArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Output executable path (defaults to the entry file stem).
    #[arg(short = 'o', long, value_name = "output")]
    pub output: Option<PathBuf>,

    /// Pack an additional asset exposed through `node:sea` (`<key>=<path>`).
    #[arg(long = "asset", value_name = "key=path", value_parser = parse_asset)]
    pub assets: Vec<AssetInput>,

    /// Packages allowed to be missing during static analysis (comma-delimited, repeatable).
    #[arg(
        long,
        value_name = "package[,package...]",
        value_parser = parse_module_list
    )]
    pub allow_missing: Vec<ModuleList>,

    /// Payload compression level (`fast` reduces pack time; `max` uses solid Brotli).
    #[arg(long, value_enum, default_value_t = CompressionLevel::Balanced)]
    pub compression: CompressionLevel,

    /// Additional files or directories relative to the project root to pack and analyze.
    #[arg(long, value_name = "path")]
    pub include: Vec<PathBuf>,

    /// Target platform triple or alias (e.g. `linux-x64`, `darwin-arm64`, `windows-x64`).
    #[arg(long, value_name = "target", value_parser = parse_target)]
    pub target: Option<Target>,

    /// Link kit directory for the target (defaults to the adjacent kit, link-kits/<triple>, or cached kit).
    #[arg(long, value_name = "path")]
    pub link_kit: Option<PathBuf>,

    /// Disable automatic downloading of missing cross-target link kits.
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

    /// Arguments forwarded to the executed script after `--`.
    #[arg(last = true, value_name = "args")]
    pub rest: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct WarmCacheArgs {
    /// Path to a packed executable.
    #[arg(value_name = "packed-executable")]
    pub packed: PathBuf,
}

#[derive(Debug)]
pub(crate) struct CommonOptions {
    pub entry: PathBuf,
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub conditions: Vec<String>,
    pub backend: Option<Backend>,
    pub strict: bool,
    pub root: Option<PathBuf>,
}

#[derive(Debug)]
pub(crate) struct PackOptions {
    pub common: CommonOptions,
    pub output: Option<PathBuf>,
    pub assets: Vec<AssetInput>,
    pub allow_missing: Vec<String>,
    pub compression: CompressionLevel,
    pub include: Vec<PathBuf>,
    pub target: Option<Target>,
    pub link_kit: Option<PathBuf>,
    pub offline: bool,
    pub list_capabilities: bool,
    pub no_bytecode_cache: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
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
    fn into_options(self) -> CommonOptions {
        let mut conditions = flatten_lists(self.conditions);
        conditions.sort_unstable();
        conditions.dedup();
        CommonOptions {
            entry: self.entry,
            with: flatten_lists(self.with),
            without: flatten_lists(self.without),
            conditions,
            backend: self.backend,
            strict: self.strict,
            root: self.root,
        }
    }
}

impl PackArgs {
    pub(crate) fn into_options(self) -> PackOptions {
        PackOptions {
            common: self.common.into_options(),
            output: self.output,
            assets: self.assets,
            allow_missing: flatten_lists(self.allow_missing),
            compression: self.compression,
            include: self.include,
            target: self.target,
            link_kit: self.link_kit,
            offline: self.offline,
            list_capabilities: self.list_capabilities,
            no_bytecode_cache: self.no_bytecode_cache,
        }
    }
}

impl RunArgs {
    pub(crate) fn into_parts(self) -> (CommonOptions, Vec<String>) {
        (self.common.into_options(), self.rest)
    }
}

fn flatten_lists(lists: Vec<ModuleList>) -> Vec<String> {
    lists.into_iter().flat_map(|list| list.0).collect()
}

fn parse_asset(value: &str) -> Result<AssetInput, String> {
    let (key, path) = value
        .split_once('=')
        .ok_or_else(|| format!("`--asset` expects <key>=<path>, got `{value}`"))?;
    if key.is_empty() {
        return Err("asset key must not be empty".to_owned());
    }
    if key.starts_with(thinpack_pack::INTERNAL_ASSET_PREFIX) {
        return Err(format!(
            "asset key must not start with the reserved prefix `{}`",
            thinpack_pack::INTERNAL_ASSET_PREFIX
        ));
    }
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
        assert_eq!(options.common.entry, PathBuf::from("app.js"));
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
        assert_eq!(options.compression, CompressionLevel::Max);
        assert_eq!(options.common.backend, Some(Backend::QuickJs));
        assert!(options.common.strict);
        assert!(!options.no_bytecode_cache);
    }

    #[test]
    fn pack_parses_no_bytecode_cache_flag() {
        let cli = parse(&["pack", "app.js", "--no-bytecode-cache"])
            .expect("parse pack --no-bytecode-cache");
        let Command::Pack(args) = cli.command else {
            panic!("expected pack subcommand");
        };
        assert!(args.into_options().no_bytecode_cache);

        for args in [
            ["run", "app.js", "--no-bytecode-cache"],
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
        let (options, rest) = args.into_parts();
        assert_eq!(options.entry, PathBuf::from("app.js"));
        assert_eq!(options.conditions, vec!["alpha", "beta", "custom", "extra"]);
        assert_eq!(rest, Vec::<String>::new());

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
            "--offline",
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
        assert!(options.offline);

        for (alias, expected) in [
            ("linux-x64", "x86_64-unknown-linux-gnu"),
            ("linux-arm64", "aarch64-unknown-linux-gnu"),
            ("linux-x64-musl", "x86_64-unknown-linux-musl"),
            ("darwin-arm64", "aarch64-apple-darwin"),
            ("macos-x64", "x86_64-apple-darwin"),
            ("windows-x64", "x86_64-pc-windows-gnullvm"),
            ("x86_64-pc-windows-msvc", "x86_64-pc-windows-gnullvm"),
        ] {
            let cli = parse(&["pack", "app.js", "--target", alias]).expect("parse target alias");
            let Command::Pack(args) = cli.command else {
                panic!("expected pack subcommand");
            };
            assert_eq!(
                args.into_options().target.map(|target| target.triple),
                Some(expected)
            );
        }

        let cli = parse(&["target", "list"]).expect("parse target list");
        assert!(matches!(
            cli.command,
            Command::Target(TargetArgs {
                command: TargetCommand::List
            })
        ));

        let cli = parse(&["target", "add", "linux-x64", "--offline"]).expect("parse target add");
        let Command::Target(TargetArgs {
            command: TargetCommand::Add(add),
        }) = cli.command
        else {
            panic!("expected target add subcommand");
        };
        assert_eq!(add.target.triple, "x86_64-unknown-linux-gnu");
        assert!(add.offline);

        let cli = parse(&["target", "remove", "darwin-arm64"]).expect("parse target remove");
        let Command::Target(TargetArgs {
            command: TargetCommand::Remove(remove),
        }) = cli.command
        else {
            panic!("expected target remove subcommand");
        };
        assert_eq!(remove.target.triple, "aarch64-apple-darwin");

        let err =
            parse(&["pack", "app.js", "--target", "unknown-target"]).expect_err("unknown target");
        let rendered = err.to_string();
        assert!(
            rendered.contains("unsupported target `unknown-target`"),
            "{rendered}"
        );
        assert!(rendered.contains("x86_64-unknown-linux-gnu"), "{rendered}");
    }

    #[test]
    fn run_forwards_trailing_args_only_after_double_dash() {
        let cli = parse(&["run", "app.js", "--strict", "--", "--flag", "value"]).expect("parse");
        let Command::Run(args) = cli.command else {
            panic!("expected run subcommand");
        };
        let (options, rest) = args.into_parts();
        assert_eq!(options.entry, PathBuf::from("app.js"));
        assert!(options.strict);
        assert_eq!(rest, vec!["--flag", "value"]);

        let err = parse(&["run", "app.js", "unexpected"]).expect_err("must require `--`");
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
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
            ["run", "main.js", "--link-kit", "unused"],
            ["warm-cache", "main.js", "--link-kit", "unused"],
            ["run", "main.js", "--target", "unused"],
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
