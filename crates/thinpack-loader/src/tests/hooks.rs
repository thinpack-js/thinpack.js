use std::borrow::Cow;
use std::rc::Rc;

use super::harness::{FixtureDir, run_event_loop, url_literal};
use crate::{
    EsmLoader, HookRuntimeParts, Main, ModuleFs, esm_loader, esm_loader_with_hooks, hooks_js, init,
    run,
};
use thinpack_core::{Assets, BuiltinSources, IsMainIsolate, Runtime, file_url};
use thinpack_engine::{Extension, OpValue};

fn hooks_extension() -> Extension {
    Extension {
        name: "thinpack_test_hook_bridge",
        js_files: Cow::Borrowed(hooks_js()),
        ..Default::default()
    }
}

fn hook_parts(fs: ModuleFs) -> HookRuntimeParts {
    let mut extensions = vec![
        init(Main::Eval(String::new()), fs.clone()),
        hooks_extension(),
    ];
    let builtins = BuiltinSources::collect(&mut extensions);
    HookRuntimeParts {
        extensions,
        builtins: builtins.clone(),
        assets: Assets::host(),
        loader: esm_loader(fs, builtins),
    }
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
    let builtins = BuiltinSources::collect(&mut extensions);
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
            &format!(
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
",
        )
        .expect("hook results");
}

#[test]
fn hook_thread_resolves_and_loads_modules() {
    let directory = FixtureDir::new("loader-hooks");
    let hooked = directory.0.join("hooked.mjs");
    let hooked_url = file_url(&hooked).expect("hooked URL").to_string();
    let hook = directory.write("hooks.mjs", &hook_source(&hooked_url));
    let target = directory.write("target.mjs", "export const value = 'plain';\n");
    let veto = directory.write("veto.mjs", "export const value = 'allowed';\n");

    let fs = ModuleFs::Host;
    let factory_fs = fs.clone();
    let hooks = esm_loader_with_hooks(
        fs.clone(),
        {
            let mut extensions = vec![
                init(Main::Eval(String::new()), fs.clone()),
                hooks_extension(),
            ];
            BuiltinSources::collect(&mut extensions)
        },
        Box::new(move || Ok(hook_parts(factory_fs.clone()))),
    );
    let mut runtime = main_runtime(&fs, hooks.clone());
    let data = hook_data(&mut runtime);
    let hook_url = file_url(&hook).expect("hook URL").to_string();
    hooks.register(&hook_url, data).expect("register hook");
    assert!(hooks.async_active());

    queue_hooked_imports(&mut runtime, &url_literal(&target), &url_literal(&veto));
    run_event_loop(&mut runtime, "run hooked imports");
    check_hooked_results(&mut runtime);
}
