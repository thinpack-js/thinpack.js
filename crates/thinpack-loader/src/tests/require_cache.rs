use std::fs;
use std::path::PathBuf;

use crate::{Main, ModuleFs, esm_loader, init, run};
use thinpack_core::{BuiltinSources, Runtime, js_string_literal};

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cached_require_skips_reading_source_until_evicted() {
    let directory = std::env::temp_dir().join(format!("thinpack-require-{}", std::process::id()));
    fs::create_dir(&directory).expect("create a fixture directory");
    let directory = FixtureDir(directory);
    let path = directory.0.join("module #%25.cjs");
    fs::write(
        &path,
        "#!/usr/bin/env node\nmodule.exports = { version: 1 };",
    )
    .expect("write the first module version");

    let module_fs = ModuleFs::Host;
    let filename = js_string_literal(path.to_str().expect("UTF-8 fixture path"));
    let main = Main::Eval(format!("globalThis.filename = {filename};"));
    let mut extensions = vec![init(main, module_fs.clone())];
    let builtins = BuiltinSources::collect(&mut extensions).expect("collect builtin sources");
    let loader = esm_loader(module_fs, builtins.clone());
    let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
    run(&mut runtime).expect("install the eval entry's require");
    runtime
        .execute_script(
            "<prime-cache>",
            "globalThis.cached = require(filename);".to_owned(),
        )
        .expect("load the original source");

    fs::write(&path, [0xff]).expect("replace the source with invalid UTF-8");
    runtime
        .execute_script(
            "<hit-and-evict-cache>",
            r"
const id = require.resolve(filename);
if (cached.version !== 1 || require(filename) !== cached || require.cache[id].exports !== cached) {
  throw new Error('require must use the existing module record');
}
const replacement = { version: 9 };
require.cache[id].exports = replacement;
if (require(filename) !== replacement) throw new Error('require must read the current exports');
delete require.cache[id];
let failure;
try { require(filename); } catch (error) { failure = error; }
if (failure?.code !== 'ERR_MODULE_READ' ||
    failure.message !== id + ': module is not valid UTF-8' ||
    require.cache[id] !== undefined) {
  throw new Error('a cache miss must read the changed file and report its error', { cause: failure });
}
"
            .to_owned(),
        )
        .expect("serve the cached exports and report the read error only after eviction");

    fs::write(&path, "module.exports = { version: 2 };").expect("repair the module source");
    runtime
        .execute_script(
            "<retry-cache-miss>",
            r"
const repaired = require(filename);
if (repaired === cached || repaired.version !== 2) throw new Error('stale exports after eviction');
"
            .to_owned(),
        )
        .expect("load fresh exports after repairing the source");
}
