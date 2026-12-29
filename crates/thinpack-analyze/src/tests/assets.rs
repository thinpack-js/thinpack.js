use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{AnalyzeOptions, Error, StaticDir, analyze, analyze_with};

use super::{MemoryFs, analyze_roots, analyze_with_dirs};

#[test]
fn records_static_dirname_assets_and_ignores_dynamic_paths() {
    for (entry, source, asset_path, asset_contents, expected_data) in [
        (
            "/app/main.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, 'data.css'), 'utf8');\n",
            "/app/data.css",
            "body {}\n",
            Some("/app/data.css"),
        ),
        (
            "/app/nested/main.cjs",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, '/public/style.css'), 'utf8');\n",
            "/app/nested/public/style.css",
            "body {}\n",
            Some("/app/nested/public/style.css"),
        ),
        (
            "/app/main.js",
            // Control for the join case: `path.resolve` drops the module directory.
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.resolve(__dirname, '/public/style.css'), 'utf8');\n",
            "/public/style.css",
            "body {}\n",
            Some("/public/style.css"),
        ),
        (
            "/app/main.js",
            "const fs = require('node:fs');\nfs.readFileSync(__dirname + '/data.css', 'utf8');\n",
            "/app/data.css",
            "body {}\n",
            Some("/app/data.css"),
        ),
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nconst wasmPath = `${__dirname}/one_ini_bg.wasm`;\nfs.readFileSync(wasmPath);\n",
            "/app/one_ini_bg.wasm",
            "wasm",
            Some("/app/one_ini_bg.wasm"),
        ),
        (
            "/app/main.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, name), 'utf8');\n",
            "/app/data.css",
            "body {}\n",
            None,
        ),
    ] {
        let fs = MemoryFs::new(&[(entry, source), (asset_path, asset_contents)]);
        let analysis = analyze(Path::new(entry), &fs).unwrap();
        let expected = expected_data
            .map(PathBuf::from)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(analysis.data_files, expected, "{entry}: {source}");
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn records_assets_only_from_the_stable_module_directory() {
    let entry = Path::new("/app/main.mjs");
    let builtin = "import { join } from 'node:path';";
    for (join, change, expected) in [
        (builtin, "", true),
        (builtin, "import.meta.dirname = '/app/other';", false),
        (
            builtin,
            "const meta = import.meta; meta.dirname = '/app/other';",
            false,
        ),
        (
            "function join() { return '/app/other/template.txt'; }",
            "",
            false,
        ),
    ] {
        let source = format!(
            "import {{ readFileSync }} from 'node:fs';
             {join}
             {change}
             readFileSync(join(import.meta.dirname, 'template.txt'));"
        );
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", &source),
            ("/app/template.txt", "template"),
        ]);
        let analysis = analyze(entry, &fs).unwrap();
        assert_eq!(
            analysis.data_files.contains(Path::new("/app/template.txt")),
            expected
        );
    }
}

#[test]
fn using_import_meta_as_a_value_keeps_static_dirname_assets() {
    for value_use in [
        "typeof import.meta;",
        "console.log(import.meta);",
        "function accept(meta) { return meta; }\naccept(import.meta);",
        "console.log(import.meta.resolve('node:fs'));",
    ] {
        let source = format!(
            "import {{ readFileSync }} from 'node:fs';\n\
             import {{ join }} from 'node:path';\n\
             {value_use}\n\
             readFileSync(join(import.meta.dirname, 'data.txt'));"
        );
        let fs = MemoryFs::new(&[("/app/main.mjs", &source), ("/app/data.txt", "data\n")]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/data.txt")),
            "{value_use}: {:?}",
            analysis.data_files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{value_use}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn writes_through_import_meta_aliases_keep_assets_unproven() {
    for change in [
        "import.meta.dirname = '/app/other';",
        "const meta = import.meta;\nmeta.dirname = '/app/other';",
        "const meta = import.meta;\nmeta['dirname'] = '/app/other';",
        "const meta = import.meta;\nconst alias = meta;\nalias.filename = '/app/other';",
        "let meta;\nmeta = import.meta;\nmeta.dirname = '/app/other';",
        "delete import.meta.dirname;",
    ] {
        let source = format!(
            "import {{ readFileSync }} from 'node:fs';\n\
             import {{ join }} from 'node:path';\n\
             {change}\n\
             readFileSync(join(import.meta.dirname, 'template.txt'));"
        );
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", &source),
            ("/app/template.txt", "template"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            !analysis.data_files.contains(Path::new("/app/template.txt")),
            "{change}: {:?}",
            analysis.data_files
        );
    }
}

#[test]
fn module_url_assets_resolve_against_import_meta_resolve_package_urls() {
    for source in [
        "import { fileURLToPath } from 'node:url';\n\
         import fs from 'node:fs';\n\
         const p = fileURLToPath(new URL('configuration_schema.json', import.meta.resolve('oxlint/package.json')));\n\
         console.log('path', p, 'exists', fs.existsSync(p));\n",
        "const p = new URL('configuration_schema.json', import.meta.resolve('oxlint/package.json'));\n\
         console.log(p);\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"name":"app","type":"module"}"#),
            ("/app/main.mjs", source),
            (
                "/app/node_modules/oxlint/package.json",
                r#"{"name":"oxlint","version":"1.98.0","exports":{"./package.json":"./package.json"}}"#,
            ),
            ("/app/node_modules/oxlint/configuration_schema.json", "{}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new(
                "/app/node_modules/oxlint/configuration_schema.json"
            )),
            "{source}: {:?}",
            analysis.data_files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }

    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        (
            "/app/node_modules/vite-plus/package.json",
            r#"{"name":"vite-plus","type":"module","main":"dist/editor.mjs"}"#,
        ),
        (
            "/app/node_modules/vite-plus/dist/editor.mjs",
            "import { fileURLToPath } from 'node:url';\n\
             const schema = fileURLToPath(new URL('configuration_schema.json', import.meta.resolve('oxlint/package.json')));\n\
             console.log(schema);\n",
        ),
        (
            "/app/node_modules/oxlint/package.json",
            r#"{"name":"oxlint","version":"1.98.0","exports":{"./package.json":"./package.json"}}"#,
        ),
        ("/app/node_modules/oxlint/configuration_schema.json", "{}\n"),
    ]);
    let entry = Path::new("/app/node_modules/vite-plus/dist/editor.mjs");
    let analysis = analyze(entry, &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new(
            "/app/node_modules/oxlint/configuration_schema.json"
        )),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let changed = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        (
            "/app/main.mjs",
            "import { fileURLToPath } from 'node:url';\n\
             import.meta.url = '/app/other.mjs';\n\
             const p = fileURLToPath(new URL('configuration_schema.json', import.meta.resolve('oxlint/package.json')));\n\
             console.log(p);\n",
        ),
        (
            "/app/node_modules/oxlint/package.json",
            r#"{"name":"oxlint","version":"1.98.0","exports":{"./package.json":"./package.json"}}"#,
        ),
        ("/app/node_modules/oxlint/configuration_schema.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &changed).unwrap();
    assert!(
        !analysis.data_files.contains(Path::new(
            "/app/node_modules/oxlint/configuration_schema.json"
        )),
        "{:?}",
        analysis.data_files
    );
}

#[test]
fn only_rooted_asset_paths_are_inferred_and_packed() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"commonjs"}"#),
        (
            "/app/src/main.js",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             fs.readFileSync('data.txt');\n\
             fs.readFileSync(path.resolve('other.txt'));\n\
             fs.readFileSync(path.join('nested', 'relative.txt'));\n\
             fs.readFileSync(path.join(__dirname, 'rooted.txt'));\n\
             fs.readFileSync(path.resolve(__dirname, 'resolved.txt'));\n",
        ),
        ("/app/data.txt", "root-data\n"),
        ("/app/other.txt", "root-other\n"),
        ("/app/src/data.txt", "module-data\n"),
        ("/app/src/other.txt", "module-other\n"),
        ("/app/src/nested/relative.txt", "module-relative\n"),
        ("/app/src/rooted.txt", "rooted\n"),
        ("/app/src/resolved.txt", "resolved\n"),
    ]);
    let analysis = analyze(Path::new("/app/src/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/src/rooted.txt"),
            PathBuf::from("/app/src/resolved.txt"),
        ])
    );
    assert_eq!(analysis.warnings.len(), 3, "{:?}", analysis.warnings);
    for warning in &analysis.warnings {
        assert!(!warning.strict, "{warning:?}");
        assert!(
            warning.message.contains("process working directory (cwd)"),
            "{}",
            warning.message
        );
    }
    for expected in ["data.txt", "other.txt", "relative.txt"] {
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.message.contains(expected)),
            "missing warning for {expected}: {:?}",
            analysis.warnings
        );
    }
    let files = analysis
        .payload_files(Path::new("/app"), &fs, |_| {})
        .unwrap();
    let paths = files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<BTreeSet<_>>();
    for expected in [
        "/__thinpack__/src/rooted.txt",
        "/__thinpack__/src/resolved.txt",
    ] {
        assert!(paths.contains(expected), "{paths:?}");
    }
    for omitted in [
        "/__thinpack__/data.txt",
        "/__thinpack__/other.txt",
        "/__thinpack__/src/data.txt",
        "/__thinpack__/src/other.txt",
        "/__thinpack__/src/nested/relative.txt",
    ] {
        assert!(!paths.contains(omitted), "{paths:?}");
    }
}

#[test]
fn unrelated_call_arguments_do_not_warn_as_cwd_relative_assets() {
    for (path, source) in [
        (
            "/app/warn.cjs",
            "console.log(__dirname);\n\
             const rsZWJ = 'x';\n\
             const re = RegExp('[' + rsZWJ + ']');\n\
             console.log(re.source);\n\
             console.log(Promise.resolve());\n\
             console.log(['fill', 'padding'].join(' '));\n",
        ),
        (
            "/app/warn.mjs",
            "console.log(import.meta.url);\n\
             const rsZWJ = 'x';\n\
             const re = RegExp('[' + rsZWJ + ']');\n\
             console.log(re.source);\n\
             console.log(Promise.resolve());\n",
        ),
    ] {
        let fs = MemoryFs::new(&[(path, source)]);
        let analysis = analyze(Path::new(path), &fs).unwrap();
        assert!(
            analysis.warnings.is_empty(),
            "{path}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn helper_arguments_that_are_not_rooted_do_not_warn() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\n\
             const helper = require('./helper.cjs');\n\
             console.log(__dirname);\n\
             helper(path.resolve('data.txt'));\n\
             helper(['fill', 'padding'].join(' '));\n",
        ),
        ("/app/helper.cjs", "module.exports = () => 1;\n"),
        ("/app/data.txt", "data\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn environment_fallback_paths_rooted_at_dirname_record_assets() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/pkg/precompiled/app.js",
            r#"
const n = r(9896), o = r(6928);
const cert = process.env.SIGN_CERT || o.join(__dirname, "..", "server.crt");
const key = process.env.SIGN_KEY || o.join(__dirname, "..", "server.key");
const credentials = { key: n.readFileSync(key), cert: n.readFileSync(cert) };
"#,
        ),
        ("/app/node_modules/pkg/server.crt", "cert\n"),
        ("/app/node_modules/pkg/server.key", "key\n"),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/pkg/precompiled/app.js"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    for path in [
        "/app/node_modules/pkg/server.crt",
        "/app/node_modules/pkg/server.key",
    ] {
        assert!(
            analysis.data_files.contains(Path::new(path)),
            "missing {path}: {:?}",
            analysis.data_files
        );
    }
}

#[test]
fn genuine_cwd_relative_asset_reads_still_warn_beside_unrelated_arguments() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             console.log(__dirname);\n\
             const rsZWJ = 'x';\n\
             RegExp('[' + rsZWJ + ']');\n\
             Promise.resolve();\n\
             fs.readFileSync('data.txt');\n",
        ),
        ("/app/data.txt", "data\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(
        warning.message.contains("process working directory (cwd)"),
        "{}",
        warning.message
    );
    assert!(warning.message.contains("data.txt"), "{}", warning.message);
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn records_assets_named_by_module_urls_and_ignores_unused_or_directory_urls() {
    let cases = [
        (
            "/app/cases/url.mjs",
            "import fs from 'node:fs';\n\
             import { URL as NodeURL } from 'node:url';\n\
             import { readFileSync as read } from 'node:fs';\n\
             fs.readFileSync(new URL('./data.json', import.meta.url), 'utf8');\n\
             const text = new URL('./text.txt', import.meta.url);\n\
             fs.readFileSync(text, 'utf8');\n\
             const imported = new NodeURL('./imported.txt', import.meta.url);\n\
             read(imported, 'utf8');\n",
            &[
                ("/app/cases/data.json", "{}\n"),
                ("/app/cases/text.txt", "text\n"),
                ("/app/cases/imported.txt", "imported\n"),
            ][..],
            &[
                "/app/cases/data.json",
                "/app/cases/imported.txt",
                "/app/cases/text.txt",
            ][..],
        ),
        (
            "/app/main.mjs",
            "import fs from 'node:fs';\n\
             const alias = new URL('./alias.txt', import.meta.url);\n\
             const loc = {\n\
               simd: new URL('./data.txt', import.meta.url),\n\
               nested: { nosimd: new URL('./nested.txt', import.meta.url) },\n\
               alias,\n\
             };\n\
             const plain = new URL('./plain.txt', import.meta.url);\n\
             const assigned = {};\n\
             assigned.simd = new URL('./assigned.txt', import.meta.url);\n\
             const resolve = (key) => loc[key];\n\
             console.log(fs.readFileSync(resolve('simd'), 'utf8'), plain, loc.nested, assigned);\n",
            &[
                ("/app/data.txt", "data\n"),
                ("/app/nested.txt", "nested\n"),
                ("/app/alias.txt", "alias\n"),
                ("/app/plain.txt", "plain\n"),
                ("/app/assigned.txt", "assigned\n"),
            ][..],
            &[
                "/app/alias.txt",
                "/app/assigned.txt",
                "/app/data.txt",
                "/app/nested.txt",
                "/app/plain.txt",
            ][..],
        ),
        (
            "/app/main.mjs",
            "const missing = new URL('./missing.txt', import.meta.url);\n\
             const dir = new URL('./assets', import.meta.url);\n\
             console.log(missing, dir);\n",
            &[("/app/assets/file.txt", "data\n")][..],
            &[][..],
        ),
    ];
    for (entry, source, fixtures, expected) in cases {
        let mut files = vec![(entry, source)];
        files.extend_from_slice(fixtures);
        let fs = MemoryFs::new(&files);
        let analysis = analyze(Path::new(entry), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            expected.iter().map(PathBuf::from).collect::<BTreeSet<_>>(),
            "{entry}"
        );
        assert!(
            analysis.warnings.is_empty(),
            "{entry}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn chained_create_require_resolve_feeds_asset_reads() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import fs from 'node:fs';\n\
             import { createRequire } from 'node:module';\n\
             console.log(fs.readFileSync(createRequire(import.meta.url).resolve('./data.json'), 'utf8'));\n",
        ),
        ("/app/data.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/data.json")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn unrelated_member_path_and_fs_calls_are_not_traced() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import fs from 'node:fs';\n\
             import { join as customJoin } from './helper.mjs';\n\
             const store = { join: (...parts) => parts.join('/') };\n\
             fs.readFileSync(store.join(__dirname, 'store.txt'));\n\
             fs.readFileSync(customJoin(__dirname, 'imported.txt'));\n",
        ),
        (
            "/app/helper.mjs",
            "export const join = (...parts) => parts.join('/');\n",
        ),
        ("/app/store.txt", "store\n"),
        ("/app/imported.txt", "imported\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn does_not_infer_assets_from_unproved_module_urls() {
    let source = |body: &str| {
        MemoryFs::new(&[
            ("/app/main.mjs", body),
            ("/app/data.json", "{}\n"),
            ("/app/other.json", "{}\n"),
        ])
    };
    for body in [
        "import fs from 'node:fs';\nconst URL = class {};\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
        "import fs from 'node:fs';\nconst Resource = URL;\nconst data = new Resource('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
        "import fs from 'node:fs';\nglobalThis.URL = function () { return '/app/other.json'; };\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
        "import fs from 'node:fs';\nURL = function () { return '/app/other.json'; };\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
        "import fs from 'node:fs';\nimport.meta.url = '/app/other.json';\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
        "import fs from 'node:fs';\nconst name = process.argv[2];\nfs.readFileSync(new URL(name, import.meta.url));\n",
        "import fs from 'node:fs';\nfs.readFileSync(new URL('file:///app/data.json'));\n",
        "import fs from 'node:fs';\nconst URL = class {};\nconst loc = { data: new URL('./data.json', import.meta.url) };\nfs.readFileSync(loc.data);\n",
        "import fs from 'node:fs';\nglobalThis.URL = function () { return '/app/other.json'; };\nconst loc = { data: new URL('./data.json', import.meta.url) };\nfs.readFileSync(loc.data);\n",
        "import fs from 'node:fs';\nURL = function () { return '/app/other.json'; };\nconst loc = { data: new URL('./data.json', import.meta.url) };\nfs.readFileSync(loc.data);\n",
        "import fs from 'node:fs';\nimport.meta.url = '/app/other.json';\nconst loc = { data: new URL('./data.json', import.meta.url) };\nfs.readFileSync(loc.data);\n",
        "import fs from 'node:fs';\nconst name = process.argv[2];\nconst loc = { data: new URL(name, import.meta.url) };\nfs.readFileSync(loc.data);\n",
        "const loc = { data: new URL('file:///app/data.json') };\nconsole.log(loc);\n",
        "import fs from 'node:fs';\nlet data = new URL('./data.json', import.meta.url);\ndata = new URL('./other.json', import.meta.url);\nconst loc = { data };\nfs.readFileSync(data);\n",
        "import.meta.url = '/app/other.json';\nconst data = new URL('./data.json', import.meta.url).href;\nconsole.log(data);\n",
    ] {
        let analysis = analyze(Path::new("/app/main.mjs"), &source(body)).unwrap();
        assert!(
            analysis.data_files.is_empty(),
            "{body}: {:?}",
            analysis.data_files
        );
    }
}

#[test]
fn records_assets_from_typescript_compiled_comma_path_calls() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/pkg/lib/load.js",
            r#""use strict";
const fs_1 = __importDefault(require("fs"));
const path_1 = require("path");
function __importDefault(mod) { return mod && mod.__esModule ? mod : { default: mod }; }
const FN = 'data.json';
console.log(fs_1.default.readFileSync((0, path_1.join)(__dirname, '..', FN), 'utf8').trim());
console.log(fs_1.default.readFileSync((0, path_1.resolve)(__dirname, '..', 'resolved.json'), 'utf8').trim());
"#,
        ),
        ("/app/node_modules/pkg/data.json", "{}\n"),
        ("/app/node_modules/pkg/resolved.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/pkg/lib/load.js"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/node_modules/pkg/data.json"),
            PathBuf::from("/app/node_modules/pkg/resolved.json"),
        ])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn does_not_treat_other_sequences_or_dynamic_arguments_as_static_assets() {
    for body in [
        "const fs = require('fs');\nconst path = require('path');\nfs.readFileSync((sideEffect(), path.join)(__dirname, 'data.json'));\n",
        "const fs = require('fs');\nconst path = require('path');\nfs.readFileSync((1, path.join)(__dirname, 'data.json'));\n",
        "const fs = require('fs');\nconst path = require('path');\nconst name = process.argv[2];\nfs.readFileSync((0, path.join)(__dirname, name));\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.cjs", body), ("/app/data.json", "{}\n")]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.data_files.is_empty(),
            "{body}: {:?}",
            analysis.data_files
        );
    }
}

#[test]
fn resolve_only_and_extensionless_targets_behave_as_modules_or_data() {
    let resolve_only = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "const tool = require.resolve('./tool');\nconsole.log(tool.endsWith('/tool'));\n",
        ),
        ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &resolve_only).unwrap();
    assert!(analysis.data_files.contains(Path::new("/app/tool")));
    assert!(
        !analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/tool"))
    );
    assert_eq!(
        resolve_only
            .reads
            .lock()
            .unwrap()
            .get(Path::new("/app/tool")),
        None
    );

    let missing_only = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "console.log(require.resolve('./missing.js'));\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &missing_only).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    assert!(
        analysis.warnings.iter().any(|warning| !warning.strict
            && warning
                .message
                .contains("resolve-only target `./missing.js` is missing")),
        "{:?}",
        analysis.warnings
    );

    let missing_loaded = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "console.log(require.resolve('./missing.js'));\nrequire('./missing.js');\n",
        ),
    ]);
    assert!(matches!(
        analyze(Path::new("/app/main.cjs"), &missing_loaded),
        Err(Error::Resolve { specifier, .. }) if specifier == "./missing.js"
    ));

    let shell_loaded = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "console.log(require.resolve('./tool'));\nrequire('./tool');\n",
        ),
        ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
    ]);
    assert!(matches!(
        analyze(Path::new("/app/main.cjs"), &shell_loaded),
        Err(Error::Parse { .. })
    ));

    let js_module = MemoryFs::new(&[
        ("/app/main.cjs", "console.log(require('./tool'));\n"),
        ("/app/tool", "#!/usr/bin/env node\nmodule.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &js_module).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/tool"))
    );
}

#[test]
fn static_manifest_names_need_plain_data_and_direct_calls() {
    let load = "const load = (options) => require.resolve(`${options.package}/package.json`);";
    let cases = [
        (
            "plain",
            format!("const cli = {{ package: 'tool' }};\n{load}\nload(cli);\n"),
            false,
        ),
        (
            "string key",
            format!("const cli = {{ \"package\": 'tool' }};\n{load}\nload(cli);\n"),
            false,
        ),
        (
            "object literal argument",
            format!("{load}\nload({{ package: 'tool' }});\n"),
            false,
        ),
        (
            "spread",
            format!("const cli = {{ ...{{ package: 'tool' }} }};\n{load}\nload(cli);\n"),
            true,
        ),
        (
            "computed key",
            format!("const cli = {{ ['package']: 'tool' }};\n{load}\nload(cli);\n"),
            true,
        ),
        (
            "duplicate key",
            format!("const cli = {{ package: 'old', package: 'tool' }};\n{load}\nload(cli);\n"),
            true,
        ),
        (
            "getter",
            format!("const cli = {{ get package() {{ return 'tool'; }} }};\n{load}\nload(cli);\n"),
            true,
        ),
        (
            "alias write",
            format!(
                "const cli = {{ package: 'tool' }};\nconst alias = cli;\nalias.package = 'old';\n{load}\nload(cli);\n"
            ),
            true,
        ),
        (
            "escape",
            format!("const cli = {{ package: 'tool' }};\nmutate(cli);\n{load}\nload(cli);\n"),
            true,
        ),
        (
            "parameter reassignment",
            "const load = (options) => { options = { package: 'tool' }; return require.resolve(`${options.package}/package.json`); };\nload({ package: 'tool' });\n"
                .to_owned(),
            true,
        ),
        (
            "parameter destructuring",
            "const load = ({ package: name }) => require.resolve(`${name}/package.json`);\nload({ package: 'tool' });\n"
                .to_owned(),
            true,
        ),
        (
            "escaped function",
            format!(
                "const cli = {{ package: 'tool' }};\n{load}\nmodule.exports.load = load;\nload(cli);\n"
            ),
            true,
        ),
    ];
    for (name, source, rejected) in cases {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"commonjs"}"#),
            ("/app/main.cjs", &source),
            (
                "/app/node_modules/tool/package.json",
                r#"{"name":"tool","version":"1.0.0"}"#,
            ),
            (
                "/app/node_modules/other/package.json",
                r#"{"name":"other","version":"1.0.0"}"#,
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let strict = analysis.warnings.iter().any(|warning| warning.strict);
        assert_eq!(strict, rejected, "{name}: {:?}", analysis.warnings);
        let resolved = analysis
            .data_files
            .iter()
            .any(|path| path.ends_with("tool/package.json"));
        assert_eq!(resolved, !rejected, "{name}: {:?}", analysis.data_files);
    }
}

#[test]
fn multiple_direct_calls_to_a_confined_helper_resolve_every_manifest() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "const cli = { package: 'tool' };\n\
             const other = { package: 'other' };\n\
             const load = (options) => require.resolve(`${options.package}/package.json`);\n\
             load(cli);\n\
             load(other);\n",
        ),
        (
            "/app/node_modules/tool/package.json",
            r#"{"name":"tool","version":"1.0.0"}"#,
        ),
        (
            "/app/node_modules/other/package.json",
            r#"{"name":"other","version":"1.0.0"}"#,
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/tool/package.json"))
    );
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/other/package.json"))
    );
}

#[test]
fn records_assets_read_through_literal_calls_of_a_stable_function() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             async function asset(name) {\n\
               return (await fs.promises.readFile(path.resolve(__dirname, name))).toString();\n\
             }\n\
             async function watchAsset() { return asset('watch.js'); }\n\
             const inline = (name) => fs.readFileSync(path.join(__dirname, name));\n\
             console.log(watchAsset, asset('bespoke.js'), asset(process.argv[2]), inline('inline.css'));\n",
        ),
        ("/app/bespoke.js", "console.log('bespoke');\n"),
        ("/app/watch.js", "console.log('watch');\n"),
        ("/app/inline.css", "a {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/bespoke.js"),
            PathBuf::from("/app/inline.css"),
            PathBuf::from("/app/watch.js")
        ])
    );
}

#[test]
fn does_not_infer_assets_from_a_reassigned_parameter_or_binding() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             function read(name) {\n\
               name = name + '.bak';\n\
               fs.readFileSync(path.join(__dirname, name));\n\
             }\n\
             let suffix = '.css';\n\
             function theme(name) {\n\
               fs.readFileSync(path.join(__dirname, name + suffix));\n\
             }\n\
             read('watch.js');\n\
             theme('plain');\n\
             function mapped(name) {\n\
               arguments[0] = 'other.css';\n\
               fs.readFileSync(path.join(__dirname, name));\n\
             }\n\
             mapped('plain.css');\n\
             suffix = '.bak';\n",
        ),
        ("/app/watch.js", "console.log('watch');\n"),
        ("/app/plain.css", "plain {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn does_not_infer_assets_from_redeclared_functions_or_parameters() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             function read(name) { fs.readFileSync(path.join(__dirname, name + '-one.css')); }\n\
             function read(name) { fs.readFileSync(path.join(__dirname, name + '-two.css')); }\n\
             read('dup');\n\
             function pair(first, first) { fs.readFileSync(path.join(__dirname, first)); }\n\
             pair('only.css');\n",
        ),
        ("/app/dup-one.css", "a {}\n"),
        ("/app/dup-two.css", "b {}\n"),
        ("/app/only.css", "c {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn records_direct_asset_reads_from_proven_or_opaque_receivers_and_ignores_local_objects() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\n\
             async function main() {\n\
               const fs = await import('node:fs');\n\
               fs.readFileSync(path.join(__dirname, 'data.txt'), 'utf8');\n\
             }\n\
             main();\n\
             require('node:fs').readFileSync(__dirname + '/inline.txt', 'utf8');\n\
             const chained = require('node:fs').promises;\n\
             chained.readFile(path.join(__dirname, 'chained.txt'));\n\
             const bundledFs = webpackRequire(42);\n\
             bundledFs.readFileSync(path.join(__dirname, 'bundled.txt'));\n\
             bundledFs.readFileSync('missing-opaque.txt');\n\
             bundledFs.readFileSync(path.join(__dirname, 'also-missing-opaque.txt'));\n\
             const reader = { readFileSync: () => 'x', promises: { readFile: async () => 'x' } };\n\
             reader.readFileSync(path.join(__dirname, 'reader.txt'));\n\
             reader.readFileSync('missing-local.txt');\n\
             reader.promises.readFile(path.join(__dirname, 'promised.txt'));\n",
        ),
        ("/app/data.txt", "asset-visible\n"),
        ("/app/inline.txt", "inline\n"),
        ("/app/chained.txt", "chained\n"),
        ("/app/bundled.txt", "bundled\n"),
        ("/app/reader.txt", "reader\n"),
        ("/app/promised.txt", "promised\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/bundled.txt"),
            PathBuf::from("/app/chained.txt"),
            PathBuf::from("/app/data.txt"),
            PathBuf::from("/app/inline.txt"),
        ])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn does_not_infer_through_unproven_promise_handlers_or_aliased_functions() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const reader = { promises: { readFile: async (name) => name } };\n\
             function show(name) { return reader.promises.readFile(path.join(__dirname, name)); }\n\
             show('handler.css');\n\
             function load(name) { fs.readFileSync(path.join(__dirname, name)); }\n\
             const loadAlias = load;\n\
             loadAlias('aliased.css');\n\
             load('direct.css');\n",
        ),
        ("/app/handler.css", "a {}\n"),
        ("/app/aliased.css", "a {}\n"),
        ("/app/direct.css", "a {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn does_not_infer_assets_through_an_exported_function() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             export function read(name) {\n\
               fs.readFileSync(path.join(__dirname, name));\n\
             }\n\
             read('exported.css');\n",
        ),
        ("/app/exported.css", "a {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn records_static_directories_scanned_through_fs_readdir() {
    for (source, expected_accepts, check_exact_enumerated) in [
        (
            "const fs = require('node:fs');\nconst dir = __dirname + '/plugins';\nfs.readdirSync(dir);\n",
            false,
            false,
        ),
        (
            "const fs = require('node:fs');\nfs.promises.readdir(__dirname + '/plugins');\n",
            false,
            true,
        ),
        (
            "const fs = require('node:fs');\nfor (const file of fs.readdirSync(__dirname + '/plugins')) require('./plugins/' + file);\n",
            true,
            false,
        ),
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", source),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        if check_exact_enumerated {
            assert_eq!(
                analysis.static_dirs,
                BTreeMap::from([(PathBuf::from("/app/plugins"), StaticDir::enumerated())]),
                "{source}"
            );
        } else {
            let filter = &analysis.static_dirs[Path::new("/app/plugins")];
            assert!(filter.is_enumerated(), "{source}");
            assert_eq!(
                filter.accepts(Path::new("/app/plugins/plugin.cjs")),
                expected_accepts,
                "{source}"
            );
        }
    }
}

#[test]
fn static_directory_roots_keep_the_reach_of_the_importer() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "try { require('./plugins/modules/shared.cjs'); } catch {}\n\
             try { require('./plugins/scanner.cjs'); } catch {}\n\
             require('./plugins/required.cjs');\n",
        ),
        (
            "/app/plugins/required.cjs",
            "require('./modules/' + process.argv[2] + '.js');\n",
        ),
        (
            "/app/plugins/scanner.cjs",
            "const name = process.argv[2];\nrequire('./modules/' + name + '.cjs');\n",
        ),
        (
            "/app/plugins/modules/shared.cjs",
            "const path = require('node:path');\n\
             const name = process.argv[2];\n\
             require.resolve('./missing.cjs');\n\
             require(path.join(__dirname, '../extra', name + '.cjs'));\n",
        ),
        ("/app/plugins/modules/required.js", "module.exports = 23;\n"),
        ("/app/plugins/extra/helper.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();

    assert_eq!(
        analysis.files,
        vec![
            PathBuf::from("/app/main.cjs"),
            PathBuf::from("/app/plugins/extra/helper.cjs"),
            PathBuf::from("/app/plugins/modules/required.js"),
            PathBuf::from("/app/plugins/modules/shared.cjs"),
            PathBuf::from("/app/plugins/required.cjs"),
            PathBuf::from("/app/plugins/scanner.cjs"),
        ]
    );
    assert_eq!(
        analysis.required,
        BTreeSet::from([
            PathBuf::from("/app/main.cjs"),
            PathBuf::from("/app/plugins/modules/required.js"),
            PathBuf::from("/app/plugins/required.cjs"),
        ])
    );
    for path in [
        "/app/plugins/extra/helper.cjs",
        "/app/plugins/modules/shared.cjs",
        "/app/plugins/scanner.cjs",
    ] {
        assert_eq!(
            fs.reads.lock().unwrap().get(Path::new(path)),
            Some(&1),
            "{path} was read more than once"
        );
    }
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(
        warning
            .message
            .contains("optional dependency `./missing.cjs`"),
        "{}",
        warning.message
    );
}

#[test]
fn a_guarded_computed_import_does_not_add_a_static_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "try { await import('./plugins/' + process.argv[2] + '.mjs'); } catch {}\n",
        ),
        ("/app/plugins/plugin.mjs", "export default 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.static_dirs.is_empty());
    assert_eq!(analysis.files, [PathBuf::from("/app/main.mjs")]);
}

#[test]
fn guarded_file_url_import_keeps_bounded_candidates_optional() {
    let fs = MemoryFs::new(&[
        (
            "/app/lib/main.cjs",
            r"const path = require('node:path');
               const { pathToFileURL } = require('node:url');
               async function load(name) {
                 let target;
                 try { target = require.resolve(name); }
                 catch { target = path.resolve(__dirname, '../plugins', `${name}.cjs`); }
                 try { return await import(pathToFileURL(target)); } catch {}
               }
               load(process.argv[2]);",
        ),
        ("/app/plugins/one.cjs", "require('./missing.cjs');"),
        ("/app/plugins/two.js", "export default 2;"),
    ]);
    let entry = Path::new("/app/lib/main.cjs");
    let analysis = analyze_with_dirs(entry, &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/plugins/one.cjs"))
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/plugins/two.js"))
    );
    assert_eq!(analysis.required, BTreeSet::from([entry.to_path_buf()]));
    assert!(analysis.warnings.iter().any(|warning| {
        warning
            .message
            .contains("optional dependency `./missing.cjs`")
    }));
}

#[test]
fn a_concatenated_module_load_keeps_its_literal_extension() {
    let dynamic_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const name = process.argv[2];\nrequire('./lib/formatters/' + name + '.cjs');\n",
        ),
        ("/app/lib/formatters/one.cjs", "module.exports = 1;\n"),
        ("/app/lib/formatters/one.js", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &dynamic_fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/lib/formatters")];
    assert!(filter.accepts(Path::new("/app/lib/formatters/one.cjs")));
    assert!(!filter.accepts(Path::new("/app/lib/formatters/one.js")));

    // Static candidate arrays in `for..of` fold directly to the exact specifier.
    let static_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const names = ['one'];\nfor (const name of names) require('./lib/formatters/' + name + '.cjs');\n",
        ),
        ("/app/lib/formatters/one.cjs", "module.exports = 1;\n"),
        ("/app/lib/formatters/one.js", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &static_fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/lib/formatters/one.cjs"))
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/lib/formatters/one.js"))
    );
    assert!(analysis.static_dirs.is_empty());
}

#[test]
fn unanalyzable_module_loads_keep_non_literal_warnings() {
    for (entry, source, fixtures, excluded) in [
        // `./plugins` + name can name sibling `plugins-extra`.
        (
            "/app/main.cjs",
            "const name = process.argv[2];\nrequire('./plugins' + name);\n",
            &[
                ("/app/plugins/plugin.cjs", "module.exports = 1;\n"),
                ("/app/plugins-extra.cjs", "module.exports = 2;\n"),
            ][..],
            None,
        ),
        // `/index.js` selects a path below `./plugins`, not an entry in it.
        (
            "/app/main.cjs",
            "const name = process.argv[2];\nrequire('./plugins/' + name + '/index.js');\n",
            &[
                ("/app/plugins/one/index.js", "module.exports = 1;\n"),
                ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
            ][..],
            None,
        ),
        (
            "/app/main.cjs",
            "const path = require('node:path');\nconst name = process.argv[2];\nrequire(path.join(__dirname, 'plugins', name + '/index.js'));\n",
            &[
                ("/app/plugins/one/index.js", "module.exports = 1;\n"),
                ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
            ][..],
            None,
        ),
        // `path.resolve('cli/entry.js')` is relative to cwd.
        (
            "/app/lib/cli.js",
            "const path = require('node:path');\nrequire(path.resolve('cli/entry.js'));\n",
            &[("/app/lib/cli/entry.js", "module.exports = 1;\n")][..],
            Some("/app/lib/cli/entry.js"),
        ),
        // Only a literal extension bounds direct template candidates.
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\nrequire(`./commands/${command}`);\n",
            &[("/app/lib/commands/pkg.js", "module.exports = 1;\n")][..],
            None,
        ),
        // `require.resolve` only locates its target.
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\nmodule.exports = require.resolve(`./commands/${command}.js`);\n",
            &[("/app/lib/commands/pkg.js", "module.exports = 1;\n")][..],
            None,
        ),
        // A guarded load may be absent at run time.
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\ntry { require(`./commands/${command}.js`); } catch {}\n",
            &[("/app/lib/commands/pkg.js", "module.exports = 1;\n")][..],
            None,
        ),
        (
            "/app/lib/main.cjs",
            "const path = require('node:path');\nconst name = process.argv[2];\nrequire(path.resolve(process.cwd(), name));\n",
            &[][..],
            None,
        ),
    ] {
        let mut files = vec![(entry, source)];
        files.extend_from_slice(fixtures);
        let fs = MemoryFs::new(&files);
        let analysis = analyze(Path::new(entry), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{source}: {:?}",
            analysis.static_dirs
        );
        if let Some(path) = excluded {
            assert!(
                !analysis.files.contains(&PathBuf::from(path)),
                "{source}: {:?}",
                analysis.files
            );
        }
        assert_eq!(
            analysis.warnings.len(),
            1,
            "{source}: {:?}",
            analysis.warnings
        );
        assert!(
            analysis.warnings[0].message.contains("non-literal"),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn a_computed_module_load_records_its_candidate_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/lib/main.cjs",
            "const path = require('node:path');\n\
             const { pathToFileURL } = require('node:url');\n\
             async function load(name) {\n\
               let formatterPath = path.resolve(process.cwd(), name);\n\
               formatterPath = path.resolve(__dirname, '../', 'formatters', `${name}.js`);\n\
               return import(pathToFileURL(formatterPath));\n\
             }\n\
             console.log(load);\n",
        ),
        ("/app/formatters/stylish.js", "module.exports = () => '';\n"),
        ("/app/formatters/meta.json", "[]\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/main.cjs"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/formatters")];
    assert!(filter.accepts(Path::new("/app/formatters/stylish.js")));
    assert!(!filter.accepts(Path::new("/app/formatters/meta.json")));
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_concat_computed_module_load_records_a_sibling_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/gluegun/package.json",
            r#"{"name":"gluegun","main":"build/index.js"}"#,
        ),
        (
            "/app/node_modules/gluegun/build/runtime/runtime.js",
            "const extension = process.argv[2];\n\
             module.exports = require(\"../core-extensions/\".concat(extension, \"-extension\"));\n",
        ),
        (
            "/app/node_modules/gluegun/build/core-extensions/meta-extension.js",
            "module.exports = {};\n",
        ),
        (
            "/app/node_modules/gluegun/build/core-extensions/http-extension.js",
            "module.exports = {};\n",
        ),
        (
            "/app/node_modules/gluegun/build/core-extensions/README.md",
            "not a module\n",
        ),
    ]);
    let entry = Path::new("/app/node_modules/gluegun/build/runtime/runtime.js");
    let analysis = analyze_with_dirs(entry, &fs).unwrap();
    let directory = Path::new("/app/node_modules/gluegun/build/core-extensions");
    let filter = &analysis.static_dirs[directory];
    assert!(filter.accepts(&directory.join("meta-extension.js")));
    assert!(!filter.accepts(&directory.join("README.md")));
    for path in [
        "/app/node_modules/gluegun/build/core-extensions/meta-extension.js",
        "/app/node_modules/gluegun/build/core-extensions/http-extension.js",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "{path} was not packed: {:?}",
            analysis.files
        );
    }
    assert!(!analysis.files.contains(&PathBuf::from(
        "/app/node_modules/gluegun/build/core-extensions/README.md"
    )));
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn esm_file_url_package_root_data_assets_are_included() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/@scope/pkg/package.json",
            r#"{"name":"@scope/pkg","type":"module"}"#,
        ),
        (
            "/app/node_modules/@scope/pkg/bin/cli.js",
            "import { read } from '../lib/data.js';\nconsole.log(read());\n",
        ),
        (
            "/app/node_modules/@scope/pkg/lib/data.js",
            "import fs from 'node:fs';\n\
             import path from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');\n\
             export function read() {\n\
               return fs.readFileSync(path.join(root, 'data', 'table.csv'), 'utf8');\n\
             }\n",
        ),
        ("/app/node_modules/@scope/pkg/data/table.csv", "a,b\n"),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/@scope/pkg/bin/cli.js"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/@scope/pkg/data/table.csv")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn esm_file_url_package_root_assets_require_a_stable_import_meta_url() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        (
            "/app/lib/data.js",
            "import fs from 'node:fs';\n\
             import path from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             import.meta.url = '/app/other.js';\n\
             const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');\n\
             export function read() {\n\
               return fs.readFileSync(path.join(root, 'data', 'table.csv'), 'utf8');\n\
             }\n",
        ),
        ("/app/data/table.csv", "a,b\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/data.js"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn direct_eval_invalidates_computed_manifests_and_constant_assets() {
    let manifest_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            r#"const paths = { package: "old" };
               eval('paths.package = "needed"');
               require.resolve(`${paths.package}/package.json`);"#,
        ),
        ("/app/node_modules/old/package.json", r#"{"name":"old"}"#),
    ]);
    let result = analyze(Path::new("/app/main.cjs"), &manifest_fs).unwrap();
    assert!(result.data_files.is_empty());
    assert!(result.warnings.iter().any(|warning| warning.strict));

    let asset_fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('fs');\nconst path = require('path');\nconst opts = { BANNER: './lib/motd' };\neval(\"opts.BANNER = './lib/evil'\");\nfs.readFileSync(path.join(__dirname, opts.BANNER));\n",
        ),
        ("/app/lib/motd", "banner\n"),
        ("/app/lib/evil", "evil\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &asset_fs).unwrap();
    assert!(
        !analysis.data_files.contains(Path::new("/app/lib/motd")),
        "{analysis:?}"
    );
}

#[test]
fn follows_a_require_of_a_resolved_constant_path() {
    let fs = MemoryFs::new(&[
        (
            "/app/lib/cli.js",
            "const path = require('node:path');\nconst cliEntry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = () => require(cliEntry);\n",
        ),
        ("/app/lib/cli/entry.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/cli.js"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/lib/cli/entry.js")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[cfg(windows)]
#[test]
fn follows_a_require_of_a_resolved_constant_path_on_a_windows_host() {
    let fs = MemoryFs::new(&[
        (
            "C:\\app\\lib\\cli.js",
            "const path = require('node:path');\nconst cliEntry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = () => require(cliEntry);\n",
        ),
        ("C:\\app\\lib\\cli\\entry.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("C:\\app\\lib\\cli.js"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("C:\\app\\lib\\cli\\entry.js")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_direct_template_module_load_records_its_candidate_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\nmodule.exports = () => require(`./commands/${command}.js`);\n",
        ),
        ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
        ("/app/lib/commands/README.md", "not a command\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/lib/commands")];
    assert!(filter.accepts(Path::new("/app/lib/commands/pkg.js")));
    assert!(!filter.accepts(Path::new("/app/lib/commands/README.md")));
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn ignores_dynamic_and_unrelated_readdir_calls() {
    for source in [
        "const fs = require('node:fs');\nfs.readdirSync(__dirname + '/' + process.argv[2]);\n",
        // Only `fs` enumerates files the payload carries.
        "const scanner = { readdirSync: () => ['plugin.cjs'] };\nscanner.readdirSync(__dirname + '/plugins');\n",
        // The promise API only counts on the `fs` binding, like `readdirSync`.
        "const scanner = { promises: { readdir: () => ['plugin.cjs'] } };\nscanner.promises.readdir(__dirname + '/plugins');\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", source),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{source}: {:?}",
            analysis.static_dirs
        );
    }
}

#[test]
fn a_path_read_from_a_plain_object_is_an_asset() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('fs');\nconst path = require('path');\nconst constants = { BANNER: './lib/motd' };\nfs.readFileSync(path.join(__dirname, constants.BANNER));\n",
        ),
        ("/app/lib/motd", "banner\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/lib/motd")),
        "{analysis:?}"
    );
}

fn dual_helper_fixture() -> MemoryFs {
    MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import 'dual-helper';\nimport './cjs_user.cjs';\n",
        ),
        (
            "/app/cjs_user.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const dir = path.dirname(require.resolve('dual-helper'));\n\
             fs.readFileSync(path.join(dir, 'marker.txt'), 'utf8');\n",
        ),
        (
            "/app/node_modules/dual-helper/package.json",
            r#"{"name":"dual-helper","exports":{".":{"custom":"./custom/index.mjs","import":"./esm/index.mjs","require":"./cjs/index.cjs"}}}"#,
        ),
        (
            "/app/node_modules/dual-helper/esm/index.mjs",
            "import { readFileSync } from 'node:fs';\n\
             readFileSync(new URL('../esm-assets/template.html', import.meta.url), 'utf8');\n",
        ),
        (
            "/app/node_modules/dual-helper/custom/index.mjs",
            "import { readFileSync } from 'node:fs';\n\
             readFileSync(new URL('../custom-assets/template.html', import.meta.url), 'utf8');\n",
        ),
        (
            "/app/node_modules/dual-helper/cjs/index.cjs",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/dual-helper/esm-assets/template.html",
            "esm\n",
        ),
        (
            "/app/node_modules/dual-helper/custom-assets/template.html",
            "custom\n",
        ),
        ("/app/node_modules/dual-helper/cjs/marker.txt", "cjs\n"),
        ("/app/node_modules/dual-helper/esm/marker.txt", "esm\n"),
    ])
}

#[test]
fn require_resolve_and_imports_respect_dual_exports_and_custom_conditions() {
    let fs = dual_helper_fixture();

    // Default conditions: ESM import picks "import", CJS require.resolve picks "require".
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.data_files.contains(Path::new(
        "/app/node_modules/dual-helper/esm-assets/template.html"
    )));
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/dual-helper/cjs/marker.txt"))
    );
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/node_modules/dual-helper/esm/marker.txt"))
    );
    assert!(!analysis.data_files.contains(Path::new(
        "/app/node_modules/dual-helper/custom-assets/template.html"
    )));

    // Custom condition: ESM import follows "custom" before "import".
    let conditions = ["custom".to_owned()];
    let custom = analyze_with(
        Path::new("/app/main.mjs"),
        &fs,
        &AnalyzeOptions::new().with_conditions(&conditions),
    )
    .unwrap();
    assert!(custom.data_files.contains(Path::new(
        "/app/node_modules/dual-helper/custom-assets/template.html"
    )));
    assert!(!custom.data_files.contains(Path::new(
        "/app/node_modules/dual-helper/esm-assets/template.html"
    )));
}

#[test]
fn file_url_to_path_assets_include_package_configs() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/pkg/package.json",
            r#"{"name":"pkg","type":"module"}"#,
        ),
        (
            "/app/node_modules/pkg/lib/options.js",
            "import { fileURLToPath } from 'node:url';\nconst config = fileURLToPath(new URL('../eslintrc.json', import.meta.url));\nexport default { config };\n",
        ),
        ("/app/node_modules/pkg/eslintrc.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/pkg/lib/options.js"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/pkg/eslintrc.json")),
        "{:?}",
        analysis.data_files
    );
    assert!(
        !analysis
            .data_files
            .contains(Path::new("/app/node_modules/pkg/lib/options.js"))
    );
}

#[test]
fn computed_template_directory_scan_records_the_root_directory() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "module.exports = require('@jakzo/aoc');\n"),
        (
            "/app/node_modules/@jakzo/aoc/package.json",
            r#"{"name":"@jakzo/aoc","main":"dist/index.js"}"#,
        ),
        (
            "/app/node_modules/@jakzo/aoc/dist/templates.js",
            r#"const __importDefault = (mod) => mod && mod.__esModule ? mod : { default: mod };
const fs_1 = __importDefault(require("fs"));
const path_1 = __importDefault(require("path"));
exports.builtinTemplates = Object.assign({}, ...["assembly-x86-mac", "c"].map((name) => {
    const templatePath = path_1.default.join(__dirname, "..", "templates", name);
    return { [name]: { path: templatePath, files: fs_1.default.readdirSync(templatePath) } };
}));
"#,
        ),
        (
            "/app/node_modules/@jakzo/aoc/dist/index.js",
            "module.exports = require('./templates.js');\n",
        ),
        (
            "/app/node_modules/@jakzo/aoc/templates/assembly-x86-mac/wip.asm",
            "nasm\n",
        ),
        (
            "/app/node_modules/@jakzo/aoc/templates/c/wip.c",
            "int main;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = analysis
        .static_dirs
        .get(Path::new("/app/node_modules/@jakzo/aoc/templates"))
        .unwrap_or_else(|| panic!("missing template directory: {:?}", analysis.static_dirs));
    assert!(filter.is_enumerated());
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn computed_directory_scan_through_nested_helper_falls_back_to_package_runtime() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const serve = require('hfs');\nserve('/frontend/');\n",
        ),
        (
            "/app/node_modules/hfs/package.json",
            r#"{"name":"hfs","main":"src/index.js"}"#,
        ),
        (
            "/app/node_modules/hfs/src/index.js",
            r"const path = require('path');
const promises = require('fs/promises');
module.exports = function serveGuiFiles(uri) {
    const folder = (process.env.DEV ? 'dist/' : '') + uri.slice(2, -1);
    const root = (0, path.join)(__dirname, '..', folder);
    prewarmGuiAssets(root).catch(() => {});
    async function prewarmGuiAssets(dir) {
        for (const entry of await (0, promises.readdir)(dir, { withFileTypes: true })) {
            const fullPath = (0, path.join)(dir, entry.name);
            if (entry.isDirectory()) {
                await prewarmGuiAssets(fullPath);
                continue;
            }
        }
    }
};
",
        ),
        ("/app/node_modules/hfs/admin/index.html", "<html></html>\n"),
        (
            "/app/node_modules/hfs/frontend/index.html",
            "<html></html>\n",
        ),
        (
            "/app/node_modules/hfs/tests/skip.cjs",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let root = PathBuf::from("/app/node_modules/hfs");
    let filter = analysis
        .static_dirs
        .get(&root)
        .unwrap_or_else(|| panic!("missing package fallback: {:?}", analysis.static_dirs));
    assert!(filter.is_runtime_package());
    assert!(filter.accepts_runtime_entry(&root, &root.join("admin/index.html"), false));
    assert!(!filter.accepts_runtime_entry(&root, &root.join("tests/skip.cjs"), false));
    assert!(
        analysis.warnings.iter().any(|warning| {
            warning.strict
                && warning.message.contains("computed asset directory")
                && warning
                    .message
                    .contains("including the runtime files of package")
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn package_manifest_assets_expand_recursive_and_single_segment_globs() {
    let cases = [
        (
            "/app/node_modules/parley-deck-skill/bin/parley-deck-skill.js",
            &[
                (
                    "/app/node_modules/parley-deck-skill/package.json",
                    r#"{"name":"parley-deck-skill","main":"bin/parley-deck-skill.js","pkg":{"assets":["skills/parley-deck/SKILL.md","skills/**/*","plugin.json","gemini-extension.json"]}}"#,
                ),
                (
                    "/app/node_modules/parley-deck-skill/bin/parley-deck-skill.js",
                    "require('../lib/installer');\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/lib/installer.js",
                    "module.exports = () => 'installed';\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/skills/parley-deck/SKILL.md",
                    "# skill\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/skills/parley-deck/agents/manifest.yaml",
                    "skills: []\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/skills/parley-extra/SKILL.md",
                    "# addon\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/plugin.json",
                    "{\"name\":\"parley\"}\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/gemini-extension.json",
                    "{\"name\":\"parley\"}\n",
                ),
                (
                    "/app/node_modules/parley-deck-skill/unlisted.txt",
                    "not declared\n",
                ),
            ][..],
            &[
                "/app/node_modules/parley-deck-skill/skills/parley-deck/SKILL.md",
                "/app/node_modules/parley-deck-skill/skills/parley-deck/agents/manifest.yaml",
                "/app/node_modules/parley-deck-skill/skills/parley-extra/SKILL.md",
                "/app/node_modules/parley-deck-skill/plugin.json",
                "/app/node_modules/parley-deck-skill/gemini-extension.json",
            ][..],
            &["/app/node_modules/parley-deck-skill/unlisted.txt"][..],
        ),
        (
            "/app/node_modules/@diva.exchange/explorer/dist/main.js",
            &[
                (
                    "/app/node_modules/@diva.exchange/explorer/package.json",
                    r#"{"name":"@diva.exchange/explorer","main":"dist/main.js","pkg":{"assets":["static/**/*","view/*"]}}"#,
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/dist/main.js",
                    "module.exports = 'server';\n",
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/static/version",
                    "3.4.4-0.34.1\n",
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/static/media/logo.png",
                    "png\n",
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/view/about.pug",
                    "p about\n",
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/view/nested/extra.pug",
                    "p extra\n",
                ),
                (
                    "/app/node_modules/@diva.exchange/explorer/other.txt",
                    "other\n",
                ),
            ][..],
            &[
                "/app/node_modules/@diva.exchange/explorer/static/version",
                "/app/node_modules/@diva.exchange/explorer/static/media/logo.png",
                "/app/node_modules/@diva.exchange/explorer/view/about.pug",
            ][..],
            &[
                "/app/node_modules/@diva.exchange/explorer/view/nested/extra.pug",
                "/app/node_modules/@diva.exchange/explorer/other.txt",
            ][..],
        ),
    ];
    for (entry, fixtures, included, excluded) in cases {
        let fs = MemoryFs::new(fixtures);
        let analysis = analyze(Path::new(entry), &fs).unwrap();
        for expected in included {
            assert!(
                analysis.data_files.contains(Path::new(expected)),
                "{entry}: missing {expected}: {:?}",
                analysis.data_files
            );
        }
        for omitted in excluded {
            assert!(
                !analysis.data_files.contains(Path::new(omitted)),
                "{entry}: unexpected {omitted}: {:?}",
                analysis.data_files
            );
        }
    }
}

#[test]
fn figlet_namespace_interop_alias_includes_every_font() {
    for (main_path, font_source, expected_fonts) in [
        (
            "./lib/node-figlet.js",
            "const fs = require('fs');\n\
             const path = require('path');\n\
             const fontDir = path.join(__dirname, '/../fonts/');\n\
             module.exports = function loadFontSync(name) {\n\
               return fs.readFileSync(path.join(fontDir, name + '.flf'), 'utf8');\n\
             };\n",
            &["Standard.flf"][..],
        ),
        (
            "./dist/node-figlet.cjs",
            r#"var __toESM = (mod, isNodeMode, target) => mod;
let fs = require("fs");
fs = __toESM(fs, 1);
let path = require("path");
path = __toESM(path, 1);
let url = require("url");
var moduleDirname = {}.url ? path.dirname((0, url.fileURLToPath)({}.url)) : __dirname;
var fontPath = path.join(moduleDirname, "/../fonts/");
var nodeFiglet = {};
nodeFiglet.loadFontSync = function(font) {
  return fs.readFileSync(path.join(fontPath, font + ".flf"), "utf8");
};
nodeFiglet.fontsSync = function() {
  return fs.readdirSync(fontPath);
};
module.exports = nodeFiglet;
"#,
            &["Standard.flf", "Ghost.flf"][..],
        ),
    ] {
        let manifest = format!(r#"{{"name":"figlet","main":"{main_path}"}}"#);
        let module_path = format!(
            "/app/node_modules/figlet/{}",
            main_path.trim_start_matches("./")
        );
        let mut files = vec![
            ("/app/main.cjs", "module.exports = require('figlet');\n"),
            ("/app/node_modules/figlet/package.json", manifest.as_str()),
            (module_path.as_str(), font_source),
            (
                "/app/node_modules/figlet/fonts/Standard.flf",
                "flf standard\n",
            ),
            ("/app/node_modules/figlet/fonts/Ghost.flf", "flf ghost\n"),
        ];
        if expected_fonts.len() == 1 {
            files.pop();
        }
        let fs = MemoryFs::new(&files);
        let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
        let filter = analysis
            .static_dirs
            .get(Path::new("/app/node_modules/figlet/fonts"))
            .unwrap_or_else(|| {
                panic!(
                    "{main_path}: missing font directory: {:?}",
                    analysis.static_dirs
                )
            });
        assert!(filter.is_enumerated(), "{main_path}");
        for font in expected_fonts {
            assert!(
                analysis.data_files.contains(&PathBuf::from(format!(
                    "/app/node_modules/figlet/fonts/{font}"
                ))),
                "{main_path}: missing {font}: {:?}",
                analysis.data_files
            );
        }
        assert!(
            analysis.warnings.is_empty(),
            "{main_path}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn records_assets_through_process_get_builtin_module_fs_and_path() {
    let sources = [
        "import fs from 'node:fs';\nconst path = process.getBuiltinModule('node:path');\nfs.readFileSync(path.join(import.meta.dirname, 'data.txt'), 'utf8');\n",
        "import path from 'node:path';\nconst fs = process.getBuiltinModule('node:fs');\nfs.readFileSync(path.join(import.meta.dirname, 'data.txt'), 'utf8');\n",
        "const fs = process.getBuiltinModule('node:fs');\nconst path = process.getBuiltinModule('node:path');\nfs.readFileSync(path.join(import.meta.dirname, 'data.txt'), 'utf8');\n",
        "const { readFileSync } = process.getBuiltinModule('node:fs');\nconst { join } = process.getBuiltinModule('node:path');\nreadFileSync(join(import.meta.dirname, 'data.txt'), 'utf8');\n",
    ];
    for source in sources {
        let fs = MemoryFs::new(&[("/app/main.mjs", source), ("/app/data.txt", "data\n")]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/data.txt")),
            "{source}: {:?}",
            analysis.data_files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn records_a_module_url_href_asset_and_accepts_global_this_url_alias() {
    for source in [
        "const wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\nconsole.log(wasmUrl);\n",
        "URL = globalThis.URL;\nconst wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\nconsole.log(wasmUrl);\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", source),
            ("/app/assets/mod.wasm", "wasm\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis
                .data_files
                .contains(Path::new("/app/assets/mod.wasm")),
            "{source}: {:?}",
            analysis.data_files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn follows_a_dynamic_import_of_a_literal_module_url() {
    for source in [
        "await import(new URL('./cli.js', import.meta.url).href);\n",
        "await import(new URL('./cli.js', import.meta.url));\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"name":"app","type":"module"}"#),
            ("/app/bin.js", source),
            ("/app/cli.js", "import './dep.js';\nexport default 1;\n"),
            ("/app/dep.js", "export const dep = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/bin.js"), &fs).unwrap();
        for path in ["/app/cli.js", "/app/dep.js"] {
            assert!(
                analysis.files.contains(&PathBuf::from(path)),
                "{source}: missing {path}: {:?}",
                analysis.files
            );
        }
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn included_virtual_app_assets_do_not_warn_as_missing() {
    let fs = MemoryFs::new(&[
        (
            "/project/asset.js",
            "const fs = require('node:fs');\n\
             fs.readFileSync('/__thinpack__/data.txt', 'utf8');\n\
             fs.readFileSync('/__thinpack__/nested/info.txt', 'utf8');\n",
        ),
        ("/project/data.txt", "hello\n"),
        ("/project/nested/info.txt", "nested\n"),
    ]);

    let without_include = analyze(Path::new("/project/asset.js"), &fs).unwrap();
    assert_eq!(
        without_include.warnings.len(),
        2,
        "{:?}",
        without_include.warnings
    );

    let roots = [
        PathBuf::from("/project/data.txt"),
        PathBuf::from("/project/nested/info.txt"),
    ];
    let with_include = analyze_roots(Path::new("/project/asset.js"), &roots, &fs).unwrap();
    assert!(
        with_include.warnings.is_empty(),
        "included virtual assets should not warn: {:?}",
        with_include.warnings
    );
    let payload = with_include
        .payload_files(Path::new("/project"), &fs, |_| {})
        .unwrap();
    let payload_paths: BTreeSet<&str> = payload.iter().map(|file| file.path.as_str()).collect();
    assert!(
        payload_paths.contains("/__thinpack__/data.txt"),
        "{payload_paths:?}"
    );
    assert!(
        payload_paths.contains("/__thinpack__/nested/info.txt"),
        "{payload_paths:?}"
    );

    let nested_project = MemoryFs::new(&[
        ("/project/package.json", r#"{"name":"app"}"#),
        (
            "/project/src/asset.js",
            "const fs = require('node:fs');\n\
             fs.readFileSync('/__thinpack__/src/data.txt', 'utf8');\n\
             fs.readFileSync('/__thinpack__/data.txt', 'utf8');\n\
             fs.readFileSync('/etc/missing.conf', 'utf8');\n",
        ),
        ("/project/src/data.txt", "nested\n"),
        ("/project/missing.conf", "not-etc\n"),
    ]);
    let roots = [
        PathBuf::from("/project/src/data.txt"),
        PathBuf::from("/project/missing.conf"),
    ];
    let nested_analysis =
        analyze_roots(Path::new("/project/src/asset.js"), &roots, &nested_project).unwrap();
    assert_eq!(
        nested_analysis.warnings.len(),
        2,
        "{:?}",
        nested_analysis.warnings
    );
    let nested_warnings: Vec<String> = nested_analysis
        .warnings
        .iter()
        .map(|warning| warning.message.replace('\\', "/"))
        .collect();
    assert!(
        nested_warnings
            .iter()
            .any(|message| message.contains("static asset /__thinpack__/data.txt is missing")),
        "{:?}",
        nested_analysis.warnings
    );
    assert!(
        nested_warnings
            .iter()
            .any(|message| message.contains("static asset /etc/missing.conf is missing")),
        "{:?}",
        nested_analysis.warnings
    );
    assert!(
        !nested_warnings
            .iter()
            .any(|message| message.contains("/__thinpack__/src/data.txt")),
        "{:?}",
        nested_analysis.warnings
    );
}

#[cfg(windows)]
#[test]
fn included_virtual_app_assets_match_windows_drive_project_paths() {
    let fs = MemoryFs::new(&[
        ("C:\\project\\package.json", r#"{"name":"app"}"#),
        (
            "C:\\project\\src\\asset.js",
            "const fs = require('node:fs');\n\
             fs.readFileSync('/__thinpack__/src/data.txt', 'utf8');\n\
             fs.readFileSync('/__thinpack__/data.txt', 'utf8');\n",
        ),
        ("C:\\project\\src\\data.txt", "nested\n"),
    ]);
    let roots = [PathBuf::from("C:\\project\\src\\data.txt")];
    let analysis = analyze_roots(Path::new("C:\\project\\src\\asset.js"), &roots, &fs).unwrap();
    let messages: Vec<String> = analysis
        .warnings
        .iter()
        .map(|warning| warning.message.replace('\\', "/"))
        .collect();
    assert_eq!(messages.len(), 1, "{:?}", analysis.warnings);
    assert!(
        messages[0].contains("static asset /__thinpack__/data.txt is missing"),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn runtime_mutated_fs_paths_do_not_warn_while_readonly_relative_paths_still_warn() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello-fs.js");
    let example = thinpack_resolve::normalize(&example);
    let example_analysis = analyze(&example, &thinpack_resolve::HostFs).unwrap();
    assert!(
        example_analysis.warnings.is_empty(),
        "examples/hello-fs.js should not warn: {:?}",
        example_analysis.warnings
    );

    let write_only = MemoryFs::new(&[(
        "/project/write-only.js",
        "const fs = require('node:fs');\n\
         fs.writeFileSync('out.txt', 'hello');\n\
         fs.appendFileSync('log.txt', 'line\\n');\n\
         fs.mkdirSync('tmp-dir');\n\
         fs.unlinkSync('out.txt');\n\
         fs.rmSync('tmp-dir', { recursive: true });\n",
    )]);
    let write_only_analysis = analyze(Path::new("/project/write-only.js"), &write_only).unwrap();
    assert!(
        write_only_analysis.warnings.is_empty(),
        "{:?}",
        write_only_analysis.warnings
    );

    let mixed = MemoryFs::new(&[(
        "/project/main.js",
        "const fs = require('node:fs');\n\
         const path = require('node:path');\n\
         const smoke = 'smoke.txt';\n\
         fs.writeFileSync(smoke, 'hello');\n\
         fs.readFileSync(smoke, 'utf8');\n\
         fs.unlinkSync(smoke);\n\
         fs.writeFileSync('literal.txt', 'data');\n\
         fs.readFileSync('./literal.txt', 'utf8');\n\
         const resolved = path.resolve('resolved.txt');\n\
         fs.writeFileSync(resolved, 'data');\n\
         fs.readFileSync(resolved, 'utf8');\n\
         try { fs.readFileSync('state.json', 'utf8'); } catch { fs.writeFileSync('state.json', '{}'); }\n\
         const generated = path.join(__dirname, 'generated.txt');\n\
         fs.writeFileSync(generated, 'hi');\n\
         fs.readFileSync(generated, 'utf8');\n\
         fs.mkdirSync('scratch');\n\
         fs.readdirSync('scratch');\n\
         fs.copyFileSync('copy-src.txt', 'copy-dst.txt');\n\
         fs.readFileSync('copy-dst.txt', 'utf8');\n\
         fs.readFileSync('copy-src.txt', 'utf8');\n\
         fs.openSync('opened-write.txt', 'w');\n\
         fs.readFileSync('opened-write.txt', 'utf8');\n\
         fs.openSync('opened-read.txt', 'r');\n\
         fs.readFileSync('opened-read.txt', 'utf8');\n\
         fs.readFileSync('readonly.txt', 'utf8');\n",
    )]);
    let mixed_analysis = analyze(Path::new("/project/main.js"), &mixed).unwrap();
    let messages: Vec<&str> = mixed_analysis
        .warnings
        .iter()
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(messages.len(), 3, "{messages:?}");
    for expected in ["copy-src.txt", "opened-read.txt", "readonly.txt"] {
        assert!(
            messages.iter().any(|message| message.contains(expected)),
            "missing warning for {expected}: {messages:?}"
        );
    }
    for suppressed in [
        "smoke",
        "literal.txt",
        "resolved",
        "state.json",
        "generated",
        "scratch",
        "copy-dst.txt",
        "opened-write.txt",
    ] {
        assert!(
            !messages.iter().any(|message| message.contains(suppressed)),
            "unexpected warning for {suppressed}: {messages:?}"
        );
    }
}

#[test]
fn readdir_of_live_cwd_does_not_emit_spurious_asset_warning() {
    let fs = MemoryFs::new(&[(
        "/project/main.js",
        "const fs = require('node:fs');\n\
         fs.readdirSync('.');\n\
         fs.readdirSync('./');\n\
         fs.readdirSync(process.cwd());\n\
         fs.readdir('.', () => {});\n\
         fs.promises.readdir('./');\n",
    )]);
    let analysis = analyze(Path::new("/project/main.js"), &fs).unwrap();
    assert!(
        analysis.warnings.is_empty(),
        "live cwd readdir should not warn about missing static assets: {:?}",
        analysis.warnings
    );

    // Reading an actual cwd-relative file or subdirectory still warns.
    let subdir = MemoryFs::new(&[(
        "/project/main.js",
        "const fs = require('node:fs');\n\
         fs.readdirSync('templates');\n\
         fs.readFileSync('data.txt', 'utf8');\n",
    )]);
    let subdir_analysis = analyze(Path::new("/project/main.js"), &subdir).unwrap();
    assert_eq!(
        subdir_analysis.warnings.len(),
        2,
        "{:?}",
        subdir_analysis.warnings
    );
}
