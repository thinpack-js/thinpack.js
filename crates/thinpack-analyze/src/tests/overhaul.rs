use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use thinpack_resolve::{FileSystem, Format};

use crate::{
    AnalyzeOptions, CapabilityReason, FileProvenance, TargetPlatform, analyze, analyze_with,
};

use super::{MemoryDirectories, MemoryFs, analyze_target_with_dirs, analyze_with_dirs};

#[test]
fn eval_path_glob_from_join_and_template_literal() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const locale = process.argv[2];\n\
             const cmd = process.argv[3];\n\
             fs.readFileSync(path.join(__dirname, 'templates', locale + '.txt'), 'utf8');\n\
             require(path.join(__dirname, 'locales', locale + '.json'));\n\
             require(`${__dirname}/cmds/${cmd}.js`);\n",
        ),
        ("/app/templates/en.txt", "hello\n"),
        ("/app/locales/en.json", "{\"ok\":true}\n"),
        ("/app/locales/notes.txt", "ignored\n"),
        ("/app/cmds/build.js", "module.exports = 1;\n"),
        ("/app/cmds/other.mjs", "export default 2;\n"),
    ]);

    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();

    // `fs.readFileSync` PathGlob enumerates the asset directory into `data_files`.
    let templates_filter = analysis
        .static_dirs
        .get(Path::new("/app/templates"))
        .expect("missing templates PathGlob static_dir");
    assert!(templates_filter.is_enumerated());
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/templates/en.txt"))
    );

    // `require(path.join(...))` PathGlob applies the literal `.json` suffix filter.
    let locales_filter = analysis
        .static_dirs
        .get(Path::new("/app/locales"))
        .expect("missing locales PathGlob static_dir");
    assert!(locales_filter.accepts(Path::new("/app/locales/en.json")));
    assert!(!locales_filter.accepts(Path::new("/app/locales/notes.txt")));

    // Template literal PathGlob applies the literal `.js` suffix filter.
    let cmds_filter = analysis
        .static_dirs
        .get(Path::new("/app/cmds"))
        .expect("missing cmds PathGlob static_dir");
    assert!(cmds_filter.accepts(Path::new("/app/cmds/build.js")));
    assert!(!cmds_filter.accepts(Path::new("/app/cmds/other.mjs")));
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/cmds/build.js"))
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/cmds/other.mjs"))
    );
}

#[test]
fn eval_union_across_ternary_logical_and_call_sites() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const chosen = process.argv[2] ? 'a.txt' : 'b.txt';\n\
             fs.readFileSync(path.join(__dirname, chosen), 'utf8');\n\
             const fallback = process.env.CFG ?? 'fallback.txt';\n\
             fs.readFileSync(path.join(__dirname, fallback), 'utf8');\n\
             const load = (name) => fs.readFileSync(path.join(__dirname, name), 'utf8');\n\
             load('one.txt');\n\
             load('two.txt');\n",
        ),
        ("/app/a.txt", "a\n"),
        ("/app/b.txt", "b\n"),
        ("/app/fallback.txt", "fb\n"),
        ("/app/one.txt", "1\n"),
        ("/app/two.txt", "2\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/a.txt"),
            PathBuf::from("/app/b.txt"),
            PathBuf::from("/app/fallback.txt"),
            PathBuf::from("/app/one.txt"),
            PathBuf::from("/app/two.txt"),
        ])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn eval_plain_object_lookup_and_destructuring() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const cfg = { dir: 'assets', file: 'banner.txt', nested: { name: 'icon.svg' } };\n\
             const { dir } = cfg;\n\
             fs.readFileSync(path.join(__dirname, dir, cfg.file), 'utf8');\n\
             fs.readFileSync(path.join(__dirname, dir, cfg['nested'].name), 'utf8');\n\
             const mutated = { file: 'mutated.txt' };\n\
             mutated.file = 'changed.txt';\n\
             fs.readFileSync(path.join(__dirname, mutated.file), 'utf8');\n",
        ),
        ("/app/assets/banner.txt", "banner\n"),
        ("/app/assets/icon.svg", "<svg/>\n"),
        ("/app/mutated.txt", "should not match\n"),
        ("/app/changed.txt", "should not match\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/assets/banner.txt"),
            PathBuf::from("/app/assets/icon.svg"),
        ])
    );
}

#[test]
fn eval_for_of_candidate_arrays() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const files = ['first.txt', 'second.txt'];\n\
             for (const f of files) {\n\
               fs.readFileSync(path.join(__dirname, 'data', f), 'utf8');\n\
             }\n\
             for (const dir of ['alpha', 'beta']) {\n\
               fs.readdirSync(path.join(__dirname, 'dirs', dir));\n\
             }\n\
             const mods = ['./mod-a.cjs', './mod-b.cjs'];\n\
             for (const m of mods) {\n\
               require(m);\n\
             }\n\
             for (let bad of ['never.txt']) {\n\
               bad = 'reassigned.txt';\n\
               fs.readFileSync(path.join(__dirname, 'data', bad), 'utf8');\n\
             }\n",
        ),
        ("/app/data/first.txt", "1\n"),
        ("/app/data/second.txt", "2\n"),
        ("/app/data/never.txt", "nope\n"),
        ("/app/data/reassigned.txt", "nope\n"),
        ("/app/dirs/alpha/a.txt", "a\n"),
        ("/app/dirs/beta/b.txt", "b\n"),
        ("/app/mod-a.cjs", "module.exports = 'a';\n"),
        ("/app/mod-b.cjs", "module.exports = 'b';\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/data/first.txt"),
            PathBuf::from("/app/data/second.txt"),
        ])
    );
    assert!(
        analysis
            .static_dirs
            .contains_key(Path::new("/app/dirs/alpha"))
    );
    assert!(
        analysis
            .static_dirs
            .contains_key(Path::new("/app/dirs/beta"))
    );
    assert!(analysis.files.contains(&PathBuf::from("/app/mod-a.cjs")));
    assert!(analysis.files.contains(&PathBuf::from("/app/mod-b.cjs")));
}

#[test]
fn eval_bounded_same_file_param_propagation() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             function readAsset(name) {\n\
               return fs.readFileSync(path.join(__dirname, name), 'utf8');\n\
             }\n\
             function loadNested(file) {\n\
               return readAsset(file);\n\
             }\n\
             function tooDeep(file) {\n\
               return loadNested(file);\n\
             }\n\
             loadNested('depth2.txt');\n\
             tooDeep('depth3.txt');\n\
             function loadMod(id) {\n\
               return require(id);\n\
             }\n\
             module.exports = { loadMod };\n\
             loadMod('./known.cjs');\n",
        ),
        ("/app/depth2.txt", "2\n"),
        ("/app/depth3.txt", "3\n"),
        ("/app/known.cjs", "module.exports = 1;\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    // Depth <= 2 resolves cleanly; depth 3 hits the parameter propagation bound cleanly.
    assert!(analysis.data_files.contains(Path::new("/app/depth2.txt")));
    assert!(!analysis.data_files.contains(Path::new("/app/depth3.txt")));
    // Escaping wrapper still records the known call site AND keeps the strict dynamic warning.
    assert!(analysis.files.contains(&PathBuf::from("/app/known.cjs")));
    assert!(
        analysis
            .warnings
            .iter()
            .any(|w| w.strict && w.message.contains("`require(...)`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn thinpack_manifest_include_packs_js_modules_and_data_files_and_rejects_escapes() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","thinpack":{"include":["app-assets/**"]}}"#,
        ),
        ("/app/main.cjs", "require('dep');\n"),
        ("/app/app-assets/logo.svg", "<svg/>\n"),
        ("/app/outside-dep.txt", "must not escape dep\n"),
        (
            "/app/node_modules/dep/package.json",
            r#"{
                "name": "dep",
                "main": "index.cjs",
                "thinpack": {
                    "include": [
                        "dist/templates/**",
                        "bin/helper",
                        "../outside-dep.txt",
                        "../../outside-dep.txt",
                        "node_modules/nested/leak.js"
                    ]
                }
            }"#,
        ),
        ("/app/node_modules/dep/index.cjs", "module.exports = 1;\n"),
        (
            "/app/node_modules/dep/dist/templates/email.hbs",
            "<h1>hi</h1>\n",
        ),
        (
            "/app/node_modules/dep/dist/templates/render.cjs",
            "module.exports = require('./shared.cjs');\n",
        ),
        (
            "/app/node_modules/dep/dist/templates/shared.cjs",
            "module.exports = 'shared';\n",
        ),
        ("/app/node_modules/dep/bin/helper", "#!/bin/sh\necho ok\n"),
        (
            "/app/node_modules/dep/node_modules/nested/leak.js",
            "module.exports = 'leak';\n",
        ),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();

    // Root manifest `thinpack.include` is handled by CLI config so `--no-config`
    // works and root config is not applied twice.
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/app-assets/logo.svg"))
    );
    // Dependency manifest `thinpack.include` non-JS data files
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dep/dist/templates/email.hbs"))
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dep/bin/helper"))
    );
    // Dependency manifest `thinpack.include` JS module + transitive require
    assert!(analysis.files.contains(&PathBuf::from(
        "/app/node_modules/dep/dist/templates/render.cjs"
    )));
    assert!(analysis.files.contains(&PathBuf::from(
        "/app/node_modules/dep/dist/templates/shared.cjs"
    )));
    // Escapes and nested `node_modules` are rejected
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/outside-dep.txt"))
    );
    assert!(!analysis.files.contains(&PathBuf::from(
        "/app/node_modules/dep/node_modules/nested/leak.js"
    )));
    assert!(!analysis.data_files.contains(Path::new(
        "/app/node_modules/dep/node_modules/nested/leak.js"
    )));

    // Provenance attribution for `thinpack.include`
    let dep_manifest = PathBuf::from("/app/node_modules/dep/package.json");
    assert!(
        analysis.file_provenance[Path::new("/app/node_modules/dep/dist/templates/email.hbs")]
            .contains(&FileProvenance::PackageManifestAssets {
                manifest: dep_manifest.clone(),
                field: "thinpack.include",
            })
    );
    assert!(
        analysis.file_provenance[Path::new("/app/node_modules/dep/dist/templates/render.cjs")]
            .contains(&FileProvenance::PackageManifestAssets {
                manifest: dep_manifest,
                field: "thinpack.include",
            })
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn thinpack_manifest_with_adds_capabilities_and_warns_on_unknown() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app"}"#),
        ("/app/main.cjs", "require('dep');\n"),
        (
            "/app/node_modules/dep/package.json",
            r#"{
                "name": "dep",
                "main": "index.cjs",
                "thinpack": {
                    "with": ["crypto", "zlib", "not-a-real-cap"]
                }
            }"#,
        ),
        ("/app/node_modules/dep/index.cjs", "module.exports = 1;\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let manifest = PathBuf::from("/app/node_modules/dep/package.json");
    let expected_reason = CapabilityReason::PackageManifest;
    assert_eq!(expected_reason.to_string(), "package.json#thinpack");

    for cap in ["crypto", "zlib"] {
        assert!(analysis.global_modules.contains(cap), "missing {cap}");
        assert!(
            analysis
                .builtins
                .get(cap)
                .is_some_and(|files| files.contains(&manifest)),
            "missing builtin {cap}: {:?}",
            analysis.builtins
        );
        assert!(
            analysis
                .capability_reasons
                .get(cap)
                .and_then(|reasons| reasons.get(&expected_reason))
                .is_some_and(|files| files.contains(&manifest)),
            "missing capability reason for {cap}: {:?}",
            analysis.capability_reasons
        );
    }

    assert!(
        analysis.warnings.iter().any(|w| !w.strict
            && w.message.contains("thinpack.with")
            && w.message.contains("not-a-real-cap")),
        "expected unknown thinpack.with warning: {:?}",
        analysis.warnings
    );
}

#[test]
fn file_provenance_and_trace_roots_cover_all_provenance_variants() {
    let addon = "/app/node_modules/native-dep/prebuilds/linux-x64/node.napi.node";
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{
                "name": "app",
                "type": "module",
                "pkg": {"assets": ["pkg-assets/*.txt"]},
                "optionalDependencies": {"@scope/bin-linux-x64": "1.0.0"}
            }"#,
        ),
        (
            "/app/main.mjs",
            "import './static-esm.mjs';\n\
             import { createRequire } from 'node:module';\n\
             import { Worker } from 'node:worker_threads';\n\
             import fs from 'node:fs';\n\
             import path from 'node:path';\n\
             import loadAddon from 'node-gyp-build';\n\
             const req = createRequire(import.meta.url);\n\
             req('./static-cjs.cjs');\n\
             req.resolve('./resolved-only.txt');\n\
             await import('./dyn-esm.mjs');\n\
             new Worker(new URL('./worker.mjs', import.meta.url));\n\
             fs.readFileSync(path.join(import.meta.dirname, 'direct-asset.txt'), 'utf8');\n\
             fs.readdirSync(path.join(import.meta.dirname, 'scanned'));\n\
             loadAddon('/app/node_modules/native-dep');\n\
             req('fallback-dep');\n\
             const platPkg = globalThis.override || `@scope/bin-${process.platform}-${process.arch}`;\n\
             try { req.resolve(`${platPkg}/package.json`); } catch {}\n",
        ),
        ("/app/static-esm.mjs", "export const x = 1;\n"),
        ("/app/static-cjs.cjs", "module.exports = 2;\n"),
        ("/app/resolved-only.txt", "resolve only\n"),
        ("/app/dyn-esm.mjs", "export const dyn = 3;\n"),
        ("/app/worker.mjs", "export const w = 4;\n"),
        ("/app/direct-asset.txt", "asset\n"),
        ("/app/scanned/item.txt", "scanned item\n"),
        ("/app/pkg-assets/legacy.txt", "legacy\n"),
        ("/app/explicit-root.mjs", "export const e = 5;\n"),
        (
            "/app/traced-mod.mjs",
            "import './traced-dep.mjs';\nexport const t = 6;\n",
        ),
        ("/app/traced-dep.mjs", "export const td = 7;\n"),
        ("/app/traced-data.bin", "binary\n"),
        (
            "/app/node_modules/node-gyp-build/package.json",
            r#"{"name":"node-gyp-build","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/node-gyp-build/index.js",
            "module.exports = (dir) => dir;\n",
        ),
        (
            "/app/node_modules/native-dep/package.json",
            r#"{"name":"native-dep","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/native-dep/index.js",
            "module.exports = 1;\n",
        ),
        (addon, "fake addon"),
        (
            "/app/node_modules/fallback-dep/package.json",
            r#"{"name":"fallback-dep","main":"index.cjs","thinpack":{"include":["tp-assets/*.txt"]}}"#,
        ),
        (
            "/app/node_modules/fallback-dep/tp-assets/modern.txt",
            "modern\n",
        ),
        (
            "/app/node_modules/fallback-dep/index.cjs",
            "const k = process.argv[2];\nmodule.exports = () => require('./sub/' + k + '/index.cjs');\n",
        ),
        (
            "/app/node_modules/fallback-dep/sub/a/index.cjs",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/@scope/bin-linux-x64/package.json",
            r#"{"name":"@scope/bin-linux-x64","os":["linux"],"cpu":["x64"]}"#,
        ),
        ("/app/node_modules/@scope/bin-linux-x64/tool", "elf"),
    ]);

    let dirs = MemoryDirectories { fs: &fs };
    let roots = [PathBuf::from("/app/explicit-root.mjs")];
    let trace_roots = [
        PathBuf::from("/app/traced-mod.mjs"),
        PathBuf::from("/app/traced-data.bin"),
    ];
    let target = TargetPlatform::new("linux", "x64", Some("glibc"));
    let options = AnalyzeOptions::new()
        .with_roots(&roots)
        .with_trace_roots(&trace_roots)
        .with_static_dirs(&dirs)
        .with_target(target);
    let analysis = analyze_with(Path::new("/app/main.mjs"), &fs, &options).unwrap();

    let app = Path::new("/app");
    let main = PathBuf::from("/app/main.mjs");
    let app_manifest = PathBuf::from("/app/package.json");

    let has = |path: &str, expected: &FileProvenance| {
        analysis
            .file_provenance
            .get(Path::new(path))
            .is_some_and(|set| set.contains(expected))
    };

    assert!(has("/app/main.mjs", &FileProvenance::Entry));
    assert!(has(
        "/app/explicit-root.mjs",
        &FileProvenance::ExplicitInclude
    ));
    assert!(has("/app/traced-mod.mjs", &FileProvenance::TraceManifest));
    assert!(has("/app/traced-data.bin", &FileProvenance::TraceManifest));
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/traced-data.bin"))
    );
    assert!(has(
        "/app/traced-dep.mjs",
        &FileProvenance::StaticImport {
            from: PathBuf::from("/app/traced-mod.mjs"),
            specifier: "./traced-dep.mjs".to_owned(),
        }
    ));
    assert!(has(
        "/app/static-esm.mjs",
        &FileProvenance::StaticImport {
            from: main.clone(),
            specifier: "./static-esm.mjs".to_owned(),
        }
    ));
    assert!(has(
        "/app/static-cjs.cjs",
        &FileProvenance::StaticRequire {
            from: main.clone(),
            specifier: "./static-cjs.cjs".to_owned(),
        }
    ));
    assert!(has(
        "/app/dyn-esm.mjs",
        &FileProvenance::DynamicImport {
            from: main.clone(),
            specifier: "./dyn-esm.mjs".to_owned(),
        }
    ));
    assert!(has(
        "/app/resolved-only.txt",
        &FileProvenance::ResolveOnly {
            from: main.clone(),
            specifier: "./resolved-only.txt".to_owned(),
        }
    ));
    assert!(has(
        "/app/worker.mjs",
        &FileProvenance::Worker { from: main.clone() }
    ));
    assert!(has(
        "/app/direct-asset.txt",
        &FileProvenance::StaticAsset {
            from: main.clone(),
            api: "fs.readFileSync",
        }
    ));
    assert!(has(
        "/app/scanned/item.txt",
        &FileProvenance::StaticDir {
            from: main.clone(),
            dir: PathBuf::from("/app/scanned"),
        }
    ));
    assert!(has(
        addon,
        &FileProvenance::NativeAddon {
            from: main.clone(),
            loader: "node-gyp-build",
        }
    ));
    assert!(has(
        "/app/pkg-assets/legacy.txt",
        &FileProvenance::PackageManifestAssets {
            manifest: app_manifest,
            field: "pkg.assets",
        }
    ));
    assert!(has(
        "/app/node_modules/fallback-dep/tp-assets/modern.txt",
        &FileProvenance::PackageManifestAssets {
            manifest: PathBuf::from("/app/node_modules/fallback-dep/package.json"),
            field: "thinpack.include",
        }
    ));
    assert!(has(
        "/app/node_modules/fallback-dep/sub/a/index.cjs",
        &FileProvenance::PackageFallback {
            from: PathBuf::from("/app/node_modules/fallback-dep/index.cjs"),
            package_root: PathBuf::from("/app/node_modules/fallback-dep"),
        }
    ));
    assert!(has(
        "/app/node_modules/@scope/bin-linux-x64/tool",
        &FileProvenance::PlatformOptionalPackage {
            from: main.clone(),
            package: "@scope/bin-linux-x64".to_owned(),
        }
    ));
    assert!(has("/app/package.json", &FileProvenance::PackageMetadata));

    // Verify human-readable `describe` and `Display` formatting.
    assert_eq!(FileProvenance::Entry.describe(app), "entry");
    assert_eq!(
        FileProvenance::ExplicitInclude.describe(app),
        "explicit include"
    );
    assert_eq!(FileProvenance::TraceManifest.describe(app), "runtime trace");
    assert_eq!(
        FileProvenance::StaticImport {
            from: main.clone(),
            specifier: "./static-esm.mjs".to_owned(),
        }
        .describe(app),
        "import `./static-esm.mjs` from main.mjs"
    );
    assert_eq!(
        FileProvenance::StaticAsset {
            from: main.clone(),
            api: "fs.readFileSync",
        }
        .describe(app),
        "fs.readFileSync in main.mjs"
    );
    assert_eq!(
        FileProvenance::NativeAddon {
            from: main,
            loader: "node-gyp-build",
        }
        .to_string(),
        "node-gyp-build addon from /app/main.mjs"
    );
    assert_eq!(CapabilityReason::TraceManifest.to_string(), "runtime trace");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single negative fixture verifies every deleted unsound AST heuristic at once"
)]
fn deleted_unsound_ast_heuristics_are_absent() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app"}"#),
        (
            "/app/main.cjs",
            r"const fs = require('node:fs');
const path = require('node:path');
const { existsSync } = require('node:fs');
const { Worker: NodeWorker } = require('node:worker_threads');
const opts = require('./cross-file-opts.cjs');
const helper = require('./path-helper.cjs');

// Receiver-blind `this.path_app` guessing is gone
class Config {
  constructor() {
    this.path_app = path.join(__dirname, 'from-this');
    fs.readFileSync(path.join(this.path_app, 'secret.txt'));
  }
}
new Config();

// Cross-file `constants.rs` guessing and `path_calls.rs` JS interpreter are gone
fs.readFileSync(path.join(__dirname, opts.FILE));
fs.readFileSync(path.join(helper.getDir(), 'from-helper.txt'));

// Arbitrary call-argument vacuuming (`static_argument_assets`) is gone
helper.noop(path.join(__dirname, 'arg-file.txt'));
helper.noop({ dir: path.join(__dirname, 'arg-dir') });

// Global string-literal `.d.ts` scanning (`sibling_declaration`) is gone
console.log('types.d.ts');

// `existsSync` ancestor climb / probe (`record_fs_probe`) is gone
for (const dir of [path.join(__dirname, 'probed')]) {
  if (existsSync(path.join(dir, 'marker.txt'))) console.log(dir);
}

// `path.dirname(require.resolve('widget'))` (`record_package_root`) is gone
console.log(path.dirname(require.resolve('widget')));

// `require('wrapper')('./rel.cjs')` (`record_factory_relative_path`) is gone
require('wrapper')('./factory-target.cjs');

// Unused binding file scanning (`record_static_value_file`) is gone
console.log(path.join(__dirname, 'bin', 'jq'));

// `this.getWorkerPath()` method return (`npkill`) is gone
class Svc {
  getWorkerPath() { return path.join(__dirname, 'method-worker.cjs'); }
  start() { new NodeWorker(this.getWorkerPath()); }
}
new Svc().start();

// `pkg.bin[name]` manifest taint tracking is gone
const binPkgPath = require.resolve('bintest/package.json');
const binPkg = require(binPkgPath);
require(path.resolve(path.dirname(binPkgPath), binPkg.bin.cli));
",
        ),
        (
            "/app/cross-file-opts.cjs",
            "module.exports = { FILE: 'cross-file.txt' };\n",
        ),
        (
            "/app/path-helper.cjs",
            "const path = require('node:path');\nexports.getDir = () => path.join(__dirname, 'helper-dir');\nexports.noop = () => {};\n",
        ),
        ("/app/from-this/secret.txt", "no\n"),
        ("/app/cross-file.txt", "no\n"),
        ("/app/helper-dir/from-helper.txt", "no\n"),
        ("/app/arg-file.txt", "no\n"),
        ("/app/arg-dir/inside.txt", "no\n"),
        ("/app/types.d.ts", "declare const x: number;\n"),
        ("/app/probed/marker.txt", "no\n"),
        ("/app/factory-target.cjs", "module.exports = 1;\n"),
        ("/app/bin/jq", "fake bin\n"),
        ("/app/method-worker.cjs", "module.exports = 1;\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "module.exports = 1;\n",
        ),
        ("/app/node_modules/widget/extra.txt", "no\n"),
        (
            "/app/node_modules/wrapper/package.json",
            r#"{"name":"wrapper","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/wrapper/index.cjs",
            "module.exports = (x) => x;\n",
        ),
        (
            "/app/node_modules/bintest/package.json",
            r#"{"name":"bintest","bin":{"cli":"./bin-entry.cjs"}}"#,
        ),
        (
            "/app/node_modules/bintest/bin-entry.cjs",
            "module.exports = 1;\n",
        ),
    ]);

    let analysis = analyze_target_with_dirs(
        Path::new("/app/main.cjs"),
        &fs,
        TargetPlatform::new("linux", "x64", Some("glibc")),
    )
    .unwrap();

    for forbidden in [
        "/app/from-this/secret.txt",
        "/app/cross-file.txt",
        "/app/helper-dir/from-helper.txt",
        "/app/arg-file.txt",
        "/app/arg-dir/inside.txt",
        "/app/types.d.ts",
        "/app/probed/marker.txt",
        "/app/node_modules/widget/extra.txt",
        "/app/factory-target.cjs",
        "/app/bin/jq",
        "/app/method-worker.cjs",
        "/app/node_modules/bintest/bin-entry.cjs",
    ] {
        let path = PathBuf::from(forbidden);
        assert!(
            !analysis.files.contains(&path) && !analysis.data_files.contains(&path),
            "deleted heuristic unexpectedly packed {forbidden}"
        );
    }
    assert!(
        analysis.static_dirs.is_empty(),
        "unexpected static_dirs: {:?}",
        analysis.static_dirs
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single negative fixture verifies every deleted framework heuristic at once"
)]
fn deleted_framework_specific_magic_is_absent() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","oclif":{"commands":"./oclif-cmds","helpClass":"./oclif-help.cjs"}}"#,
        ),
        (
            "/app/main.cjs",
            "const yargs = require('yargs');\n\
             const requireDirectory = require('require-directory');\n\
             const pino = require('pino');\n\
             const { Worker: ThreadsWorker } = require('threads');\n\
             const importLazy = require('import-lazy')(require);\n\
             yargs.commandDir('./yargs-cmds');\n\
             requireDirectory(module, './rd-routes');\n\
             pino({ transport: { target: 'pino-pretty' } });\n\
             new ThreadsWorker('./threads-worker.cjs');\n\
             importLazy('lazy-dep');\n",
        ),
        ("/app/oclif-cmds/hello.cjs", "module.exports = 1;\n"),
        ("/app/oclif-help.cjs", "module.exports = 1;\n"),
        ("/app/yargs-cmds/run.cjs", "module.exports = 1;\n"),
        ("/app/rd-routes/home.cjs", "module.exports = 1;\n"),
        ("/app/threads-worker.cjs", "module.exports = 1;\n"),
        (
            "/app/node_modules/yargs/package.json",
            r#"{"name":"yargs","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/yargs/index.js",
            "module.exports = { commandDir() {} };\n",
        ),
        (
            "/app/node_modules/require-directory/package.json",
            r#"{"name":"require-directory","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/require-directory/index.js",
            "module.exports = () => ({});\n",
        ),
        (
            "/app/node_modules/pino/package.json",
            r#"{"name":"pino","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/pino/index.js",
            "module.exports = () => {};\n",
        ),
        (
            "/app/node_modules/pino-pretty/package.json",
            r#"{"name":"pino-pretty","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/pino-pretty/index.js",
            "module.exports = () => {};\n",
        ),
        (
            "/app/node_modules/threads/package.json",
            r#"{"name":"threads","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/threads/index.js",
            "module.exports = { Worker: class {} };\n",
        ),
        (
            "/app/node_modules/import-lazy/package.json",
            r#"{"name":"import-lazy","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/import-lazy/index.js",
            "module.exports = (fn) => (id) => () => fn(id);\n",
        ),
        (
            "/app/node_modules/lazy-dep/package.json",
            r#"{"name":"lazy-dep","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/lazy-dep/index.js",
            "module.exports = 1;\n",
        ),
    ]);

    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    for forbidden in [
        "/app/oclif-cmds/hello.cjs",
        "/app/oclif-help.cjs",
        "/app/yargs-cmds/run.cjs",
        "/app/rd-routes/home.cjs",
        "/app/node_modules/pino-pretty/index.js",
        "/app/threads-worker.cjs",
        "/app/node_modules/lazy-dep/index.js",
    ] {
        let path = PathBuf::from(forbidden);
        assert!(
            !analysis.files.contains(&path) && !analysis.data_files.contains(&path),
            "deleted framework magic unexpectedly packed {forbidden}"
        );
    }
    assert!(
        analysis.static_dirs.is_empty(),
        "unexpected static_dirs: {:?}",
        analysis.static_dirs
    );
}

#[test]
fn eval_cycle_guards_prevent_stack_overflow_in_lazy_wrappers_and_tdz_suffixes() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\n\
             function selfWrap() { const d = selfWrap(); return d; }\n\
             function mutA() { const d = mutB(); return d; }\n\
             function mutB() { const d = mutA(); return d; }\n\
             selfWrap();\n\
             mutA();\n\
             const tdzA = tdzB;\n\
             const tdzB = tdzA;\n\
             path.join(__dirname, 'sub', tdzA);\n\
             require('./sub/' + tdzA);\n",
        ),
        ("/app/sub/ok.cjs", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.files.contains(&PathBuf::from("/app/main.cjs")));
}

struct SymlinkMemoryFs {
    inner: MemoryFs,
    symlinks: BTreeMap<PathBuf, PathBuf>,
}

impl SymlinkMemoryFs {
    fn new(files: &[(&str, &str)], symlinks: &[(&str, &str)]) -> Self {
        let mut inner = MemoryFs::new(files);
        let mut links = BTreeMap::new();
        for (link, target) in symlinks {
            let link_path = PathBuf::from(link);
            let mut ancestor = link_path.parent();
            while let Some(dir) = ancestor {
                if !inner.directories.insert(dir.to_path_buf()) {
                    break;
                }
                ancestor = dir.parent();
            }
            links.insert(link_path, PathBuf::from(target));
        }
        Self {
            inner,
            symlinks: links,
        }
    }

    fn resolve_target(&self, path: &Path) -> PathBuf {
        let mut current = PathBuf::new();
        for component in path.components() {
            current.push(component.as_os_str());
            if let Some(target) = self.symlinks.get(&current) {
                current = target.clone();
            }
        }
        thinpack_resolve::normalize(&current)
    }
}

impl FileSystem for SymlinkMemoryFs {
    fn is_file(&self, path: &Path) -> bool {
        self.inner.is_file(&self.resolve_target(path))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.inner.is_dir(&self.resolve_target(path))
    }

    fn is_symlink(&self, path: &Path) -> bool {
        self.symlinks.contains_key(path)
    }

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        let resolved = self.resolve_target(path);
        if self.inner.is_file(&resolved) || self.inner.is_dir(&resolved) {
            Ok(resolved)
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.inner.read(&self.resolve_target(path))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let resolved = self.resolve_target(path);
        let mut entries: BTreeSet<PathBuf> = self
            .inner
            .read_dir(&resolved)?
            .into_iter()
            .map(|entry| {
                entry
                    .strip_prefix(&resolved)
                    .map_or_else(|_| entry.clone(), |rel| path.join(rel))
            })
            .collect();
        for link in self.symlinks.keys() {
            if link.parent() == Some(path) {
                entries.insert(link.clone());
            }
        }
        Ok(entries.into_iter().collect())
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        self.inner.format_override(&self.resolve_target(path))
    }
}

#[test]
fn manifest_patterns_reject_symlink_escapes_in_thinpack_include_and_pkg_assets() {
    let fs = SymlinkMemoryFs::new(
        &[
            (
                "/app/package.json",
                r#"{
                    "name": "app",
                    "pkg": {
                        "assets": [
                            "safe.txt",
                            "link-file.txt",
                            "link-dir/secret.txt",
                            "link-dir/**/*.txt",
                            "assets/**/*.txt"
                        ]
                    }
                }"#,
            ),
            ("/app/main.cjs", "require('dep');\n"),
            ("/app/safe.txt", "safe\n"),
            ("/app/assets/good.txt", "good\n"),
            ("/outside/secret.txt", "top-secret\n"),
            (
                "/app/node_modules/dep/package.json",
                r#"{
                    "name": "dep",
                    "main": "index.cjs",
                    "thinpack": {
                        "include": [
                            "ok.txt",
                            "link-file.txt",
                            "link-dir",
                            "link-dir/secret.txt",
                            "link-dir/**/*.txt",
                            "data/**/*.txt"
                        ]
                    }
                }"#,
            ),
            ("/app/node_modules/dep/index.cjs", "module.exports = 1;\n"),
            ("/app/node_modules/dep/ok.txt", "ok\n"),
            ("/app/node_modules/dep/data/real.txt", "real\n"),
        ],
        &[
            ("/app/link-file.txt", "/outside/secret.txt"),
            ("/app/link-dir", "/outside"),
            ("/app/assets/escape.txt", "/outside/secret.txt"),
            ("/app/node_modules/dep/link-file.txt", "/outside/secret.txt"),
            ("/app/node_modules/dep/link-dir", "/outside"),
            (
                "/app/node_modules/dep/data/escape.txt",
                "/outside/secret.txt",
            ),
        ],
    );

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.data_files.contains(Path::new("/app/safe.txt")));
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/assets/good.txt"))
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dep/ok.txt"))
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dep/data/real.txt"))
    );
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/outside/secret.txt")),
        "symlink escaped into payload: {:?}",
        analysis.data_files
    );
}

#[test]
fn eval_for_of_rejects_mutated_and_exported_arrays() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const ok = ['ok.txt'];\n\
             if (ok.length && ok.includes('ok.txt')) { const first = ok[0]; void first; }\n\
             for (const f of ok) fs.readFileSync(path.join(__dirname, f));\n\
             const pushed = ['pushed.txt']; pushed.push('extra.txt');\n\
             for (const f of pushed) fs.readFileSync(path.join(__dirname, f));\n\
             const popped = ['popped.txt']; popped.pop();\n\
             for (const f of popped) fs.readFileSync(path.join(__dirname, f));\n\
             const spliced = ['spliced.txt']; spliced.splice(0, 1);\n\
             for (const f of spliced) fs.readFileSync(path.join(__dirname, f));\n\
             const assigned = ['assigned.txt']; assigned[0] = 'other.txt';\n\
             for (const f of assigned) fs.readFileSync(path.join(__dirname, f));\n\
             const deleted = ['deleted.txt']; delete deleted[0];\n\
             for (const f of deleted) fs.readFileSync(path.join(__dirname, f));\n\
             const escaped = ['escaped.txt']; mutate(escaped);\n\
             for (const f of escaped) fs.readFileSync(path.join(__dirname, f));\n\
             const aliased = ['aliased.txt']; const ref = aliased; void ref;\n\
             for (const f of aliased) fs.readFileSync(path.join(__dirname, f));\n\
             const exported = ['exported.txt']; module.exports = exported;\n\
             for (const f of exported) fs.readFileSync(path.join(__dirname, f));\n",
        ),
        ("/app/ok.txt", "ok\n"),
        ("/app/pushed.txt", "no\n"),
        ("/app/popped.txt", "no\n"),
        ("/app/spliced.txt", "no\n"),
        ("/app/assigned.txt", "no\n"),
        ("/app/deleted.txt", "no\n"),
        ("/app/escaped.txt", "no\n"),
        ("/app/aliased.txt", "no\n"),
        ("/app/exported.txt", "no\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/ok.txt")])
    );
}

#[test]
fn eval_object_soundness_rejects_delete_updates_getters_prototype_keys_and_supports_large_tables() {
    let mut big_table = String::from("const big = {\n");
    for i in 0..200 {
        let _ = writeln!(big_table, "  k{i}: 'v{i}',");
    }
    big_table.push_str("  target: 'large-hit.txt',\n};\n");

    let source = format!(
        "const fs = require('node:fs');\n\
         const path = require('node:path');\n\
         {big_table}\n\
         fs.readFileSync(path.join(__dirname, big.target));\n\
         fs.readFileSync(path.join(__dirname, ({{ file: 'old.txt', file: 'last-wins.txt' }}).file));\n\
         const del = {{ file: 'del.txt' }}; delete del.file;\n\
         fs.readFileSync(path.join(__dirname, del.file));\n\
         const chained = {{ nested: {{ file: 'chained.txt' }} }}; chained.nested.file = 'x';\n\
         fs.readFileSync(path.join(__dirname, chained.nested.file));\n\
         const delNested = {{ nested: {{ file: 'del-nested.txt' }} }}; delete delNested.nested.file;\n\
         fs.readFileSync(path.join(__dirname, delNested.nested.file));\n\
         const inc = {{ count: 1, file: 'inc.txt' }}; inc.count++;\n\
         fs.readFileSync(path.join(__dirname, inc.file));\n\
         const getter = {{ get file() {{ return 'getter.txt'; }} }};\n\
         fs.readFileSync(path.join(__dirname, getter.file));\n\
         if ({{}}.toString) require('./proto-live.cjs');\n\
         const plain = {{ a: 1 }};\n\
         if (plain.hasOwnProperty) require('./has-own-live.cjs');\n\
         if (!({{ a: 1 }}) || !([1, 2])) require('./dead-obj-arr.cjs');\n\
         const nonNull = ({{ a: 1 }}) ?? require('./dead-obj-arr.cjs');\n\
         const nonNullArr = [1, 2] ?? require('./dead-obj-arr.cjs');\n\
         void [nonNull, nonNullArr];\n"
    );

    let fs = MemoryFs::new(&[
        ("/app/main.cjs", source.as_str()),
        ("/app/large-hit.txt", "ok\n"),
        ("/app/last-wins.txt", "ok\n"),
        ("/app/old.txt", "no\n"),
        ("/app/del.txt", "no\n"),
        ("/app/chained.txt", "no\n"),
        ("/app/del-nested.txt", "no\n"),
        ("/app/inc.txt", "no\n"),
        ("/app/getter.txt", "no\n"),
        ("/app/proto-live.cjs", "module.exports = 1;\n"),
        ("/app/has-own-live.cjs", "module.exports = 2;\n"),
        ("/app/dead-obj-arr.cjs", "module.exports = 3;\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/large-hit.txt")])
    );
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/proto-live.cjs"))
    );
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/has-own-live.cjs"))
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/dead-obj-arr.cjs"))
    );
}

#[test]
fn eval_path_join_and_dirname_truthiness_matches_node() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\n\
             if (path.join('')) require('./join-empty.cjs');\n\
             if (path.join('a', '..')) require('./join-dot.cjs');\n\
             if (path.dirname('foo')) require('./dirname-dot.cjs');\n",
        ),
        ("/app/join-empty.cjs", "module.exports = 1;\n"),
        ("/app/join-dot.cjs", "module.exports = 2;\n"),
        ("/app/dirname-dot.cjs", "module.exports = 3;\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for expected in [
        "/app/join-empty.cjs",
        "/app/join-dot.cjs",
        "/app/dirname-dot.cjs",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(expected)),
            "missing truthy branch {expected}: {:?}",
            analysis.files
        );
    }
}

#[test]
fn eval_path_glob_prefix_folding_post_dynamic_separators_and_chained_relative_suffix() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app"}"#),
        (
            "/app/sub/main.cjs",
            "const path = require('node:path');\n\
             const name = process.argv[2];\n\
             const dir = process.argv[3];\n\
             require(path.join(__dirname, `../secret/${name}.json`));\n\
             require(path.join(__dirname, `${dir}/foo.json`));\n\
             require(path.join(__dirname, '../' + dir + '/foo.json'));\n\
             require('./mods/' + name + '.' + 'js');\n",
        ),
        ("/app/secret/a.json", "{}\n"),
        ("/app/secret/b.txt", "no\n"),
        ("/app/sub/local.json", "must not match\n"),
        ("/app/sub/mods/ok.js", "module.exports = 1;\n"),
        ("/app/sub/mods/skip.cjs", "module.exports = 2;\n"),
    ]);

    let analysis = analyze(Path::new("/app/sub/main.cjs"), &fs).unwrap();

    // `../secret/${name}.json` folds `../secret` onto `__dirname` accurately
    // instead of dropping it into `/app/sub`.
    assert!(!analysis.static_dirs.contains_key(Path::new("/app/sub")));
    let secret = analysis
        .static_dirs
        .get(Path::new("/app/secret"))
        .expect("missing /app/secret PathGlob");
    assert!(secret.accepts(Path::new("/app/secret/a.json")));
    assert!(!secret.accepts(Path::new("/app/secret/b.txt")));

    // Chained `'./mods/' + name + '.' + 'js'` accumulates `.js` before extension check.
    let mods = analysis
        .static_dirs
        .get(Path::new("/app/sub/mods"))
        .expect("missing /app/sub/mods glob");
    assert!(mods.accepts(Path::new("/app/sub/mods/ok.js")));
    assert!(!mods.accepts(Path::new("/app/sub/mods/skip.cjs")));

    // `${dir}/foo.json` and `'../' + dir + '/foo.json'` stay unanalyzed (warning).
    assert!(
        analysis
            .warnings
            .iter()
            .any(|w| w.strict && w.message.contains("`require(...)`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn eval_method_calls_respect_this_boundaries_and_private_vs_public_confinement() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             class Outer {\n\
               #readPrivate(file) { fs.readFileSync(path.join(__dirname, file)); }\n\
               readPublic(file) { fs.readFileSync(path.join(__dirname, file)); }\n\
               load(id) { return require(id); }\n\
               run() {\n\
                 this.#readPrivate('priv.txt');\n\
                 this.readPublic('pub.txt');\n\
                 const cb = () => this.load('./from-arrow.cjs');\n\
                 const fn = function() { this.load('./from-fn.cjs'); };\n\
                 class Inner { go() { this.load('./from-inner.cjs'); } }\n\
                 return [cb, fn, Inner];\n\
               }\n\
             }\n\
             new Outer().run();\n",
        ),
        ("/app/priv.txt", "ok\n"),
        ("/app/pub.txt", "no\n"),
        ("/app/from-arrow.cjs", "module.exports = 1;\n"),
        ("/app/from-fn.cjs", "module.exports = 2;\n"),
        ("/app/from-inner.cjs", "module.exports = 3;\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    // Private method is confined; public method on instantiated class is not.
    assert!(analysis.data_files.contains(Path::new("/app/priv.txt")));
    assert!(!analysis.data_files.contains(Path::new("/app/pub.txt")));
    // Lexical `this` in arrow belongs to `Outer`; nested `function` and `Inner` do not.
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/from-arrow.cjs"))
    );
    assert!(!analysis.files.contains(&PathBuf::from("/app/from-fn.cjs")));
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/from-inner.cjs"))
    );
}

#[test]
fn root_thinpack_manifest_is_ignored_while_dependency_thinpack_is_honored() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","thinpack":{"include":["root-only.txt"],"with":["zlib"]}}"#,
        ),
        ("/app/main.cjs", "require('dep');\n"),
        ("/app/root-only.txt", "root\n"),
        (
            "/app/node_modules/dep/package.json",
            r#"{"name":"dep","main":"index.cjs","thinpack":{"include":["dep-only.txt"],"with":["crypto"]}}"#,
        ),
        ("/app/node_modules/dep/index.cjs", "module.exports = 1;\n"),
        ("/app/node_modules/dep/dep-only.txt", "dep\n"),
    ]);

    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/root-only.txt"))
    );
    assert!(!analysis.global_modules.contains("zlib"));
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dep/dep-only.txt"))
    );
    assert!(analysis.global_modules.contains("crypto"));
    assert!(analysis.capability_reasons["crypto"].contains_key(&CapabilityReason::PackageManifest));
}

#[test]
fn process_mutation_and_shadowed_module_or_path_to_file_url_checks() {
    let target = TargetPlatform::new("linux", "x64", Some("glibc"));
    for (entry, mutation) in [
        ("/app/a.cjs", "process[key] = 'win32';"),
        ("/app/b.cjs", "globalThis.process.platform = 'win32';"),
        (
            "/app/c.cjs",
            "const proc = require('process'); proc.platform = 'win32';",
        ),
        (
            "/app/d.mjs",
            "import proc from 'node:process'; proc.platform = 'win32';",
        ),
    ] {
        let source = format!(
            "{mutation}\n\
             if (process.platform === 'win32') {{ import('./win.cjs'); }}\n"
        );
        let fs = MemoryFs::new(&[
            (entry, source.as_str()),
            ("/app/win.cjs", "module.exports = 1;\n"),
        ]);
        let analysis = analyze_with(
            Path::new(entry),
            &fs,
            &AnalyzeOptions::new().with_target(target),
        )
        .unwrap();
        assert!(
            analysis.files.contains(&PathBuf::from("/app/win.cjs")),
            "{mutation} should prevent pruning process.platform branch"
        );
    }

    // Shadowed `module.require`, shadowed `process.getBuiltinModule`, proven
    // `globalThis.process.getBuiltinModule` / imported `node:process`, and
    // local non-`node:url` `pathToFileURL`.
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import proc from 'node:process';\n\
             const module = { require() {} };\n\
             module.require('node:zlib');\n\
             { const process = { getBuiltinModule() {} }; process.getBuiltinModule('node:events'); }\n\
             globalThis.process.getBuiltinModule('node:sea');\n\
             proc.getBuiltinModule('node:path');\n\
             function pathToFileURL(x) { return x; }\n\
             await import(pathToFileURL('./fake.mjs'));\n",
        ),
        ("/app/fake.mjs", "export const x = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(!analysis.builtins.contains_key("zlib"));
    assert!(!analysis.builtins.contains_key("events"));
    assert!(analysis.builtins.contains_key("sea"));
    assert!(analysis.builtins.contains_key("path"));
    assert!(!analysis.files.contains(&PathBuf::from("/app/fake.mjs")));
}

#[test]
fn deep_fluent_call_chain_does_not_reset_eval_depth() {
    let chain = format!("builder{}", ".step(0)".repeat(60));
    let mut nested_url = String::from("import.meta.url");
    for _ in 0..40 {
        nested_url = format!("fileURLToPath({nested_url})");
    }
    let source = format!(
        "import {{ fileURLToPath }} from 'node:url';\n\
         const builder = {{}};\n\
         if ({chain}) {{ console.log('ok'); }}\n\
         await import({nested_url});\n"
    );
    let fs = MemoryFs::new(&[("/app/main.mjs", source.as_str())]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.builtins.contains_key("url"));
}
