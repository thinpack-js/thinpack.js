use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use thinpack_link::Target;

/// Pack a JavaScript entry's module graph and needed built-ins into a single executable.
#[derive(Debug, Parser)]
#[command(
    name = "thinpack",
    version,
    about = "Pack a JavaScript app and its needed Node built-ins into a single executable.",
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
    /// Run an entry and record dynamically loaded modules, assets, and capabilities into a trace manifest.
    Trace(Box<TraceArgs>),
    /// Pre-compile a packed executable's modules without running its app code.
    WarmCache(WarmCacheArgs),
    /// Inspect and manage the Thinpack cache.
    Cache(CacheArgs),
    /// Manage cross-compilation target link kits.
    Target(TargetArgs),
    /// List cached runtime templates.
    Templates(TemplatesArgs),
    /// List the capability modules supported by this CLI.
    Capabilities(CapabilitiesArgs),
}

#[derive(Debug, Default, Args)]
pub(crate) struct TemplatesArgs {
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Default, Args)]
pub(crate) struct CapabilitiesArgs {
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct CacheArgs {
    #[command(subcommand)]
    pub command: CacheCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CacheCommand {
    /// Print the resolved cache root directory.
    Dir(CacheDirArgs),
    /// Show disk usage breakdown across cache buckets.
    #[command(alias = "status")]
    Info(CacheInfoArgs),
    /// Remove stale runtime templates, unused kits, and LRU-trim templates and bytecode caches.
    Prune(CachePruneArgs),
    /// Clear selected or all cache buckets.
    Clean(CacheCleanArgs),
}

#[derive(Debug, Default, Args)]
pub(crate) struct CacheDirArgs {
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Default, Args)]
pub(crate) struct CacheInfoArgs {
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Default, Args)]
pub(crate) struct CachePruneArgs {
    /// Maximum number of current-version runtime templates to retain (0 = unlimited; default: `THINPACK_TEMPLATE_CACHE_MAX_ENTRIES` or 16).
    #[arg(long = "max-templates", value_name = "count")]
    pub templates: Option<usize>,
    /// Maximum total size in MiB for cached runtime templates (0 = unlimited; default: `THINPACK_TEMPLATE_CACHE_MAX_MB` or 128).
    #[arg(long = "max-template-mb", value_name = "mib")]
    pub template_mb: Option<u64>,
    /// Maximum total size in MiB for `.qbc` bytecode files (default: `THINPACK_BC_CACHE_MAX_MB` or 64).
    #[arg(long = "max-bytecode-mb", value_name = "mib")]
    pub bytecode_mb: Option<u64>,
    /// Suppress non-error output.
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Default, Args)]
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
    /// Clear downloaded standalone cross-compilation link kits.
    #[arg(long)]
    pub kits: bool,
    /// Clear release distributions cached by the npm launcher.
    #[arg(long)]
    pub launcher: bool,
    /// Clear all cache buckets.
    #[arg(long)]
    pub all: bool,
    /// Suppress non-error output.
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetArgs {
    #[command(subcommand)]
    pub command: TargetCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TargetCommand {
    /// List supported targets and whether their link kits are installed.
    List(TargetListArgs),
    /// Download and install a target's standalone link kit into the cache.
    Add(TargetAddArgs),
    /// Remove a cached target link kit.
    Remove(TargetRemoveArgs),
}

#[derive(Debug, Default, Args)]
pub(crate) struct TargetListArgs {
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetAddArgs {
    /// Target triple or alias (e.g. linux-x64, darwin-arm64, windows-x64).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,
    /// Refuse network downloads and fail if the target kit is not already cached.
    #[arg(long)]
    pub offline: bool,
    /// Suppress non-error output.
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TargetRemoveArgs {
    /// Target triple or alias (e.g. linux-x64, darwin-arm64, windows-x64).
    #[arg(value_name = "target", value_parser = parse_target)]
    pub target: Target,
    /// Suppress non-error output.
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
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
    #[arg(long, value_name = "package[,package...]", value_parser = parse_module_list)]
    pub allow_missing: Vec<ModuleList>,
    /// Custom package exports and imports conditions (comma-delimited, repeatable).
    #[arg(short = 'C', long, value_name = "name[,name...]", value_parser = parse_module_list)]
    pub conditions: Vec<ModuleList>,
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
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI pack flags map directly to clap booleans"
)]
#[command(
    after_long_help = "A computed module path with a literal `__dirname` directory packs that \
                       directory's matching files; other computed paths need `--include`."
)]
pub(crate) struct PackArgs {
    /// Entry JavaScript module or package directory (defaults to config `entry`).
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
    /// Apply a trace manifest generated by `thinpack trace` (repeatable).
    #[arg(long = "trace-file", value_name = "path")]
    pub trace_files: Vec<PathBuf>,
    /// Target platform triple or alias (e.g. linux-x64, darwin-arm64, windows-x64; defaults to the host).
    #[arg(long, value_name = "target", value_parser = parse_target)]
    pub target: Option<Target>,
    /// Link kit directory for the target (defaults to the adjacent kit, link-kits/<triple>, or cached kit).
    #[arg(long, value_name = "path")]
    pub link_kit: Option<PathBuf>,
    /// Refuse automatic network downloads of missing cross-compilation link kits.
    #[arg(long)]
    pub offline: bool,
    /// Include all built-in capabilities (skip static capability pruning) for zero run/pack divergence.
    #[arg(long)]
    pub full: bool,
    /// Print the derived capability set and exit.
    #[arg(long)]
    pub list_capabilities: bool,
    /// Print all packed files with provenance and exit.
    #[arg(long)]
    pub list_files: bool,
    /// Explain why matching files or capabilities are included and exit.
    #[arg(long, value_name = "path-or-capability")]
    pub explain: Option<String>,
    /// Enable the end-user on-disk `.qbc` bytecode cache for the packed executable.
    #[arg(long, conflicts_with = "no_bytecode_cache")]
    pub bytecode_cache: bool,
    /// Disable the end-user on-disk bytecode cache for the packed executable (default).
    #[arg(long, conflicts_with = "bytecode_cache")]
    pub no_bytecode_cache: bool,
    /// Embed precompiled `QuickJS` bytecode in the packed payload
    /// (enabled by default for `fast`/`balanced` compression; off for `max`).
    #[arg(long, conflicts_with = "no_precompile")]
    pub precompile: bool,
    /// Skip pack-time `QuickJS` bytecode precompilation and pack source only.
    #[arg(long, conflicts_with = "precompile")]
    pub no_precompile: bool,
    /// Suppress progress, warnings, and human summary output.
    #[arg(short = 'q', long, conflicts_with = "verbose")]
    pub quiet: bool,
    /// Print extra diagnostic details on stderr.
    #[arg(short = 'v', long, conflicts_with = "quiet")]
    pub verbose: bool,
    /// Output machine-readable JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum InputType {
    Module,
    Commonjs,
}

impl InputType {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Commonjs => "commonjs",
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct RunArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Link and run with only the entry's exact derived capability closure instead of the shared dev runtime.
    #[arg(long)]
    pub exact_capabilities: bool,
    /// Trace this run and report any runtime files or capabilities missed by static pack analysis.
    #[arg(long)]
    pub check_pack: bool,
    /// Evaluate inline JavaScript code instead of a script file.
    #[arg(short = 'e', long, value_name = "code", conflicts_with = "print")]
    pub eval: Option<String>,
    /// Evaluate inline JavaScript code and print the result.
    #[arg(short = 'p', long, value_name = "code", conflicts_with = "eval")]
    pub print: Option<String>,
    /// Module format for `-e`/`-p`/stdin (`module` or `commonjs`).
    #[arg(long = "input-type", value_name = "type", value_enum)]
    pub input_type: Option<InputType>,
    /// Entry JavaScript module (or `-` for stdin) followed by arguments forwarded to the script.
    #[arg(trailing_var_arg = true, value_name = "entry.js [args...]")]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct TraceArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Output path for the generated trace manifest JSON.
    #[arg(
        short = 'o',
        long,
        value_name = "path",
        default_value = "thinpack.trace.json"
    )]
    pub output: PathBuf,
    /// Merge newly traced entries into an existing output trace file instead of overwriting it.
    #[arg(long)]
    pub merge: bool,
    /// Entry JavaScript module followed by arguments forwarded to the script.
    #[arg(trailing_var_arg = true, value_name = "entry.js [args...]")]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct WarmCacheArgs {
    /// Path to a packed executable.
    #[arg(value_name = "packed-executable")]
    pub packed: PathBuf,
    /// Suppress non-error progress output.
    #[arg(short = 'q', long, conflicts_with = "verbose")]
    pub quiet: bool,
    /// Print extra diagnostic details on stderr.
    #[arg(short = 'v', long, conflicts_with = "quiet")]
    pub verbose: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CommonOptions {
    pub entry: Option<PathBuf>,
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub allow_missing: Vec<String>,
    pub conditions: Vec<String>,
    pub strict: bool,
    pub root: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub no_config: bool,
}

#[derive(Debug, Default)]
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
    pub trace_files: Vec<PathBuf>,
    pub target: Option<Target>,
    pub link_kit: Option<PathBuf>,
    pub offline: bool,
    pub full: bool,
    pub list_capabilities: bool,
    pub list_files: bool,
    pub explain: Option<String>,
    pub bytecode_cache: bool,
    pub bytecode_cache_explicit: bool,
    pub precompile: Option<bool>,
    pub quiet: bool,
    pub verbose: bool,
    pub json: bool,
}

impl PackOptions {
    pub(crate) fn compression(&self) -> CompressionLevel {
        self.compression.unwrap_or_default()
    }

    pub(crate) fn should_precompile(&self) -> bool {
        self.precompile
            .unwrap_or_else(|| self.compression() != CompressionLevel::Max)
    }
}

#[derive(Debug)]
pub(crate) struct RunOptions {
    pub common: CommonOptions,
    pub exact_capabilities: bool,
    pub check_pack: bool,
    pub eval: Option<String>,
    pub print: Option<String>,
    pub input_type: Option<InputType>,
    pub stdin: bool,
    pub rest: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct TraceOptions {
    pub common: CommonOptions,
    pub output: PathBuf,
    pub merge: bool,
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
            strict: self.strict,
            root: self.root,
            config: self.config,
            no_config: self.no_config,
        }
    }
}

impl PackArgs {
    pub(crate) fn into_options(self) -> PackOptions {
        PackOptions {
            common: self.common.into_options(self.entry),
            output: self.output,
            assets: self.assets,
            compression: self.compression,
            include: self.include,
            trace_files: self.trace_files,
            target: self.target,
            link_kit: self.link_kit,
            offline: self.offline,
            full: self.full,
            list_capabilities: self.list_capabilities,
            list_files: self.list_files,
            explain: self.explain,
            bytecode_cache: self.bytecode_cache,
            bytecode_cache_explicit: self.bytecode_cache || self.no_bytecode_cache,
            precompile: if self.precompile {
                Some(true)
            } else if self.no_precompile {
                Some(false)
            } else {
                None
            },
            quiet: self.quiet,
            verbose: self.verbose,
            json: self.json,
        }
    }
}

impl RunArgs {
    pub(crate) fn into_options(self) -> RunOptions {
        let mut iter = self.command.into_iter();
        let (entry, stdin) = if self.eval.is_some() || self.print.is_some() {
            (None, false)
        } else {
            match iter.next() {
                Some(arg) if arg == "-" => (None, true),
                Some(arg) => (Some(PathBuf::from(arg)), false),
                None => (None, false),
            }
        };
        let mut rest: Vec<String> = iter.collect();
        if rest.first().is_some_and(|arg| arg == "--") {
            rest.remove(0);
        }
        RunOptions {
            common: self.common.into_options(entry),
            exact_capabilities: self.exact_capabilities,
            check_pack: self.check_pack,
            eval: self.eval,
            print: self.print,
            input_type: self.input_type,
            stdin,
            rest,
        }
    }
}

impl TraceArgs {
    pub(crate) fn into_options(self) -> TraceOptions {
        let mut iter = self.command.into_iter();
        let entry = iter.next().map(PathBuf::from);
        let mut rest: Vec<String> = iter.collect();
        if rest.first().is_some_and(|arg| arg == "--") {
            rest.remove(0);
        }
        TraceOptions {
            common: self.common.into_options(entry),
            output: self.output,
            merge: self.merge,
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

fn parse_target(value: &str) -> Result<Target, String> {
    Target::parse(value).ok_or_else(|| Target::unsupported_target_message(value))
}

fn parse_module_list(value: &str) -> Result<ModuleList, String> {
    value
        .split(',')
        .map(str::trim)
        .map(|m| {
            if m.is_empty() {
                Err(format!("contains an empty module name in `{value}`"))
            } else {
                Ok(m.to_owned())
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(ModuleList)
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn parse(cmd: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("thinpack").chain(cmd.split_whitespace()))
    }

    fn parse_pack(cmd: &str) -> PackOptions {
        let Command::Pack(p) = parse(cmd).expect(cmd).command else {
            panic!("expected pack")
        };
        p.into_options()
    }

    fn parse_run(cmd: &str) -> RunOptions {
        let Command::Run(r) = parse(cmd).expect(cmd).command else {
            panic!("expected run")
        };
        r.into_options()
    }

    fn parse_trace(cmd: &str) -> TraceOptions {
        let Command::Trace(t) = parse(cmd).expect(cmd).command else {
            panic!("expected trace")
        };
        t.into_options()
    }

    #[test]
    fn pack_normalizes_conditions_and_parses_equals_flags() {
        let o = parse_pack(
            "pack app.js --output=out.bin --asset=cfg=config.json --with=fs,path --with os \
             --conditions=workerd,browser,workerd --compression=max --full \
             --root=packages/app --strict",
        );
        assert_eq!(o.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(o.output, Some(PathBuf::from("out.bin")));
        assert_eq!((o.target, o.link_kit.as_ref()), (None, None));
        assert_eq!(o.common.root, Some(PathBuf::from("packages/app")));
        assert_eq!(
            o.assets,
            vec![AssetInput {
                key: "cfg".into(),
                path: PathBuf::from("config.json")
            }]
        );
        assert_eq!(o.common.with, vec!["fs", "path", "os"]);
        assert_eq!(o.common.conditions, vec!["browser", "workerd"]);
        assert_eq!(o.compression(), CompressionLevel::Max);
        assert!(
            o.common.strict
                && o.full
                && !o.bytecode_cache
                && !o.bytecode_cache_explicit
                && !o.should_precompile()
        );
    }

    #[test]
    fn pack_parses_bytecode_cache_and_precompile_flags() {
        let default_pack = parse_pack("pack app.js");
        assert!(
            !default_pack.bytecode_cache
                && !default_pack.bytecode_cache_explicit
                && default_pack.precompile.is_none()
                && default_pack.should_precompile()
        );

        let opt_in = parse_pack("pack app.js --bytecode-cache");
        assert!(opt_in.bytecode_cache && opt_in.bytecode_cache_explicit);

        let opt_out = parse_pack("pack app.js --no-bytecode-cache");
        assert!(!opt_out.bytecode_cache && opt_out.bytecode_cache_explicit);

        let max_default = parse_pack("pack app.js --compression max");
        assert!(!max_default.should_precompile());
        let max_precompile = parse_pack("pack app.js --compression max --precompile");
        assert!(max_precompile.precompile == Some(true) && max_precompile.should_precompile());
        let no_precompile = parse_pack("pack app.js --no-precompile");
        assert!(no_precompile.precompile == Some(false) && !no_precompile.should_precompile());

        for cmd in [
            "pack app.js --bytecode-cache --no-bytecode-cache",
            "pack app.js --precompile --no-precompile",
        ] {
            assert_eq!(
                parse(cmd).expect_err(cmd).kind(),
                ErrorKind::ArgumentConflict
            );
        }
        for cmd in [
            "run --no-bytecode-cache app.js",
            "run --bytecode-cache app.js",
            "warm-cache app --no-bytecode-cache",
        ] {
            assert_eq!(
                parse(cmd).expect_err(cmd).kind(),
                ErrorKind::UnknownArgument
            );
        }
        let help = parse("pack --help").expect_err("help").to_string();
        assert!(help.contains("--bytecode-cache"), "{help}");
        assert!(help.contains("--no-bytecode-cache"), "{help}");
        assert!(help.contains("--precompile"), "{help}");
        assert!(help.contains("--no-precompile"), "{help}");
    }

    #[test]
    fn conditions_accepts_short_c_and_repeatable_forms() {
        let r = parse_run("run -C custom -C=extra --conditions alpha --conditions=beta app.js");
        assert_eq!(r.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(
            r.common.conditions,
            vec!["alpha", "beta", "custom", "extra"]
        );
        assert_eq!(r.rest, Vec::<String>::new());

        assert_eq!(
            parse_pack("pack app.js -C custom -C custom")
                .common
                .conditions,
            vec!["custom"]
        );
    }

    #[test]
    fn pack_parses_target_and_link_kit_options() {
        let o = parse_pack("pack app.js --target aarch64-apple-darwin --link-kit kits/macos");
        assert_eq!(o.target.map(|t| t.triple), Some("aarch64-apple-darwin"));
        assert_eq!(o.link_kit, Some(PathBuf::from("kits/macos")));

        let msg = parse("pack app.js --target unknown-target")
            .expect_err("bad target")
            .to_string();
        assert!(
            msg.contains("unsupported target `unknown-target`")
                && msg.contains("x86_64-unknown-linux-gnu")
                && msg.contains("linux-x64")
        );

        for (alias, expected) in [
            ("linux-x64", "x86_64-unknown-linux-gnu"),
            ("linux-arm64", "aarch64-unknown-linux-gnu"),
            ("linux-x64-musl", "x86_64-unknown-linux-musl"),
            ("darwin-arm64", "aarch64-apple-darwin"),
            ("macos-x64", "x86_64-apple-darwin"),
            ("windows-x64", "x86_64-pc-windows-gnullvm"),
        ] {
            let o = parse_pack(&format!("pack app.js --target {alias} --offline"));
            assert_eq!(o.target.map(|t| t.triple), Some(expected));
            assert!(o.offline);
        }

        let msvc_err = parse("pack app.js --target x86_64-pc-windows-msvc")
            .expect_err("msvc target must not silently alias gnullvm")
            .to_string();
        assert!(
            msvc_err.contains("x86_64-pc-windows-gnullvm") && msvc_err.contains("windows-x64"),
            "{msvc_err}"
        );

        assert!(matches!(
            parse("target list").unwrap().command,
            Command::Target(TargetArgs {
                command: TargetCommand::List(_)
            })
        ));
        let Command::Target(TargetArgs {
            command: TargetCommand::Add(add),
        }) = parse("target add darwin-arm64 --offline").unwrap().command
        else {
            panic!("expected target add");
        };
        assert_eq!(
            (add.target.triple, add.offline),
            ("aarch64-apple-darwin", true)
        );
        let Command::Target(TargetArgs {
            command: TargetCommand::Remove(rm),
        }) = parse("target remove windows-x64").unwrap().command
        else {
            panic!("expected target remove");
        };
        assert_eq!(rm.target.triple, "x86_64-pc-windows-gnullvm");
    }

    #[test]
    fn run_forwards_trailing_args_with_or_without_double_dash() {
        let a = parse_run("run --strict app.js -- --flag value");
        assert!(
            a.common.entry == Some(PathBuf::from("app.js"))
                && a.common.strict
                && a.rest == ["--flag", "value"]
        );

        let b = parse_run("run app.js foo --bar --strict --baz=1");
        assert!(!b.common.strict && b.rest == ["foo", "--bar", "--strict", "--baz=1"]);

        // Every flag after `<entry>` — including flags matching thinpack options — forwards verbatim.
        let c = parse_run("run app.js --help --config foo.yml --root /tmp --strict -C /dir");
        assert!(
            !c.common.strict
                && c.common.config.is_none()
                && c.common.root.is_none()
                && c.common.conditions.is_empty()
        );
        assert_eq!(
            c.rest,
            [
                "--help", "--config", "foo.yml", "--root", "/tmp", "--strict", "-C", "/dir"
            ]
        );

        let d = parse_run(
            "run --allow-missing optional-dep --exact-capabilities --with fs --conditions custom app.js serve --port 8080",
        );
        assert!(
            d.common.entry == Some("app.js".into())
                && d.common.allow_missing == ["optional-dep"]
                && d.common.with == ["fs"]
                && d.common.conditions == ["custom"]
                && d.exact_capabilities
                && d.rest == ["serve", "--port", "8080"]
        );

        assert_eq!(
            parse("run --help").expect_err("help").kind(),
            ErrorKind::DisplayHelp
        );

        let eval_cmd = parse_run("run -e console.log(1) -- arg1 --flag");
        assert!(
            eval_cmd.common.entry.is_none()
                && !eval_cmd.stdin
                && eval_cmd.eval.as_deref() == Some("console.log(1)")
                && eval_cmd.print.is_none()
                && eval_cmd.rest == ["arg1", "--flag"]
        );

        let print_cmd = parse_run("run --input-type=module -p 1+2");
        assert!(
            print_cmd.common.entry.is_none()
                && !print_cmd.stdin
                && print_cmd.eval.is_none()
                && print_cmd.print.as_deref() == Some("1+2")
                && print_cmd.input_type == Some(InputType::Module)
        );

        let stdin_cmd = parse_run("run --input-type commonjs - arg1");
        assert!(
            stdin_cmd.common.entry.is_none()
                && stdin_cmd.stdin
                && stdin_cmd.input_type == Some(InputType::Commonjs)
                && stdin_cmd.rest == ["arg1"]
        );

        // Flags after an explicit entry still forward verbatim to the script.
        let fwd = parse_run("run app.js -e user-arg -p user-print --input-type=raw");
        assert!(
            fwd.common.entry == Some(PathBuf::from("app.js"))
                && fwd.eval.is_none()
                && fwd.print.is_none()
                && fwd.input_type.is_none()
                && fwd.rest == ["-e", "user-arg", "-p", "user-print", "--input-type=raw"]
        );

        assert_eq!(
            parse("run -e 1 -p 2")
                .expect_err("eval/print conflict")
                .kind(),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn config_and_cache_subcommands_parse_cleanly() {
        let p = parse_pack("pack --config custom.json");
        assert_eq!(
            (p.common.entry, p.common.config, p.common.no_config),
            (None, Some("custom.json".into()), false)
        );
        assert_eq!(
            parse("pack --config a.json --no-config")
                .expect_err("conflict")
                .kind(),
            ErrorKind::ArgumentConflict
        );

        for (cmd, want) in [
            ("cache dir", "dir"),
            ("cache info", "info"),
            ("cache status", "info"),
            ("cache prune", "prune"),
        ] {
            let Command::Cache(CacheArgs { command }) = parse(cmd).unwrap().command else {
                panic!("cache")
            };
            let got = match command {
                CacheCommand::Dir(_) => "dir",
                CacheCommand::Info(_) => "info",
                CacheCommand::Prune(_) => "prune",
                CacheCommand::Clean(_) => "clean",
            };
            assert_eq!(got, want);
        }
        let Command::Cache(CacheArgs {
            command: CacheCommand::Prune(prune),
        }) = parse("cache prune --max-templates 8 --max-template-mb 64 --max-bytecode-mb 32")
            .unwrap()
            .command
        else {
            panic!("cache prune with limits");
        };
        assert_eq!(
            (prune.templates, prune.template_mb, prune.bytecode_mb),
            (Some(8), Some(64), Some(32))
        );
        let Command::Cache(CacheArgs {
            command: CacheCommand::Clean(c),
        }) = parse("cache clean --templates --bytecode").unwrap().command
        else {
            panic!("cache clean");
        };
        assert!(c.templates && c.bytecode && !c.wasm && !c.kits && !c.launcher && !c.all);

        let Command::Cache(CacheArgs {
            command: CacheCommand::Clean(c),
        }) = parse("cache clean --kits --launcher").unwrap().command
        else {
            panic!("cache clean kits/launcher");
        };
        assert!(!c.templates && !c.bytecode && !c.wasm && c.kits && c.launcher && !c.all);
    }

    #[test]
    fn unit_subcommands_reject_trailing_arguments() {
        for cmd in ["templates extra", "capabilities extra"] {
            assert_eq!(
                parse(cmd).expect_err(cmd).kind(),
                ErrorKind::UnknownArgument
            );
        }
    }

    #[test]
    fn validates_empty_module_names_and_asset_syntax() {
        for (cmd, needles) in [
            (
                "pack app.js --with dns,,os",
                &["--with", "empty module name", "dns,,os"][..],
            ),
            (
                "pack app.js --without ,dns",
                &["--without", "empty module name", ",dns"],
            ),
            ("pack app.js --asset missing-equals", &["<key>=<path>"]),
            (
                "pack app.js --asset =file.txt",
                &["asset key must not be empty"],
            ),
        ] {
            let msg = parse(cmd).expect_err(cmd).to_string();
            for n in needles {
                assert!(msg.contains(n), "missing {n:?} in {msg}");
            }
        }
    }

    #[test]
    fn removed_pack_overrides_are_rejected() {
        for (cmd, needle) in [
            (
                "pack main.js --template thinpack-rt",
                "unexpected argument '--template'",
            ),
            (
                "pack main.js --backend quickjs",
                "unexpected argument '--backend'",
            ),
            (
                "run --backend quickjs main.js",
                "unexpected argument '--backend'",
            ),
            ("run --full main.js", "unexpected argument '--full'"),
            ("run --link-kit unused main.js", "unexpected argument"),
            (
                "warm-cache main.js --link-kit unused",
                "unexpected argument",
            ),
            ("run --target unused main.js", "unexpected argument"),
            ("warm-cache main.js --target unused", "unexpected argument"),
        ] {
            let err = parse(cmd).expect_err(cmd);
            assert_eq!(err.kind(), ErrorKind::UnknownArgument);
            assert!(err.to_string().contains(needle), "{err}");
        }
    }

    #[test]
    fn help_and_version_report_display_error_kinds() {
        let help = parse("--help").expect_err("help");
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        let msg = help.to_string();
        for n in [
            "`--with` adds built-in capability modules and `--without` removes them",
            "`--allow-missing` packs without the named missing packages",
            "`--root <path>` selects the project root explicitly",
        ] {
            assert!(msg.contains(n), "{msg}");
        }
        assert_eq!(
            parse("pack --help").expect_err("pack help").kind(),
            ErrorKind::DisplayHelp
        );
        assert_eq!(
            parse("--version").expect_err("version").kind(),
            ErrorKind::DisplayVersion
        );
        assert_eq!(
            parse("").expect_err("empty").kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn trace_pack_explain_and_check_pack_flags_parse_cleanly() {
        let default_trace = parse_trace("trace app.js --flag 1");
        assert_eq!(default_trace.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(default_trace.output, PathBuf::from("thinpack.trace.json"));
        assert!(!default_trace.merge);
        assert_eq!(default_trace.rest, vec!["--flag", "1"]);

        let merged_trace = parse_trace(
            "trace -o custom.trace.json --merge --conditions custom app.js -- --output other --merge",
        );
        assert_eq!(merged_trace.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(merged_trace.output, PathBuf::from("custom.trace.json"));
        assert!(merged_trace.merge);
        assert_eq!(merged_trace.common.conditions, vec!["custom"]);
        assert_eq!(merged_trace.rest, vec!["--output", "other", "--merge"]);

        let config_trace = parse_trace("trace --merge");
        assert_eq!(config_trace.common.entry, None);
        assert!(config_trace.merge);
        assert_eq!(config_trace.rest, Vec::<String>::new());

        let pack = parse_pack(
            "pack app.js --trace-file a.trace.json --trace-file b.trace.json --list-files --explain fetch",
        );
        assert_eq!(
            pack.trace_files,
            vec![PathBuf::from("a.trace.json"), PathBuf::from("b.trace.json")]
        );
        assert!(pack.list_files);
        assert_eq!(pack.explain.as_deref(), Some("fetch"));

        let check_run = parse_run("run --check-pack --strict app.js -- --port 8080");
        assert!(check_run.check_pack && check_run.common.strict);
        assert_eq!(check_run.common.entry, Some(PathBuf::from("app.js")));
        assert_eq!(check_run.rest, vec!["--port", "8080"]);
    }
}
