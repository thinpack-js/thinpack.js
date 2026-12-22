use std::fs;
use std::path::{Path, PathBuf};

use crate::{Main, ModuleFs, esm_loader, init};
use thinpack_core::{BuiltinSources, Runtime, file_url};
use thinpack_engine::OpValue;

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(root: &Path, relative: &str, source: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("fixture file has a parent"))
        .expect("create fixture directory");
    fs::write(path, source).expect("write fixture file");
}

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
    let directory =
        std::env::temp_dir().join(format!("thinpack-import-meta-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).expect("create fixture directory");
    let directory = FixtureDir(directory);

    write(
        &directory.0,
        "dep.mjs",
        "export const depMain = import.meta.main;\n",
    );
    write(
        &directory.0,
        "dynamic.mjs",
        "export const main = import.meta.main;\n",
    );
    write(
        &directory.0,
        "node_modules/pkg/package.json",
        r#"{"name":"pkg","exports":{".":"./index.js","./sub":"./sub.js","./package.json":"./package.json"}}"#,
    );
    write(
        &directory.0,
        "node_modules/pkg/index.js",
        "export default 1;\n",
    );
    write(
        &directory.0,
        "node_modules/pkg/sub.js",
        "export default 2;\n",
    );
    write(
        &directory.0,
        "node_modules/pkg/private.js",
        "export default 3;\n",
    );
    write(
        &directory.0,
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

    let file = |relative: &str| {
        file_url(&directory.0.join(relative))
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
