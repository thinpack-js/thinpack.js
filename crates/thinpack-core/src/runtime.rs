use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use percent_encoding::percent_decode_str;

use deno_core::{
    Extension, ExtensionFileSource, JsRuntime, ModuleLoader, OpState, PollEventLoopOptions,
    RuntimeOptions, url::Url,
};

use crate::{BuiltinSources, Error, js_string_literal};

const RUNTIME_BOOTSTRAP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
    "thinpack:runtime-bootstrap",
    thinpack_js::js!("bootstrap.js"),
)];

pub struct Runtime {
    inner: JsRuntime,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl Runtime {
    /// # Errors
    ///
    /// Returns an error when the engine cannot be initialised with the given
    /// extensions and module loader.
    pub fn new(
        extensions: Vec<Extension>,
        builtins: BuiltinSources,
        module_loader: Rc<dyn ModuleLoader>,
    ) -> Result<Self, Error> {
        Self::with_state_init(extensions, builtins, module_loader, |_| {})
    }

    /// # Errors
    ///
    /// Returns an error when the engine cannot be initialised with the given
    /// extensions and module loader.
    pub fn with_state_init(
        mut extensions: Vec<Extension>,
        builtins: BuiltinSources,
        module_loader: Rc<dyn ModuleLoader>,
        init_state: impl FnOnce(&mut OpState) + 'static,
    ) -> Result<Self, Error> {
        // Insert at index 0 so the bootstrap script runs after deno_core's
        // own setup and before every other extension script. It hides `core`
        // under `__thinpack` and removes the public `Deno` global.
        extensions.insert(
            0,
            Extension {
                name: "thinpack_state_seed",
                js_files: Cow::Borrowed(RUNTIME_BOOTSTRAP),
                op_state_fn: Some(Box::new(move |state| {
                    state.put(builtins);
                    init_state(state);
                })),
                ..Default::default()
            },
        );
        let inner = JsRuntime::try_new(RuntimeOptions {
            extensions,
            module_loader: Some(module_loader),
            shared_array_buffer_store: Some(crate::worker::shared_array_buffer_store()),
            ..Default::default()
        })?;
        Ok(Self { inner })
    }

    #[must_use]
    pub fn into_inner(self) -> JsRuntime {
        self.inner
    }

    /// # Errors
    ///
    /// Returns an error when the script fails to compile or throws.
    pub fn execute_script(&mut self, name: &str, source: String) -> Result<(), Error> {
        self.inner.execute_script(name.to_owned(), source)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when the file cannot be turned into a specifier or fails
    /// to load. A failure while evaluating it is reported through the runtime,
    /// the way Node reports an uncaught exception from the entry point.
    pub async fn run_esm_file(&mut self, path: &Path) -> Result<(), Error> {
        let specifier = esm_specifier(path)?;
        self.inner
            .load_main_es_module(&specifier)
            .await
            .map_err(|error| Error::esm_load(&specifier, error))?;
        // Node catches a main-module evaluation failure and reports it as an
        // uncaught exception (`triggerUncaughtException(error, true)`), so an
        // `unhandledRejection` listener can never mark it handled. deno_core's
        // `mod_evaluate` instead rethrows such a failure into a derived promise,
        // which reaches the rejection tracker as an ordinary rejection. Import
        // the already loaded entry here to keep the failure at a boundary this
        // runtime owns: the entry stays the main module, so `import.meta.main`
        // is unchanged, and the failure is a rejection of this promise alone.
        // Both globals are optional because this core also runs without the
        // Node extensions; the runtime's own report is then the only one.
        self.execute_script(
            "<thinpack:esm-main>",
            format!(
                "import({}).then(undefined, (error) => {{\n  \
                 const fatal = globalThis.process?._fatalException;\n  \
                 if (fatal === undefined || !fatal(error, true)) {{\n    \
                 globalThis.__thinpack.core.reportUnhandledException(error);\n  }}\n}});\n",
                js_string_literal(specifier.as_str())
            ),
        )?;
        self.inner
            .run_event_loop(PollEventLoopOptions::default())
            .await?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when the file cannot be turned into a specifier or fails
    /// to compile.
    pub async fn precompile_esm(&mut self, path: &Path) -> Result<(), Error> {
        let specifier = esm_specifier(path)?;
        self.inner
            .load_side_es_module(&specifier)
            .await
            .map_err(|error| Error::esm_load(&specifier, error))?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when a pending op fails or a module rejects.
    pub async fn run_event_loop(&mut self) -> Result<(), Error> {
        self.inner
            .run_event_loop(PollEventLoopOptions::default())
            .await?;
        Ok(())
    }
}

fn esm_specifier(path: &Path) -> Result<Url, Error> {
    file_url(path).ok_or_else(|| Error::new(format!("{} is not a valid file path", path.display())))
}

/// Converts a host path or a drive-less virtual payload path to a file URL.
#[must_use]
pub fn file_url(path: &Path) -> Option<Url> {
    Url::from_file_path(path)
        .ok()
        .or_else(|| virtual_file_url(path))
}

#[cfg(windows)]
fn virtual_file_url(path: &Path) -> Option<Url> {
    if !matches!(
        path.components().next(),
        Some(std::path::Component::RootDir)
    ) {
        return None;
    }
    // Use a drive to encode the path for Windows and then restore the portable URL.
    let mut prefixed = std::ffi::OsString::from("C:");
    prefixed.push(path.as_os_str());
    let url = Url::from_file_path(Path::new(&prefixed)).ok()?;
    let encoded_path = url.path().strip_prefix("/C:")?;
    Url::parse(&format!("file://{encoded_path}")).ok()
}

#[cfg(not(windows))]
const fn virtual_file_url(_path: &Path) -> Option<Url> {
    None
}

/// Inverse of [`file_url`]: the host or virtual path a `file:` URL names.
///
/// `Url::to_file_path` is the primary mapping; the fallback decodes the path of a
/// drive-less virtual `/app/...` URL, which it rejects on Windows.
#[must_use]
pub fn path_from_url(url: &Url) -> Option<PathBuf> {
    if let Ok(path) = url.to_file_path() {
        return Some(path);
    }
    (url.scheme() == "file").then(|| {
        let decoded = percent_decode_str(url.path()).decode_utf8_lossy();
        PathBuf::from(decoded.as_ref())
    })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;

    use deno_core::{Extension, ExtensionFileSource, NoopModuleLoader};

    use super::{Runtime, file_url, path_from_url};
    use crate::BuiltinSources;

    #[test]
    fn file_url_round_trips_through_path_from_url() {
        let path = Path::new("/app/lib/main.js");
        let url = file_url(path).expect("the path becomes a file URL");
        assert_eq!(path_from_url(&url).as_deref(), Some(path));
    }

    #[test]
    fn hidden_core_namespace_replaces_public_deno_global_before_extension_scripts() {
        let probe = Extension {
            name: "thinpack_bootstrap_probe",
            js_files: Cow::Owned(vec![ExtensionFileSource::new_computed(
                "thinpack:bootstrap-probe",
                Arc::from(
                    r#"
if ("Deno" in globalThis || globalThis.Deno !== undefined) {
  throw new Error("public Deno global is visible to extension startup");
}
const descriptor = Object.getOwnPropertyDescriptor(globalThis, "__thinpack");
if (
  descriptor === undefined ||
  descriptor.enumerable ||
  descriptor.writable ||
  descriptor.configurable ||
  typeof descriptor.value?.core?.ops !== "object"
) {
  throw new Error("hidden __thinpack.core binding is not installed first");
}
globalThis.__thinpack_probe_ok = true;
"#,
                ),
            )]),
            ..Default::default()
        };
        let mut extensions = vec![probe];
        let builtins = BuiltinSources::collect(&mut extensions).expect("collect builtin sources");
        let mut runtime =
            Runtime::new(extensions, builtins, Rc::new(NoopModuleLoader)).expect("start engine");
        runtime
            .execute_script(
                "<assert-hidden-core>",
                r#"
if ("Deno" in globalThis || globalThis.Deno !== undefined) {
  throw new Error("public Deno global leaked into user code");
}
if (globalThis.__thinpack_probe_ok !== true) {
  throw new Error("extension startup did not observe the seed bootstrap");
}
if (Object.keys(globalThis).includes("__thinpack")) {
  throw new Error("__thinpack must be non-enumerable");
}
const [result, error] = globalThis.__thinpack.core.evalContext("21 * 2", "inline:hidden-core");
if (error !== null || result !== 42) {
  throw new Error("__thinpack.core.evalContext failed");
}
"#
                .to_owned(),
            )
            .expect("hidden core binding works");
    }
}
