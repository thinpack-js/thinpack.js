mod ops;

mod error;

mod esm;
mod source_transform;

#[cfg(feature = "esm-hooks")]
mod hook;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use thinpack_core::BuiltinSources;
use thinpack_engine::{Extension, ExtensionFileSource};
use thinpack_resolve::{FileSystem, HostFs};
use thinpack_vfs::Vfs;

use crate::ops::OPS;

pub use crate::esm::{EsmLoader, is_esm};
#[cfg(feature = "esm-hooks")]
pub use crate::hook::{HookRuntimeFactory, HookRuntimeParts};
pub use crate::ops::lookup_source_map_content;

fn missing_builtin_message(specifier: &str) -> String {
    let message = format!("No such built-in module: {specifier}");
    if let Some(module) = thinpack_caps::module_of_builtin(specifier) {
        format!("{message}. This template omits it. Re-pack with --with {module}.")
    } else {
        message
    }
}

pub(crate) fn record_builtin_trace(specifier: &str) {
    if !thinpack_core::trace::is_enabled() {
        return;
    }
    if let Some(module) = builtin_capability(specifier) {
        thinpack_core::trace::record_capability(module);
    }
}

fn builtin_capability(specifier: &str) -> Option<&'static str> {
    if let Some(module) = thinpack_caps::module_of_builtin(specifier) {
        return Some(module);
    }
    match specifier {
        "node:thinpack/internal/event_source" => Some("fetch"),
        "node:thinpack/internal/intl_fallback"
        | "node:thinpack/internal/intl_cldr"
        | "node:thinpack/internal/intl_display_names" => Some("intl"),
        "node:thinpack/internal/webstreams/compression" => Some("zlib"),
        "node:thinpack/internal/url_impl" | "node:thinpack/internal/binding/url_pattern" => {
            Some("url")
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub enum Main {
    File(PathBuf),
    Eval(String),
    /// A `worker_threads` eval entry, named `[worker eval]` like Node while
    /// resolving relative requests from the working directory.
    WorkerEval(String),
}

/// Internal environment variable carrying `--conditions` into unpacked host runs.
pub const HOST_CONDITIONS_ENV: &str = "THINPACK_INTERNAL_CONDITIONS";

static HOST_CONDITIONS: OnceLock<Vec<String>> = OnceLock::new();

/// Installs custom package `exports`/`imports` conditions for unpacked host runs.
pub fn install_host_conditions(conditions: Vec<String>) {
    let _ = HOST_CONDITIONS.set(conditions);
}

/// Custom package `exports`/`imports` conditions installed for unpacked host runs.
#[must_use]
pub fn host_conditions() -> &'static [String] {
    HOST_CONDITIONS.get().map_or(&[], Vec::as_slice)
}

pub use thinpack_engine::{TsStripper, install_ts_stripper};

pub(crate) fn strip_typescript_for_detection(source: &str, path: &Path) -> Option<String> {
    thinpack_engine::strip_typescript_for_detection(source, path)
}

/// Where the module system finds the files it loads.
///
/// `Host` is the unpacked runtime, and every path is the machine's. `Packed`
/// mounts the executable's payload at `/__thinpack__` and keeps the host file
/// system for everything else, the split the `fs` module already exposes. A
/// packed app therefore loads its own modules from the payload and files that
/// exist on the machine (a project `ESLint` config, say) from their real paths,
/// as Node would.
#[derive(Clone, Debug)]
pub enum ModuleFs {
    Host,
    Packed(Arc<Vfs>),
}

impl FileSystem for ModuleFs {
    fn is_file(&self, path: &Path) -> bool {
        self.files(path).is_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.files(path).is_dir(path)
    }

    fn is_symlink(&self, path: &Path) -> bool {
        self.files(path).is_symlink(path)
    }

    fn read_link(&self, path: &Path) -> std::io::Result<PathBuf> {
        self.files(path).read_link(path)
    }

    fn realpath(&self, path: &Path) -> std::io::Result<PathBuf> {
        let canonical = self.files(path).realpath(path)?;
        if thinpack_core::trace::is_enabled() && !self.is_packed(path) {
            thinpack_core::trace::record_link(&thinpack_resolve::normalize(path), &canonical);
        }
        Ok(canonical)
    }

    fn entry_kind(&self, path: &Path) -> thinpack_resolve::EntryKind {
        self.files(path).entry_kind(path)
    }

    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        self.files(path).read(path)
    }

    fn read_cow(&self, path: &Path) -> std::io::Result<Cow<'_, [u8]>> {
        self.files(path).read_cow(path)
    }

    fn format_override(&self, path: &Path) -> Option<thinpack_resolve::Format> {
        self.files(path).format_override(path)
    }

    fn custom_conditions(&self) -> &[String] {
        match self {
            Self::Host => host_conditions(),
            Self::Packed(vfs) => vfs.custom_conditions(),
        }
    }
}

impl ModuleFs {
    /// The file system that owns `path`: the payload below its root, the host
    /// elsewhere.
    fn files(&self, path: &Path) -> &dyn FileSystem {
        match self {
            Self::Packed(vfs) if path.starts_with(thinpack_vfs::ROOT) => vfs.as_ref(),
            Self::Host | Self::Packed(_) => &HostFs,
        }
    }

    pub(crate) fn conditions(&self, import: bool) -> thinpack_resolve::Conditions<'_> {
        thinpack_resolve::Conditions::with_custom(import, self.custom_conditions())
    }

    /// Whether `path` is a payload file, whose TypeScript packing already stripped.
    /// Everything else is read from the host untouched.
    pub(crate) fn is_packed(&self, path: &Path) -> bool {
        matches!(self, Self::Packed(_)) && path.starts_with(thinpack_vfs::ROOT)
    }

    /// Whether on-disk `.qbc` bytecode caching is enabled by default for this runtime.
    #[must_use]
    pub fn bytecode_cache_enabled(&self) -> bool {
        match self {
            Self::Host => true,
            Self::Packed(vfs) => vfs.bytecode_cache_enabled(),
        }
    }

    /// Returns precompiled `QuickJS` bytecode embedded in the packed payload for
    /// `path`, when available.
    #[must_use]
    pub fn read_bytecode(
        &self,
        path: &Path,
        kind: thinpack_vfs::BytecodeKind,
    ) -> Option<Cow<'_, [u8]>> {
        let Self::Packed(vfs) = self else {
            return None;
        };
        read_vfs_bytecode(vfs, path, kind)
    }

    /// Renders a resolved module path the way JS names it.
    ///
    /// Payload paths are POSIX paths rooted at `/__thinpack__` on every platform,
    /// and JS receives them as module ids. Windows would print the native
    /// separators a payload never records, so a packed module would report a
    /// filename the manifest does not contain and lose the `/__thinpack__` root
    /// in `__dirname`. Host paths keep the platform's rendering, as they do in
    /// an unpacked runtime.
    #[must_use]
    pub fn js_path(&self, path: &Path) -> String {
        let rendered = path.display().to_string();
        match self {
            Self::Packed(_) if path.starts_with(thinpack_vfs::ROOT) => posix_separators(rendered),
            Self::Host | Self::Packed(_) => rendered,
        }
    }
}

/// Host paths already use the platform separator; payload paths are POSIX.
#[cfg(windows)]
fn posix_separators(path: String) -> String {
    path.replace('\\', "/")
}

#[cfg(not(windows))]
const fn posix_separators(path: String) -> String {
    path
}

pub(crate) fn read_vfs_bytecode<'a>(
    vfs: &'a Vfs,
    path: &Path,
    kind: thinpack_vfs::BytecodeKind,
) -> Option<Cow<'a, [u8]>> {
    if !path.starts_with(thinpack_vfs::ROOT) {
        return None;
    }
    let text = path.to_str()?;
    #[cfg(windows)]
    if text.contains('\\') {
        let normalized = text.replace('\\', "/");
        return vfs.read_bytecode(&normalized, kind);
    }
    vfs.read_bytecode(text, kind)
}

/// The engine name and wrapped source the warm-cache command precompiles for a
/// `CommonJS` module.
///
/// The loader's JavaScript wrapper must build the same `(eval flags, source,
/// resource name)` key, so both paths turn a hashbang into a line comment once.
/// `CommonJS` scripts use their filesystem path as the engine script name, so
/// stack frames report paths like Node's loader does.
#[must_use]
pub fn commonjs_script(path: &Path, source: &str) -> Option<(String, String)> {
    let name = path.to_str()?.to_owned();
    let source = strip_hashbang(source);
    let source = source_transform::transform_source(&source);
    Some((
        name,
        format!("(function (exports, require, module, __filename, __dirname) {{{source}\n}})"),
    ))
}

/// The diagnostic for TypeScript read from the host: packing strips types only in
/// the payload, and the runtime strips host TypeScript only when `ts_strip` is linked.
pub(crate) fn unstripped_typescript(fs: &ModuleFs, path: &Path) -> Option<String> {
    (thinpack_resolve::is_typescript(path) && !fs.is_packed(path)).then(|| {
        format!(
            "{}: TypeScript outside the packed payload is not type-stripped; pack the app instead of running its source",
            fs.js_path(path)
        )
    })
}

/// Whether `path` uses a TypeScript extension accepted by strip-only mode
/// (`.ts`, `.mts`, `.cts`, excluding `.tsx`).
pub(crate) fn is_strippable_typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("ts" | "mts" | "cts")
    )
}

fn strip_hashbang(source: &str) -> Cow<'_, str> {
    source.strip_prefix("#!").map_or_else(
        || Cow::Borrowed(source),
        |rest| Cow::Owned(format!("//{rest}")),
    )
}

pub(crate) fn strip_hashbang_in_place(source: &mut String) {
    if source.starts_with("#!") {
        source.replace_range(..2, "//");
    }
}

#[must_use]
pub fn esm_loader(fs: ModuleFs, builtins: BuiltinSources) -> Rc<EsmLoader> {
    Rc::new(EsmLoader::new(fs, builtins))
}

/// The main loader, with a factory for the isolate that runs `module.register` hooks.
#[cfg(feature = "esm-hooks")]
#[must_use]
pub fn esm_loader_with_hooks(
    fs: ModuleFs,
    builtins: BuiltinSources,
    hooks: HookRuntimeFactory,
) -> Rc<EsmLoader> {
    Rc::new(EsmLoader::with_hooks(fs, builtins, hooks))
}

#[cfg(feature = "esm-hooks")]
#[must_use]
pub const fn hooks_js() -> &'static [ExtensionFileSource] {
    const JS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "thinpack:loader-hook-bridge",
            thinpack_js::js_script!("module-hooks.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:loader-hooks",
            thinpack_js::js_script!("hooks.js"),
        ),
    ];
    JS
}

#[must_use]
pub fn init(main: Main, fs: ModuleFs) -> Extension {
    const JS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:loader",
        thinpack_js::js_script!("module.js"),
    )];

    Extension {
        name: "thinpack_loader",
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(JS),
        op_state_fn: Some(Box::new(move |state| {
            state.put(main);
            state.put(fs);
        })),
        ..Default::default()
    }
}

/// Runs the entry registered with [`init`].
///
/// # Errors
///
/// Returns the error raised by the entry script or by its event loop.
pub fn run(runtime: &mut thinpack_core::Runtime) -> Result<(), thinpack_core::Error> {
    runtime.execute_script("<thinpack:main>", "__thinpack_run_main()")
}

#[cfg(test)]
mod tests {
    pub(super) mod harness;
    #[cfg(feature = "esm-hooks")]
    mod hooks;
    mod import_meta;
    mod require_cache;
    mod require_esm;
    mod ts_strip;

    use super::{ModuleFs, commonjs_script, host_conditions};
    use std::path::Path;
    use thinpack_resolve::FileSystem as _;

    #[test]
    fn host_module_fs_reads_installed_host_conditions() {
        assert_eq!(ModuleFs::Host.custom_conditions(), host_conditions());
    }

    #[test]
    fn commonjs_script_strips_the_hashbang_and_wraps_once() {
        let (name, script) = commonjs_script(
            Path::new("/__thinpack__/main.js"),
            "#!/usr/bin/env node\nconsole.log(1);\n",
        )
        .expect("the path becomes the engine script name");
        assert_eq!(name, "/__thinpack__/main.js");
        assert!(
            script.starts_with("(function (exports, require, module, __filename, __dirname) {//")
        );
        assert!(!script.contains("#!"));
        assert!(script.ends_with("\n})"));
    }
}
