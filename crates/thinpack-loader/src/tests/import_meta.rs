use super::harness::FixtureDir;
use crate::{Main, ModuleFs, esm_loader, init};
use thinpack_core::{BuiltinSources, Runtime, file_url};
use thinpack_engine::OpValue;
use thinpack_resolve::FileSystem as _;

fn text(runtime: &mut Runtime, source: &str) -> String {
    match runtime
        .core_mut()
        .evaluate_named("<check>", source)
        .expect("evaluate check")
    {
        OpValue::Text(value) => value,
        other => panic!("expected text for `{source}`, got {other:?}"),
    }
}

fn import_meta_fixture() -> FixtureDir {
    let directory = FixtureDir::new("import-meta");

    directory.write("dep.mjs", "export const depMain = import.meta.main;\n");
    directory.write("dynamic.mjs", "export const main = import.meta.main;\n");
    directory.write(
        "node_modules/pkg/package.json",
        r#"{"name":"pkg","exports":{".":"./index.js","./sub":"./sub.js","./package.json":"./package.json"}}"#,
    );
    directory.write("node_modules/pkg/index.js", "export default 1;\n");
    directory.write("node_modules/pkg/sub.js", "export default 2;\n");
    directory.write("node_modules/pkg/private.js", "export default 3;\n");
    directory.write(
        "main.mjs",
        r#"
import { depMain } from "./dep.mjs";
const dynamic = await import("./dynamic.mjs");
const errors = [];
for (const specifier of ["pkg/private", "missing-pkg"]) {
  try {
    import.meta.resolve(specifier);
    errors.push("none");
  } catch (error) {
    errors.push(`${error.name}:${error.code}`);
  }
}
globalThis.__importMeta = {
  main: import.meta.main,
  depMain,
  dynamic: dynamic.main,
  relative: import.meta.resolve("./dep.mjs"),
  missingRelative: import.meta.resolve("./missing.mjs"),
  url: import.meta.resolve(import.meta.url),
  node: import.meta.resolve("node:fs"),
  builtin: import.meta.resolve("fs"),
  pkg: import.meta.resolve("pkg"),
  sub: import.meta.resolve("pkg/sub"),
  manifest: import.meta.resolve("pkg/package.json"),
  errors: errors.join("|"),
};
"#,
    );
    directory
}

#[test]
fn import_meta_main_and_resolve_match_node() {
    let directory = import_meta_fixture();
    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs, builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    let main_path = directory.0.join("main.mjs");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_esm_file(&main_path))
        .expect("run ESM entry");

    let root = ModuleFs::Host
        .realpath(&directory.0)
        .expect("canonical fixture directory");
    let file = |relative: &str| {
        file_url(&root.join(relative))
            .expect("fixture path is a file URL")
            .to_string()
    };
    assert_eq!(text(&mut runtime, "String(__importMeta.main)"), "true");
    assert_eq!(text(&mut runtime, "String(__importMeta.depMain)"), "false");
    assert_eq!(text(&mut runtime, "String(__importMeta.dynamic)"), "false");
    assert_eq!(text(&mut runtime, "__importMeta.relative"), file("dep.mjs"));
    assert_eq!(
        text(&mut runtime, "__importMeta.missingRelative"),
        file("missing.mjs")
    );
    assert_eq!(text(&mut runtime, "__importMeta.url"), file("main.mjs"));
    assert_eq!(text(&mut runtime, "__importMeta.node"), "node:fs");
    assert_eq!(text(&mut runtime, "__importMeta.builtin"), "node:fs");
    assert_eq!(
        text(&mut runtime, "__importMeta.pkg"),
        file("node_modules/pkg/index.js")
    );
    assert_eq!(
        text(&mut runtime, "__importMeta.sub"),
        file("node_modules/pkg/sub.js")
    );
    assert_eq!(
        text(&mut runtime, "__importMeta.manifest"),
        file("node_modules/pkg/package.json")
    );
    assert_eq!(
        text(&mut runtime, "__importMeta.errors"),
        "Error:ERR_PACKAGE_PATH_NOT_EXPORTED|Error:ERR_MODULE_NOT_FOUND"
    );
}

#[cfg(unix)]
#[test]
fn import_meta_main_and_resolve_canonicalize_symlinked_entry() {
    use std::os::unix::fs::symlink;

    let directory = FixtureDir::new("import-meta-symlink");
    let real = directory.0.join("real");
    let sym = directory.0.join("sym");
    directory.write("real/dep.mjs", "export const depMain = import.meta.main;\n");
    directory.write(
        "real/node_modules/pkg/package.json",
        r#"{"name":"pkg","exports":{".":"./index.js"}}"#,
    );
    directory.write("real/node_modules/pkg/index.js", "export default 1;\n");
    directory.write(
        "real/main.mjs",
        r#"
import { depMain } from "./dep.mjs";
globalThis.__symImportMeta = {
  main: import.meta.main,
  depMain,
  url: import.meta.url,
  filename: import.meta.filename,
  relative: import.meta.resolve("./dep.mjs"),
  missingRelative: import.meta.resolve("./missing.mjs"),
  pkg: import.meta.resolve("pkg"),
};
"#,
    );
    symlink(&real, &sym).expect("create symlinked directory");

    let module_fs = ModuleFs::Host;
    let main = Main::Eval(String::new());
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = esm_loader(module_fs.clone(), builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    let main_path = sym.join("main.mjs");
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("tokio runtime")
        .block_on(runtime.run_esm_file(&main_path))
        .expect("run symlinked ESM entry");

    let canonical_root = module_fs.realpath(&real).expect("canonical real root");
    let file = |relative: &str| {
        file_url(&canonical_root.join(relative))
            .expect("canonical path is a file URL")
            .to_string()
    };
    assert_eq!(text(&mut runtime, "String(__symImportMeta.main)"), "true");
    assert_eq!(
        text(&mut runtime, "String(__symImportMeta.depMain)"),
        "false"
    );
    assert_eq!(text(&mut runtime, "__symImportMeta.url"), file("main.mjs"));
    assert_eq!(
        text(&mut runtime, "__symImportMeta.filename"),
        module_fs.js_path(&canonical_root.join("main.mjs"))
    );
    assert_eq!(
        text(&mut runtime, "__symImportMeta.relative"),
        file("dep.mjs")
    );
    assert_eq!(
        text(&mut runtime, "__symImportMeta.missingRelative"),
        file("missing.mjs")
    );
    assert_eq!(
        text(&mut runtime, "__symImportMeta.pkg"),
        file("node_modules/pkg/index.js")
    );
}
