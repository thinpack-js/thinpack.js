use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use thinpack_core::{BuiltinSources, Runtime, file_url, js_string_literal};
use thinpack_engine::Extension;

use crate::{Main, ModuleFs, esm_loader, init, run};

static NEXT_FIXTURE_ID: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct FixtureDir(pub(crate) PathBuf);

impl FixtureDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("thinpack-{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create fixture directory");
        Self(directory)
    }

    pub(crate) fn write(&self, relative: &str, source: &str) -> PathBuf {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent directory");
        }
        fs::write(&path, source).expect("write fixture file");
        path
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn path_literal(path: &Path) -> String {
    js_string_literal(path.to_str().expect("UTF-8 fixture path"))
}

pub(crate) fn url_literal(path: &Path) -> String {
    js_string_literal(file_url(path).expect("fixture file URL").as_str())
}

pub(crate) fn eval_runtime(extra_extensions: Vec<Extension>) -> Runtime {
    let module_fs = ModuleFs::Host;
    let mut extensions = vec![init(Main::Eval(String::new()), module_fs.clone())];
    extensions.extend(extra_extensions);
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    run(&mut runtime).expect("install eval require");
    runtime
}

pub(crate) fn run_event_loop(runtime: &mut Runtime, context: &str) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect(context);
}
