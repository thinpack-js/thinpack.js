use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use crate::{
    EsmLoader, HookRuntimeParts, Main, ModuleFs, esm_loader, esm_loader_with_hooks, hooks_js, init,
    run,
};
use thinpack_core::{Assets, BuiltinSources, IsMainIsolate, Runtime, file_url, js_string_literal};
use thinpack_engine::{Extension, OpValue};

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> FixtureDir {
    let directory =
        std::env::temp_dir().join(format!("thinpack-loader-hooks-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).expect("create fixture directory");
    FixtureDir(directory)
}

fn write(directory: &FixtureDir, name: &str, source: &str) -> PathBuf {
    let path = directory.0.join(name);
    fs::write(&path, source).expect("write fixture file");
    path
}

fn hooks_extension() -> Extension {
    Extension {
        name: "thinpack_test_hook_bridge",
        js_files: Cow::Borrowed(hooks_js()),
        ..Default::default()
    }
}

fn hook_parts(fs: ModuleFs) -> Result<HookRuntimeParts, String> {
    let mut extensions = vec![
        init(Main::Eval(String::new()), fs.clone()),
        hooks_extension(),
    ];
    let builtins = BuiltinSources::collect(&mut extensions).map_err(|error| error.to_string())?;
    Ok(HookRuntimeParts {
        extensions,
        builtins: builtins.clone(),
        assets: Assets::host(),
        loader: esm_loader(fs, builtins),
    })
}

fn url_literal(path: &std::path::Path) -> String {
    js_string_literal(file_url(path).expect("fixture file URL").as_str())
}

fn hook_source(hooked_url: &str) -> String {
    let hooked_url = hooked_url.replace('"', "\\\"");
    format!(
        r#"
export async function resolve(specifier, context, nextResolve) {{
  if (specifier.endsWith('/veto.mjs')) {{
    throw new SyntaxError('the hook refused veto.mjs');
  }}
  if (specifier.endsWith('/target.mjs')) {{
    return {{ url: "{hooked_url}" }};
  }}
  return nextResolve(specifier, context);
}}

export async function load(url, context, nextLoad) {{
  if (url.endsWith('/hooked.mjs')) {{
    return {{ format: 'module', source: "export const value = 'from async hook';\n" }};
  }}
  return nextLoad(url, context);
}}
"#
    )
}

fn main_runtime(fs: &ModuleFs, hooks: Rc<EsmLoader>) -> Runtime {
    let mut extensions = vec![
        init(Main::Eval(String::new()), ModuleFs::clone(fs)),
        hooks_extension(),
    ];
    let builtins = BuiltinSources::collect(&mut extensions).expect("collect builtins");
    let state_loader = hooks.clone();
    let mut runtime = Runtime::with_state_init(extensions, builtins, hooks, move |state| {
        state.put(IsMainIsolate(true));
        state.put(state_loader);
    })
    .expect("start QuickJS");
    run(&mut runtime).expect("install require");
    runtime
}

fn hook_data(runtime: &mut Runtime) -> Vec<u8> {
    let value = runtime
        .core_mut()
        .evaluate_named(
            "<serialize-hook-data>",
            "globalThis.__thinpack.core.serialize(undefined)",
        )
        .expect("serialize hook data");
    let OpValue::Bytes(data) = value else {
        panic!("serialized hook data is not bytes: {value:?}");
    };
    data
}

fn queue_hooked_imports(runtime: &mut Runtime, target_url: &str, veto_url: &str) {
    runtime
        .execute_script(
            "<import-through-hooks>",
            format!(
                r"
globalThis.__hookResult = undefined;
globalThis.__hookFailure = undefined;
globalThis.__targetFailure = undefined;
Promise.all([
  import({target_url}).then((namespace) => {{
    globalThis.__hookResult = namespace.value;
  }}, (error) => {{
    globalThis.__targetFailure = [error.name, error.message, error.stack].join('|');
  }}),
  import({veto_url}).then(undefined, (error) => {{
    globalThis.__hookFailure = [
      error.name,
      error.message,
      String(error.stack).includes('hooks.mjs') ? 'stack' : 'no-stack',
      error.code === undefined ? 'no-code' : String(error.code),
    ].join('|');
  }}),
]).catch((error) => {{
  globalThis.__hookFailure = 'promise-all:' + error.name + '|' + error.message;
}});
"
            ),
        )
        .expect("start hooked imports");
}

fn check_hooked_results(runtime: &mut Runtime) {
    runtime
        .execute_script(
            "<check-hooks>",
            r"
if (globalThis.__hookResult !== 'from async hook') {
  throw new Error('unexpected hooked import result: ' + String(globalThis.__hookResult) +
    ' targetFailure=' + String(globalThis.__targetFailure) +
    ' vetoFailure=' + String(globalThis.__hookFailure));
}
if (globalThis.__hookFailure !== 'SyntaxError|the hook refused veto.mjs|stack|no-code') {
  throw new Error('unexpected hook failure: ' + String(globalThis.__hookFailure));
}
"
            .to_owned(),
        )
        .expect("hook results");
}

#[test]
fn hook_thread_resolves_and_loads_modules() {
    let directory = fixture();
    let hooked = directory.0.join("hooked.mjs");
    let hooked_url = file_url(&hooked).expect("hooked URL").to_string();
    let hook = write(&directory, "hooks.mjs", &hook_source(&hooked_url));
    let target = write(&directory, "target.mjs", "export const value = 'plain';\n");
    let veto = write(&directory, "veto.mjs", "export const value = 'allowed';\n");

    let fs = ModuleFs::Host;
    let factory_fs = fs.clone();
    let hooks = esm_loader_with_hooks(
        fs.clone(),
        {
            let mut extensions = vec![
                init(Main::Eval(String::new()), fs.clone()),
                hooks_extension(),
            ];
            BuiltinSources::collect(&mut extensions).expect("collect main builtins")
        },
        Box::new(move || hook_parts(factory_fs.clone())),
    );
    let mut runtime = main_runtime(&fs, hooks.clone());
    let data = hook_data(&mut runtime);
    let hook_url = file_url(&hook).expect("hook URL").to_string();
    hooks.register(&hook_url, data).expect("register hook");
    assert!(hooks.async_active());

    queue_hooked_imports(&mut runtime, &url_literal(&target), &url_literal(&veto));
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_event_loop())
        .expect("run hooked imports");
    check_hooked_results(&mut runtime);
}
