use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{
    Error, PayloadSource, StaticDir, analyze, analyze_roots_with_directories, analyze_with,
};

use super::{MemoryDirectories, MemoryFs};

#[test]
fn records_a_static_asset_read_through_dirname() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, 'data.css'), 'utf8');\n",
        ),
        ("/app/data.css", "body {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/data.css")),
        "{:?}",
        analysis.data_files
    );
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

    let fs = MemoryFs::new(&[
        (
            "/app/probe.mjs",
            "const e = process.getBuiltinModule(\"node:fs\");\n\
             const r = process.getBuiltinModule(\"node:path\");\n\
             const l = r.join(import.meta.dirname, \"data.txt\");\n\
             console.log(\"read\", e.readFileSync(l, \"utf8\"), typeof import.meta);\n",
        ),
        ("/app/data.txt", "hi\n"),
    ]);
    let analysis = analyze(Path::new("/app/probe.mjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/data.txt")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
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
    for expected in ["/app/src/rooted.txt", "/app/src/resolved.txt"] {
        assert!(paths.contains(expected), "{paths:?}");
    }
    for omitted in [
        "/app/data.txt",
        "/app/other.txt",
        "/app/src/data.txt",
        "/app/src/other.txt",
        "/app/src/nested/relative.txt",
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
fn cwd_relative_path_helpers_are_not_anchored_at_the_helper_module() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { readFileSync } from 'node:fs';\n\
             import { join } from 'node:path';\n\
             import { getJoinedDir, getResolvedDir } from './config.mjs';\n\
             readFileSync(join(getJoinedDir(), 'joined.html'));\n\
             readFileSync(join(getResolvedDir(), 'resolved.html'));\n",
        ),
        (
            "/app/config.mjs",
            "import { join, resolve } from 'node:path';\n\
             export function getJoinedDir() { return join('assets'); }\n\
             export function getResolvedDir() { return resolve('assets'); }\n",
        ),
        ("/app/config/assets/joined.html", "wrong\n"),
        ("/app/config/assets/resolved.html", "wrong\n"),
        ("/app/assets/joined.html", "root\n"),
        ("/app/assets/resolved.html", "root\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    assert_eq!(analysis.warnings.len(), 2, "{:?}", analysis.warnings);
    for warning in &analysis.warnings {
        assert!(
            warning.message.contains("process working directory (cwd)"),
            "{}",
            warning.message
        );
    }
}

#[test]
fn records_assets_named_by_relative_module_urls() {
    let fs = MemoryFs::new(&[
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
        ),
        ("/app/cases/data.json", "{}\n"),
        ("/app/cases/text.txt", "text\n"),
        ("/app/cases/imported.txt", "imported\n"),
    ]);
    let analysis = analyze(Path::new("/app/cases/url.mjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/cases/data.json"),
            PathBuf::from("/app/cases/imported.txt"),
            PathBuf::from("/app/cases/text.txt"),
        ])
    );
}

#[test]
fn records_assets_named_by_literal_module_urls_in_bindings_and_object_properties() {
    let fs = MemoryFs::new(&[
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
        ),
        ("/app/data.txt", "data\n"),
        ("/app/nested.txt", "nested\n"),
        ("/app/alias.txt", "alias\n"),
        ("/app/plain.txt", "plain\n"),
        ("/app/assigned.txt", "assigned\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/data.txt"),
            PathBuf::from("/app/nested.txt"),
            PathBuf::from("/app/alias.txt"),
            PathBuf::from("/app/plain.txt"),
            PathBuf::from("/app/assigned.txt"),
        ])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn unused_or_directory_module_urls_do_not_warn() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "const missing = new URL('./missing.txt', import.meta.url);\n\
             const dir = new URL('./assets', import.meta.url);\n\
             console.log(missing, dir);\n",
        ),
        ("/app/assets/file.txt", "data\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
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
fn records_a_declaration_file_named_beside_a_module() {
    let fs = MemoryFs::new(&[
        (
            "/app/compiler.js",
            "const fs = require('node:fs');\nconst libs = ['lib.d.ts', 'helper.js', 'data.json', 'nested/lib.d.ts'];\nfor (const lib of libs) fs.readFileSync(lib);\n",
        ),
        ("/app/lib.d.ts", "/// <reference lib=\"es2020\" />\n"),
        ("/app/helper.js", "module.exports = 42;\n"),
        ("/app/data.json", "{}\n"),
        ("/app/nested/lib.d.ts", "declare const nested: number;\n"),
    ]);
    let analysis = analyze(Path::new("/app/compiler.js"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/lib.d.ts")])
    );
}

#[test]
fn a_resolve_only_target_is_payload_data_not_a_module() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "const tool = require.resolve('./tool');\nconsole.log(tool.endsWith('/tool'));\n",
        ),
        ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/tool")),
        "{:?}",
        analysis.data_files
    );
    assert!(
        !analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/tool"))
    );
    assert_eq!(fs.reads.lock().unwrap().get(Path::new("/app/tool")), None);
}

#[test]
fn a_missing_resolve_only_target_only_warns() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "console.log(require.resolve('./missing.js'));\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    assert!(
        analysis.warnings.iter().any(|warning| !warning.strict
            && warning
                .message
                .contains("resolve-only target `./missing.js` is missing")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_missing_target_still_fails_when_a_resolve_only_reference_also_loads_it() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type":"commonjs"}"#),
        (
            "/app/main.cjs",
            "console.log(require.resolve('./missing.js'));\nrequire('./missing.js');\n",
        ),
    ]);
    assert!(matches!(
        analyze(Path::new("/app/main.cjs"), &fs),
        Err(Error::Resolve { specifier, .. }) if specifier == "./missing.js"
    ));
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
            "conflicting calls",
            format!(
                "const cli = {{ package: 'tool' }};\nconst other = {{ package: 'other' }};\n{load}\nload(cli);\nload(other);\n"
            ),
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
fn a_resolve_only_target_is_still_parsed_when_also_loaded() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "console.log(require.resolve('./tool'));\nrequire('./tool');\n",
        ),
        ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
    ]);
    assert!(matches!(
        analyze(Path::new("/app/main.cjs"), &fs),
        Err(Error::Parse { .. })
    ));
}

#[test]
fn an_extensionless_javascript_module_still_loads() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "console.log(require('./tool'));\n"),
        ("/app/tool", "#!/usr/bin/env node\nmodule.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/tool")),
        "{:?}",
        analysis.files
    );
}

#[test]
fn a_leading_slash_in_a_joined_asset_stays_under_dirname() {
    let fs = MemoryFs::new(&[
        (
            "/app/nested/main.cjs",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, '/public/style.css'), 'utf8');\n",
        ),
        ("/app/nested/public/style.css", "body {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/nested/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/nested/public/style.css")])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_resolved_asset_still_resets_at_a_leading_slash() {
    // Control for the join case: `path.resolve` drops the module directory.
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.resolve(__dirname, '/public/style.css'), 'utf8');\n",
        ),
        ("/public/style.css", "body {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/public/style.css")])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn records_a_concatenated_asset_keeps_its_leading_slash_under_dirname() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "const fs = require('node:fs');\nfs.readFileSync(__dirname + '/data.css', 'utf8');\n",
        ),
        ("/app/data.css", "body {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/data.css")])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn records_an_asset_read_through_a_template_literal_path() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nconst wasmPath = `${__dirname}/one_ini_bg.wasm`;\nfs.readFileSync(wasmPath);\n",
        ),
        ("/app/one_ini_bg.wasm", "wasm"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([PathBuf::from("/app/one_ini_bg.wasm")])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_dynamic_asset_path_is_left_alone() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, name), 'utf8');\n",
        ),
        ("/app/data.css", "body {}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.data_files.is_empty());
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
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
fn records_direct_asset_reads_without_a_proven_fs_binding() {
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
             const reader = { readFileSync: () => 'x', promises: { readFile: async () => 'x' } };\n\
             reader.readFileSync(path.join(__dirname, 'reader.txt'));\n\
             reader.promises.readFile(path.join(__dirname, 'promised.txt'));\n",
        ),
        ("/app/data.txt", "asset-visible\n"),
        ("/app/inline.txt", "inline\n"),
        ("/app/chained.txt", "chained\n"),
        ("/app/reader.txt", "reader\n"),
        ("/app/promised.txt", "promised\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/chained.txt"),
            PathBuf::from("/app/data.txt"),
            PathBuf::from("/app/inline.txt"),
            PathBuf::from("/app/promised.txt"),
            PathBuf::from("/app/reader.txt"),
        ])
    );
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
fn package_root_from_require_resolve_records_package_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\nmodule.exports = path.dirname(require.resolve('widget'));\n",
        ),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "module.exports = require('fs').readdirSync(__dirname);\n",
        ),
        (
            "/app/node_modules/widget/examples/demo.cjs",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let root = PathBuf::from("/app/node_modules/widget");
    let filter = &analysis.static_dirs[&root];
    assert!(filter.is_enumerated());
    assert!(filter.accepts(&root.join("index.cjs")));
}

#[test]
fn imported_path_helper_is_evaluated_for_static_reads() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { readFileSync } from 'node:fs';\n\
             import { join } from 'node:path';\n\
             import { getExportDir } from './config/config.mjs';\n\
             const dir = getExportDir();\n\
             console.log(readFileSync(join(dir, 'template.html'), 'utf8'));\n",
        ),
        (
            "/app/config/config.mjs",
            "import { existsSync } from 'node:fs';\n\
             import { dirname, join } from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const __dirname = dirname(fileURLToPath(import.meta.url));\n\
             export function getExportDir() {\n\
               const base = join(__dirname, '..');\n\
               const folder = existsSync(join(base, 'src')) ? 'src' : 'dist';\n\
               return join(base, folder, 'template');\n\
             }\n",
        ),
        ("/app/dist/template/template.html", "<h1>template</h1>\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(&PathBuf::from("/app/dist/template/template.html")),
        "{:?}",
        analysis.data_files
    );
}

#[test]
fn imported_path_helper_is_cached_and_shares_module_source() {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", "import './a.mjs';\nimport './b.mjs';\n"),
        (
            "/app/a.mjs",
            "import { readFileSync } from 'node:fs';\n\
             import { join } from 'node:path';\n\
             import { getExportDir } from './config.mjs';\n\
             readFileSync(join(getExportDir(), 'one.html'), 'utf8');\n\
             readFileSync(join(getExportDir(), 'two.html'), 'utf8');\n",
        ),
        (
            "/app/b.mjs",
            "import { readFileSync } from 'node:fs';\n\
             import { join } from 'node:path';\n\
             import { getExportDir } from './config.mjs';\n\
             readFileSync(join(getExportDir(), 'three.html'), 'utf8');\n",
        ),
        (
            "/app/config.mjs",
            "import { dirname, join } from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const __dirname = dirname(fileURLToPath(import.meta.url));\n\
             function ignored({ destructured }) { return destructured; }\n\
             function nested(sub) { return join(__dirname, sub); }\n\
             export function getExportDir() {\n\
               ignored({});\n\
               return nested('assets');\n\
             }\n",
        ),
        ("/app/assets/one.html", "1\n"),
        ("/app/assets/two.html", "2\n"),
        ("/app/assets/three.html", "3\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert_eq!(
        analysis.data_files,
        BTreeSet::from([
            PathBuf::from("/app/assets/one.html"),
            PathBuf::from("/app/assets/three.html"),
            PathBuf::from("/app/assets/two.html"),
        ])
    );
    // `config.mjs` is read once across both `imported_call` evaluations and its
    // own graph visit.
    assert_eq!(
        fs.reads.lock().unwrap().get(Path::new("/app/config.mjs")),
        Some(&1)
    );
}

#[test]
fn records_a_static_directory_scanned_through_dirname() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nconst dir = __dirname + '/plugins';\nfs.readdirSync(dir);\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/plugins")];
    assert!(filter.is_enumerated());
    assert!(!filter.accepts(Path::new("/app/plugins/plugin.cjs")));
}

#[test]
fn records_a_static_directory_scanned_through_promises() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nfs.promises.readdir(__dirname + '/plugins');\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert_eq!(
        analysis.static_dirs,
        BTreeMap::from([(PathBuf::from("/app/plugins"), StaticDir::enumerated())])
    );
}

#[test]
fn enumeration_and_a_computed_load_keep_both_signals() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nfor (const file of fs.readdirSync(__dirname + '/plugins')) require('./plugins/' + file);\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/plugins")];
    assert!(filter.is_enumerated());
    assert!(filter.accepts(Path::new("/app/plugins/plugin.cjs")));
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
    let directories = MemoryDirectories { fs: &fs };
    let analysis = analyze_roots_with_directories(
        Path::new("/app/main.cjs"),
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &directories,
    )
    .unwrap();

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
    let analysis = analyze_roots_with_directories(
        entry,
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &MemoryDirectories { fs: &fs },
    )
    .unwrap();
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
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const names = ['one'];\nfor (const name of names) require('./lib/formatters/' + name + '.cjs');\n",
        ),
        ("/app/lib/formatters/one.cjs", "module.exports = 1;\n"),
        ("/app/lib/formatters/one.js", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/lib/formatters")];
    assert!(filter.accepts(Path::new("/app/lib/formatters/one.cjs")));
    assert!(!filter.accepts(Path::new("/app/lib/formatters/one.js")));
}

#[test]
fn a_concatenated_module_load_requires_a_directory_separator() {
    // `'./plugins' + name` can name the sibling `plugins-extra` as easily as
    // a child of `./plugins`, so it does not prove a directory.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const name = process.argv[2];\nrequire('./plugins' + name);\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 1;\n"),
        ("/app/plugins-extra.cjs", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_concatenated_module_load_keeps_a_non_extension_suffix_diagnostic() {
    // `/index.js` selects a path below `./plugins`, not an entry in it, so the
    // suffix cannot turn the directory's files into module roots.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const name = process.argv[2];\nrequire('./plugins/' + name + '/index.js');\n",
        ),
        ("/app/plugins/one/index.js", "module.exports = 1;\n"),
        ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_joined_module_load_keeps_a_non_extension_suffix_diagnostic() {
    // The same rule holds when `join` inserts the separators: appending
    // `/index.js` names a path below the directory, not an entry in it.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\nconst name = process.argv[2];\nrequire(path.join(__dirname, 'plugins', name + '/index.js'));\n",
        ),
        ("/app/plugins/one/index.js", "module.exports = 1;\n"),
        ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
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
    let analysis = analyze_roots_with_directories(
        entry,
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &MemoryDirectories { fs: &fs },
    )
    .unwrap();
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
fn direct_eval_keeps_a_computed_manifest_dynamic() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            r#"const paths = { package: "old" };
               eval('paths.package = "needed"');
               require.resolve(`${paths.package}/package.json`);"#,
        ),
        ("/app/node_modules/old/package.json", r#"{"name":"old"}"#),
    ]);
    let result = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(result.data_files.is_empty());
    assert!(result.warnings.iter().any(|warning| warning.strict));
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
fn a_require_path_resolved_from_the_working_directory_is_left_alone() {
    // Control for the rooted case: `path.resolve('cli/entry.js')` is relative to
    // the process working directory, which packing does not know.
    let fs = MemoryFs::new(&[
        (
            "/app/lib/cli.js",
            "const path = require('node:path');\nrequire(path.resolve('cli/entry.js'));\n",
        ),
        ("/app/lib/cli/entry.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/cli.js"), &fs).unwrap();
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/lib/cli/entry.js")),
        "{:?}",
        analysis.files
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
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
fn a_direct_template_without_a_literal_extension_keeps_its_warning() {
    // Control for the bounded directory: only a literal extension bounds the
    // candidates the template can name.
    let fs = MemoryFs::new(&[
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\nrequire(`./commands/${command}`);\n",
        ),
        ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_resolve_only_direct_template_keeps_its_warning() {
    // `require.resolve` only locates its target, so the candidate directory is
    // not a module subtree to pack.
    let fs = MemoryFs::new(&[
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\nmodule.exports = require.resolve(`./commands/${command}.js`);\n",
        ),
        ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_guarded_direct_template_keeps_its_warning() {
    // A guarded load may be absent at run time; packing the directory as a
    // required include root would promote it to a required subtree.
    let fs = MemoryFs::new(&[
        (
            "/app/lib/npm.js",
            "const command = process.argv[2];\ntry { require(`./commands/${command}.js`); } catch {}\n",
        ),
        ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_computed_module_load_without_a_literal_dir_keeps_its_warning() {
    let fs = MemoryFs::new(&[(
        "/app/lib/main.cjs",
        "const path = require('node:path');\n\
         const name = process.argv[2];\n\
         require(path.resolve(process.cwd(), name));\n",
    )]);
    let analysis = analyze(Path::new("/app/lib/main.cjs"), &fs).unwrap();
    assert!(analysis.static_dirs.is_empty());
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
}

#[test]
fn a_dynamic_directory_scan_is_left_alone() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('node:fs');\nfs.readdirSync(__dirname + '/' + process.argv[2]);\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
}

#[test]
fn an_unrelated_readdir_is_left_alone() {
    // Only `fs` enumerates files the payload carries; another object's
    // `readdirSync` returns whatever it likes.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const scanner = { readdirSync: () => ['plugin.cjs'] };\nscanner.readdirSync(__dirname + '/plugins');\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
}

#[test]
fn an_unrelated_promises_readdir_is_left_alone() {
    // The promise API only counts on the `fs` binding, like `readdirSync`.
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const scanner = { promises: { readdir: () => ['plugin.cjs'] } };\nscanner.promises.readdir(__dirname + '/plugins');\n",
        ),
        ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
}

#[test]
fn direct_eval_does_not_approve_a_constant_asset() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('fs');\nconst path = require('path');\nconst opts = { BANNER: './lib/motd' };\neval(\"opts.BANNER = './lib/evil'\");\nfs.readFileSync(path.join(__dirname, opts.BANNER));\n",
        ),
        ("/app/lib/motd", "banner\n"),
        ("/app/lib/evil", "evil\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        !analysis.data_files.contains(Path::new("/app/lib/motd")),
        "{analysis:?}"
    );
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

#[test]
fn a_path_read_from_a_relative_dependency_constant_is_an_asset() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const fs = require('fs');\nconst path = require('path');\nconst options = require('./options.js');\nfs.readFileSync(path.join(__dirname, options.BANNER));\n",
        ),
        (
            "/app/options.js",
            "module.exports = { BANNER: './lib/motd' };\n",
        ),
        ("/app/lib/motd", "banner\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/lib/motd")),
        "{analysis:?}"
    );
}

#[test]
fn shared_constants_reuse_sources_for_analysis_and_payload() {
    let importer = "import { readFileSync } from 'node:fs';\n\
                    import { join } from 'node:path';\n\
                    import { text } from './options.ts';\n\
                    import { json } from './options.js';\n\
                    readFileSync(join(__dirname, text.TXT));\n\
                    readFileSync(join(__dirname, json.JSON));\n";
    let fs = MemoryFs::new(&[
        ("/app/package.json", "{}\n"),
        (
            "/app/main.mjs",
            "import './a.mjs';\nimport './b.mjs';\nimport './options.js';\n",
        ),
        ("/app/a.mjs", importer),
        ("/app/b.mjs", importer),
        (
            "/app/options.ts",
            "export const text: object = { TXT: 'data.txt' };\n",
        ),
        (
            "/app/options.js",
            "export const json = { JSON: 'data.json' };\n",
        ),
        ("/app/data.txt", "text\n"),
        ("/app/data.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    let files = analysis
        .payload_files(Path::new("/app"), &fs, |_| {})
        .unwrap();
    let source = |path| &files.iter().find(|file| file.path == path).unwrap().source;
    assert!(matches!(
        source("/app/package.json"),
        PayloadSource::Bytes(b"{}\n")
    ));
    assert!(
        matches!(source("/app/a.mjs"), PayloadSource::Bytes(bytes) if *bytes == importer.as_bytes())
    );
    assert!(
        matches!(source("/app/options.ts"), PayloadSource::JavaScript(js) if !js.contains(": object"))
    );
    assert!(matches!(source("/app/options.js"), PayloadSource::Bytes(_)));
    assert!(matches!(source("/app/data.txt"), PayloadSource::Host(_)));
    assert!(matches!(source("/app/data.json"), PayloadSource::Host(_)));
    for path in ["/app/options.ts", "/app/options.js", "/app/package.json"] {
        assert_eq!(
            fs.reads.lock().unwrap().get(Path::new(path)),
            Some(&1),
            "{path}"
        );
    }
    for path in ["/app/options.ts", "/app/options.js"] {
        assert_eq!(
            fs.format_checks.lock().unwrap().get(Path::new(path)),
            Some(&1),
            "{path}"
        );
    }
}

fn dual_helper_fixture() -> MemoryFs {
    MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { readFileSync } from 'node:fs';\n\
             import { join } from 'node:path';\n\
             import { getAssetDir } from 'dual-helper';\n\
             import './cjs_user.cjs';\n\
             readFileSync(join(getAssetDir(), 'template.html'), 'utf8');\n",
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
            "import { dirname, join } from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const __dirname = dirname(fileURLToPath(import.meta.url));\n\
             export function getAssetDir() { return join(__dirname, '..', 'esm-assets'); }\n",
        ),
        (
            "/app/node_modules/dual-helper/custom/index.mjs",
            "import { dirname, join } from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const __dirname = dirname(fileURLToPath(import.meta.url));\n\
             export function getAssetDir() { return join(__dirname, '..', 'custom-assets'); }\n",
        ),
        (
            "/app/node_modules/dual-helper/cjs/index.cjs",
            "module.exports = { getAssetDir: () => 'unused' };\n",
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
fn imported_path_helper_and_require_resolve_respect_dual_exports_and_custom_conditions() {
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

    // Custom condition: imported path helper follows "custom" before "import".
    let custom = analyze_with(
        Path::new("/app/main.mjs"),
        &fs,
        &BTreeSet::new(),
        &["custom".to_owned()],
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
fn records_a_static_directory_passed_to_a_helper() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\nconst help = require('./helper.cjs');\nhelp({ dir: path.join(__dirname, 'help'), ext: '.txt' });\n",
        ),
        ("/app/helper.cjs", "module.exports = () => 1;\n"),
        ("/app/help/help.txt", "help text\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = &analysis.static_dirs[Path::new("/app/help")];
    assert!(filter.is_enumerated());
    assert!(analysis.data_files.is_empty());
}

#[test]
fn records_a_static_file_passed_to_a_helper() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\nrequire('./helper.cjs')(path.join(__dirname, 'config.json'));\n",
        ),
        ("/app/helper.cjs", "module.exports = () => 1;\n"),
        ("/app/config.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.data_files.contains(Path::new("/app/config.json")),
        "{:?}",
        analysis.data_files
    );
}

#[test]
fn path_component_arguments_do_not_record_intermediate_directories() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { join } from 'node:path';\n\
             import { getDocsPath } from './config.mjs';\n\
             export const guide = join(getDocsPath(), 'guide.md');\n\
             export const url = import.meta.url;\n",
        ),
        (
            "/app/config.mjs",
            "import { dirname, join } from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const here = dirname(fileURLToPath(import.meta.url));\n\
             export function getDocsPath() { return join(here, 'docs'); }\n",
        ),
        ("/app/docs/guide.md", "guide\n"),
        ("/app/docs/image.png", "image\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        !analysis.static_dirs.contains_key(Path::new("/app/docs")),
        "{:?}",
        analysis.static_dirs
    );
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
}

#[test]
fn static_argument_paths_stay_inside_the_package_root() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const path = require('node:path');\nrequire('./helper.cjs')(path.join(__dirname, '..', 'outside'));\n",
        ),
        ("/app/helper.cjs", "module.exports = () => 1;\n"),
        ("/outside/file.txt", "outside\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis.static_dirs.is_empty(),
        "{:?}",
        analysis.static_dirs
    );
    assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);

    let dependency = MemoryFs::new(&[
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"lib/index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/lib/index.cjs",
            "const path = require('node:path');\nmodule.exports = require('./helper.cjs')({ dir: path.join(__dirname, '../help') });\n",
        ),
        (
            "/app/node_modules/widget/lib/helper.cjs",
            "module.exports = () => 1;\n",
        ),
        ("/app/node_modules/widget/help/help.txt", "help\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &dependency).unwrap();
    assert!(
        analysis
            .static_dirs
            .contains_key(Path::new("/app/node_modules/widget/help")),
        "{:?}",
        analysis.static_dirs
    );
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
fn computed_font_path_records_the_font_directory() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const loadFontSync = require('figlet');\nmodule.exports = loadFontSync('Standard');\n",
        ),
        (
            "/app/node_modules/figlet/package.json",
            r#"{"name":"figlet","main":"./lib/node-figlet.js"}"#,
        ),
        (
            "/app/node_modules/figlet/lib/node-figlet.js",
            "const fs = require('fs');\n\
             const path = require('path');\n\
             const fontDir = path.join(__dirname, '/../fonts/');\n\
             module.exports = function loadFontSync(name) {\n\
               return fs.readFileSync(path.join(fontDir, name + '.flf'), 'utf8');\n\
             };\n",
        ),
        ("/app/node_modules/figlet/fonts/Standard.flf", "flf\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let filter = analysis
        .static_dirs
        .get(Path::new("/app/node_modules/figlet/fonts"))
        .unwrap_or_else(|| panic!("missing font directory: {:?}", analysis.static_dirs));
    assert!(filter.is_enumerated());
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn computed_font_path_with_a_static_module_dirname_condition_records_fonts() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "module.exports = require('figlet');\n"),
        (
            "/app/node_modules/figlet/package.json",
            r#"{"name":"figlet","main":"./dist/node-figlet.cjs"}"#,
        ),
        (
            "/app/node_modules/figlet/dist/node-figlet.cjs",
            r"const fs = require('fs');
const path = require('path');
const url = require('url');
const moduleDirname = {}.url ? path.dirname((0, url.fileURLToPath)({}.url)) : __dirname;
const fontPath = path.join(moduleDirname, '/../fonts/');
const nodeFiglet = { defaults(options) { return options || { fontPath: './fonts' }; } };
nodeFiglet.defaults({ fontPath });
module.exports = function loadFontSync(name) {
  return fs.readFileSync(path.join(nodeFiglet.defaults().fontPath, name + '.flf'), 'utf8');
};
",
        ),
        ("/app/node_modules/figlet/fonts/Standard.flf", "flf\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .static_dirs
            .contains_key(Path::new("/app/node_modules/figlet/fonts")),
        "{:?}",
        analysis.static_dirs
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
fn package_manifest_assets_include_globbed_runtime_trees() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/parley-deck-skill/package.json",
            r#"{
                "name": "parley-deck-skill",
                "main": "bin/parley-deck-skill.js",
                "pkg": {
                    "assets": [
                        "skills/parley-deck/SKILL.md",
                        "skills/**/*",
                        "plugin.json",
                        "gemini-extension.json"
                    ]
                }
            }"#,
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
    ]);
    let analysis = analyze(
        Path::new("/app/node_modules/parley-deck-skill/bin/parley-deck-skill.js"),
        &fs,
    )
    .unwrap();
    for expected in [
        "/app/node_modules/parley-deck-skill/skills/parley-deck/SKILL.md",
        "/app/node_modules/parley-deck-skill/skills/parley-deck/agents/manifest.yaml",
        "/app/node_modules/parley-deck-skill/skills/parley-extra/SKILL.md",
        "/app/node_modules/parley-deck-skill/plugin.json",
        "/app/node_modules/parley-deck-skill/gemini-extension.json",
    ] {
        assert!(
            analysis.data_files.contains(Path::new(expected)),
            "missing {expected}: {:?}",
            analysis.data_files
        );
    }
    assert!(!analysis.data_files.contains(Path::new(
        "/app/node_modules/parley-deck-skill/unlisted.txt"
    )));
}

#[test]
fn package_manifest_assets_keep_single_segment_globs_bounded() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/@diva.exchange/explorer/package.json",
            r#"{
                "name": "@diva.exchange/explorer",
                "main": "dist/main.js",
                "pkg": {"assets": ["static/**/*", "view/*"]}
            }"#,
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
    ]);
    let analysis = analyze(
        Path::new("/app/node_modules/@diva.exchange/explorer/dist/main.js"),
        &fs,
    )
    .unwrap();
    for expected in [
        "/app/node_modules/@diva.exchange/explorer/static/version",
        "/app/node_modules/@diva.exchange/explorer/static/media/logo.png",
        "/app/node_modules/@diva.exchange/explorer/view/about.pug",
    ] {
        assert!(
            analysis.data_files.contains(Path::new(expected)),
            "missing {expected}: {:?}",
            analysis.data_files
        );
    }
    for excluded in [
        "/app/node_modules/@diva.exchange/explorer/view/nested/extra.pug",
        "/app/node_modules/@diva.exchange/explorer/other.txt",
    ] {
        assert!(
            !analysis.data_files.contains(Path::new(excluded)),
            "unexpected {excluded}: {:?}",
            analysis.data_files
        );
    }
}

#[test]
fn a_package_root_member_path_is_followed_for_assets() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/diva-explorer/package.json",
            r#"{"name":"diva-explorer","main":"dist/main.js"}"#,
        ),
        (
            "/app/node_modules/diva-explorer/dist/main.js",
            "module.exports = new (require('./config').Config)();\n",
        ),
        (
            "/app/node_modules/diva-explorer/dist/config.js",
            "const fs = require('fs');\nconst path = require('path');\nclass Config {\n  constructor() {\n    this.path_app = path.join(__dirname, '/../');\n    this.version = fs.readFileSync(path.join(this.path_app, '/static/version')).toString();\n  }\n}\nmodule.exports = { Config };\n",
        ),
        (
            "/app/node_modules/diva-explorer/static/version",
            "3.4.4-0.34.1\n",
        ),
    ]);
    let analysis = analyze(
        Path::new("/app/node_modules/diva-explorer/dist/main.js"),
        &fs,
    )
    .unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/diva-explorer/static/version")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn figlet_namespace_interop_alias_includes_every_font() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "module.exports = require('figlet');\n"),
        (
            "/app/node_modules/figlet/package.json",
            r#"{"name":"figlet","main":"./dist/node-figlet.cjs"}"#,
        ),
        (
            "/app/node_modules/figlet/dist/node-figlet.cjs",
            r#"var __toESM = (mod, isNodeMode, target) => mod;
let fs = require("fs");
fs = __toESM(fs, 1);
let path = require("path");
path = __toESM(path, 1);
let url = require("url");
var moduleDirname = {}.url ? path.dirname((0, url.fileURLToPath)({}.url)) : __dirname;
var fontPath = path.join(moduleDirname, "/../fonts/");
var nodeFiglet = { defaults(options) { return options || { fontPath: './fonts' }; } };
nodeFiglet.defaults({ fontPath });
nodeFiglet.loadFontSync = function(font) {
  return fs.readFileSync(path.join(nodeFiglet.defaults().fontPath, font + ".flf"), "utf8");
};
nodeFiglet.fontsSync = function() {
  return fs.readdirSync(nodeFiglet.defaults().fontPath);
};
module.exports = nodeFiglet;
"#,
        ),
        (
            "/app/node_modules/figlet/fonts/Standard.flf",
            "flf standard\n",
        ),
        ("/app/node_modules/figlet/fonts/Ghost.flf", "flf ghost\n"),
    ]);
    let analysis = analyze_roots_with_directories(
        Path::new("/app/main.cjs"),
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &MemoryDirectories { fs: &fs },
    )
    .unwrap();
    let filter = analysis
        .static_dirs
        .get(Path::new("/app/node_modules/figlet/fonts"))
        .unwrap_or_else(|| panic!("missing font directory: {:?}", analysis.static_dirs));
    assert!(filter.is_enumerated());
    for font in ["Standard.flf", "Ghost.flf"] {
        assert!(
            analysis.data_files.contains(&PathBuf::from(format!(
                "/app/node_modules/figlet/fonts/{font}"
            ))),
            "missing {font}: {:?}",
            analysis.data_files
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn fs_probe_finds_vendored_proto_tree_in_a_package_ancestor() {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", "import '@apiscope/collector';\n"),
        (
            "/app/node_modules/@apiscope/collector/package.json",
            r#"{"name":"@apiscope/collector","type":"module","main":"dist/index.js"}"#,
        ),
        (
            "/app/node_modules/@apiscope/collector/dist/index.js",
            r"import { dirname, join } from 'node:path';
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
function findProtoRootDirectory(startDirectory) {
  let candidate = startDirectory;
  for (let depth = 0; depth < 6; depth += 1) {
    const protoCandidate = join(candidate, 'proto');
    if (existsSync(join(protoCandidate, 'opentelemetry'))) return protoCandidate;
    const parent = dirname(candidate);
    if (parent === candidate) break;
    candidate = parent;
  }
  throw new Error('unable to locate the vendored otlp proto directory');
}
const protoRootDirectory = findProtoRootDirectory(dirname(fileURLToPath(import.meta.url)));
export function loadTrace() {
  return readFileSync(join(protoRootDirectory, 'opentelemetry', 'proto', 'trace', 'v1', 'trace.proto'), 'utf8');
}
",
        ),
        (
            "/app/node_modules/@apiscope/collector/proto/opentelemetry/proto/collector/trace/v1/trace_service.proto",
            "service TraceService {}\n",
        ),
        (
            "/app/node_modules/@apiscope/collector/proto/opentelemetry/proto/trace/v1/trace.proto",
            "message Span {}\n",
        ),
    ]);
    let analysis = analyze_roots_with_directories(
        Path::new("/app/main.mjs"),
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &MemoryDirectories { fs: &fs },
    )
    .unwrap();
    let proto_dir = Path::new("/app/node_modules/@apiscope/collector/proto/opentelemetry");
    let filter = analysis
        .static_dirs
        .get(proto_dir)
        .unwrap_or_else(|| panic!("missing proto directory: {:?}", analysis.static_dirs));
    assert!(filter.is_enumerated());
    for proto in [
        "/app/node_modules/@apiscope/collector/proto/opentelemetry/proto/collector/trace/v1/trace_service.proto",
        "/app/node_modules/@apiscope/collector/proto/opentelemetry/proto/trace/v1/trace.proto",
    ] {
        assert!(
            analysis.data_files.contains(Path::new(proto)),
            "missing {proto}: {:?}",
            analysis.data_files
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "fixture exercises the complete UMD/candidate loop probe layout in one analysis"
)]
fn fs_probe_finds_candidate_loop_migration_and_registry_assets() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { registry } from '@scope/tool/dist/cli/index.mjs';\nconsole.log(registry);\n",
        ),
        (
            "/app/node_modules/@scope/tool/package.json",
            r#"{"name":"@scope/tool","type":"module","main":"dist/cli/index.mjs"}"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/cli/index.mjs",
            r#"import { existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
function resolveMigrationsDir() {
  const here = dirname(fileURLToPath(import.meta.url));
  const candidates = [
    resolve(here, "../db/migrations"),
    resolve(here, "../../src/db/migrations"),
    resolve(process.cwd(), "src/db/migrations"),
    resolve(process.cwd(), "dist/db/migrations")
  ];
  for (const c of candidates) {
    if (existsSync(resolve(c, "meta", "_journal.json"))) return c;
  }
  throw new Error("missing migrations");
}
function resolveBundledRegistryPath() {
  const here = dirname(fileURLToPath(import.meta.url));
  const candidates = [
    resolve(here, "..", "..", "..", "registry", "agents.json"),
    resolve(here, "..", "..", "registry", "agents.json"),
    resolve(here, "..", "registry", "agents.json"),
    resolve(process.cwd(), "registry", "agents.json")
  ];
  for (const c of candidates) if (existsSync(c)) return c;
  return null;
}
function resolveBundledTemplatePath(projectRootRelative) {
  const registryPath = resolveBundledRegistryPath();
  if (!registryPath) return null;
  const registryRoot = registryPath.replace(/agents\.json$/, "");
  const candidate = resolve(registryRoot, "..", projectRootRelative);
  return existsSync(candidate) ? candidate : null;
}
export const migrations = resolveMigrationsDir();
export const registry = resolveBundledRegistryPath();
export const template = resolveBundledTemplatePath("registry/templates/openclaw.json");
"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/db/migrations/meta/_journal.json",
            r#"{"version":"7","entries":[]}"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/db/migrations/meta/0000_snapshot.json",
            "{}\n",
        ),
        (
            "/app/node_modules/@scope/tool/dist/db/migrations/0000_init.sql",
            "create table agents (id text);\n",
        ),
        (
            "/app/node_modules/@scope/tool/dist/registry/agents.json",
            r#"{"agents":[]}"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/registry/providers.json",
            r#"{"providers":[]}"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/registry/services.json",
            r#"{"services":[]}"#,
        ),
        (
            "/app/node_modules/@scope/tool/dist/registry/snippets/hermes.yaml",
            "mcp: {}\n",
        ),
        (
            "/app/node_modules/@scope/tool/dist/registry/templates/openclaw.json",
            "{}\n",
        ),
        (
            "/app/node_modules/@scope/tool/dist/unrelated/other.txt",
            "not probed\n",
        ),
    ]);
    let analysis = analyze_roots_with_directories(
        Path::new("/app/main.mjs"),
        &[],
        &fs,
        &BTreeSet::new(),
        &[],
        &MemoryDirectories { fs: &fs },
    )
    .unwrap();
    for directory in [
        "/app/node_modules/@scope/tool/dist/db/migrations",
        "/app/node_modules/@scope/tool/dist/registry",
    ] {
        let filter = analysis
            .static_dirs
            .get(Path::new(directory))
            .unwrap_or_else(|| panic!("missing {directory}: {:?}", analysis.static_dirs));
        assert!(filter.is_enumerated());
    }
    for asset in [
        "/app/node_modules/@scope/tool/dist/db/migrations/meta/_journal.json",
        "/app/node_modules/@scope/tool/dist/db/migrations/meta/0000_snapshot.json",
        "/app/node_modules/@scope/tool/dist/db/migrations/0000_init.sql",
        "/app/node_modules/@scope/tool/dist/registry/agents.json",
        "/app/node_modules/@scope/tool/dist/registry/providers.json",
        "/app/node_modules/@scope/tool/dist/registry/services.json",
        "/app/node_modules/@scope/tool/dist/registry/snippets/hermes.yaml",
        "/app/node_modules/@scope/tool/dist/registry/templates/openclaw.json",
    ] {
        assert!(
            analysis.data_files.contains(Path::new(asset)),
            "missing {asset}: {:?}",
            analysis.data_files
        );
    }
    assert!(
        !analysis.data_files.contains(Path::new(
            "/app/node_modules/@scope/tool/dist/unrelated/other.txt"
        )),
        "unrelated package file included: {:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_looped_fs_probe_does_not_include_its_package_root() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "module.exports = require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"bin/index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/bin/index.cjs",
            "const { existsSync } = require('node:fs');\n\
             const { join, resolve } = require('node:path');\n\
             const candidates = [resolve(__dirname, '..')];\n\
             for (const c of candidates) {\n\
               if (existsSync(join(c, 'index.cjs'))) module.exports = require('../../root-entry.cjs');\n\
             }\n",
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "module.exports = 1;\n",
        ),
        ("/app/root-entry.cjs", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        !analysis
            .static_dirs
            .contains_key(Path::new("/app/node_modules/widget")),
        "{:?}",
        analysis.static_dirs
    );
}

#[test]
fn a_bundled_helper_binary_built_from_dirname_is_packed_as_data() {
    let mut fs = MemoryFs::new(&[
        ("/app/main.cjs", "module.exports = require('node-jq');\n"),
        (
            "/app/node_modules/node-jq/package.json",
            r#"{"name":"node-jq","main":"lib/jq.js"}"#,
        ),
        (
            "/app/node_modules/node-jq/lib/command.js",
            r#"function _interop_require_wildcard(obj, nodeInterop) { return obj; }
const _nodepath = _interop_require_wildcard(require("node:path"), 1);
const JQ_PATH = process.env.JQ_PATH ?? process.env.npm_config_jq_path ?? _nodepath.join(__dirname, '..', 'bin', 'jq');
const commandFactory = () => ({ command: JQ_PATH, args: [] });
module.exports = { commandFactory };
"#,
        ),
        (
            "/app/node_modules/node-jq/lib/exec.js",
            r#"const cp = require("node:child_process");
module.exports = (command, args) => cp.spawn(command, args);
"#,
        ),
        (
            "/app/node_modules/node-jq/lib/jq.js",
            r"const { commandFactory } = require('./command');
const exec = require('./exec');
module.exports = () => {
  const { command } = commandFactory();
  return exec(command, []);
};
",
        ),
    ]);
    fs.insert_bytes(
        "/app/node_modules/node-jq/bin/jq",
        &[0x7f, b'E', b'L', b'F', 0, 1, 2],
    );
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/node_modules/node-jq/bin/jq")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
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
fn records_a_module_url_href_asset_and_rejects_an_unstable_url() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "const wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\nconsole.log(wasmUrl);\n",
        ),
        ("/app/assets/mod.wasm", "wasm\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/assets/mod.wasm")),
        "{:?}",
        analysis.data_files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "URL = globalThis.URL;\nconst wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\nconsole.log(wasmUrl);\n",
        ),
        ("/app/assets/mod.wasm", "wasm\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis
            .data_files
            .contains(Path::new("/app/assets/mod.wasm")),
        "{:?}",
        analysis.data_files
    );

    for invalid in [
        "const URL = class {};\nconst wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\n",
        "URL = function () {};\nconst wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\n",
        "import.meta.url = '/app/other.js';\nconst wasmUrl = new URL('./assets/mod.wasm', import.meta.url).href;\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", invalid),
            ("/app/assets/mod.wasm", "wasm\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            !analysis
                .data_files
                .contains(Path::new("/app/assets/mod.wasm")),
            "{invalid}: {:?}",
            analysis.data_files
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
fn resolves_extensionless_static_spawn_targets_in_node_extension_order() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        (
            "/app/main.mjs",
            "import { spawn } from 'node:child_process';\n\
             import path from 'node:path';\n\
             import { fileURLToPath } from 'node:url';\n\
             const target = path.join(path.dirname(fileURLToPath(import.meta.url)), 'runner');\n\
             spawn(process.argv[0], ['--', target]);\n",
        ),
        (
            "/app/runner.js",
            "import './helper.js';\nexport default 1;\n",
        ),
        ("/app/helper.js", "export const helper = 1;\n"),
        ("/app/runner.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    for path in ["/app/runner.js", "/app/helper.js"] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "missing {path}: {:?}",
            analysis.files
        );
    }
    assert!(
        !analysis.files.contains(&PathBuf::from("/app/runner.json"))
            && !analysis.data_files.contains(Path::new("/app/runner.json")),
        "{analysis:?}"
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let source = "import path from 'node:path';\n\
                  import { fileURLToPath } from 'node:url';\n\
                  const target = path.join(path.dirname(fileURLToPath(import.meta.url)), 'only');\n\
                  console.log(target);\n";
    for files in [
        &[("/app/only.json", "{}")][..],
        &[("/app/only.node", "native")][..],
    ] {
        let mut entries = vec![
            ("/app/package.json", r#"{"name":"app","type":"module"}"#),
            ("/app/main.mjs", source),
        ];
        entries.extend_from_slice(files);
        let fs = MemoryFs::new(&entries);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        let expected = PathBuf::from(files[0].0);
        assert!(
            analysis.files.contains(&expected),
            "{}: {:?}",
            expected.display(),
            analysis.files
        );
    }
}
