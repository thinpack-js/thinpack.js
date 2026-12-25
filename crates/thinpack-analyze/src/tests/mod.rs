mod assets;
mod capabilities;
mod determinism;
mod discovery;
mod native_addons;
mod resolution;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use thinpack_resolve::{FileSystem, Format};

use crate::{
    Analysis, AnalyzeOptions, DirectoryExpansion, Error, StaticDir, StaticDirPolicy,
    TargetPlatform, analyze, analyze_with,
};

pub(super) struct MemoryFs {
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) directories: BTreeSet<PathBuf>,
    pub(super) reads: Mutex<BTreeMap<PathBuf, usize>>,
    pub(super) format_checks: Mutex<BTreeMap<PathBuf, usize>>,
}

impl MemoryFs {
    pub(super) fn new(files: &[(&str, &str)]) -> Self {
        let mut fs = Self {
            files: BTreeMap::new(),
            directories: BTreeSet::new(),
            reads: Mutex::default(),
            format_checks: Mutex::default(),
        };
        for (path, contents) in files {
            fs.insert(path, contents.as_bytes().to_vec());
        }
        fs
    }

    pub(super) fn insert_bytes(&mut self, path: &str, contents: &[u8]) {
        self.insert(path, contents.to_vec());
    }

    fn insert(&mut self, path: &str, contents: Vec<u8>) {
        let path = PathBuf::from(path);
        let mut ancestor = path.parent();
        while let Some(directory) = ancestor {
            if !self.directories.insert(directory.to_path_buf()) {
                break;
            }
            ancestor = directory.parent();
        }
        self.files.insert(path, contents);
    }
}

impl FileSystem for MemoryFs {
    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.directories.contains(path)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let contents = self
            .files
            .get(path)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        *self
            .reads
            .lock()
            .unwrap()
            .entry(path.to_path_buf())
            .or_default() += 1;
        Ok(contents.clone())
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if !self.directories.contains(path) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let mut entries = BTreeSet::new();
        for candidate in self.files.keys().chain(self.directories.iter()) {
            if candidate.parent() == Some(path) && candidate != path {
                entries.insert(candidate.clone());
            }
        }
        Ok(entries.into_iter().collect())
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        *self
            .format_checks
            .lock()
            .unwrap()
            .entry(path.to_path_buf())
            .or_default() += 1;
        None
    }
}

pub(super) struct MemoryDirectories<'a> {
    pub(super) fs: &'a MemoryFs,
}

impl StaticDirPolicy for MemoryDirectories<'_> {
    fn expand(
        &self,
        directory: &Path,
        filter: &StaticDir,
        data: bool,
        modules: bool,
    ) -> io::Result<DirectoryExpansion> {
        let mut expansion = DirectoryExpansion::default();
        for path in self.fs.files.keys() {
            if path.as_path() == directory
                || !path.starts_with(directory)
                || !filter.accepts_runtime_entry(directory, path, false)
            {
                continue;
            }
            if data {
                expansion.data.push(path.clone());
            }
            if modules && filter.accepts(path) {
                expansion.modules.push(path.clone());
            }
        }
        Ok(expansion)
    }
}

pub(super) fn analyze_with_dirs(entry: &Path, fs: &MemoryFs) -> Result<Analysis, Error> {
    let directories = MemoryDirectories { fs };
    analyze_with(
        entry,
        fs,
        &AnalyzeOptions::new().with_static_dirs(&directories),
    )
}

pub(super) fn analyze_target_with_dirs(
    entry: &Path,
    fs: &MemoryFs,
    target: TargetPlatform,
) -> Result<Analysis, Error> {
    let directories = MemoryDirectories { fs };
    analyze_with(
        entry,
        fs,
        &AnalyzeOptions::new()
            .with_static_dirs(&directories)
            .with_target(target),
    )
}

pub(super) fn analyze_roots(
    entry: &Path,
    roots: &[PathBuf],
    fs: &MemoryFs,
) -> Result<Analysis, Error> {
    analyze_with(entry, fs, &AnalyzeOptions::new().with_roots(roots))
}

pub(super) fn analyze_for_target(
    entry: &Path,
    fs: &MemoryFs,
    target: TargetPlatform,
) -> Result<Analysis, Error> {
    analyze_with(entry, fs, &AnalyzeOptions::new().with_target(target))
}

pub(super) fn capabilities(analysis: &Analysis) -> Vec<String> {
    let mut roots: Vec<String> = analysis
        .builtins
        .keys()
        .filter_map(|builtin| thinpack_caps::module_for_builtin(builtin))
        .map(|module| module.name.to_owned())
        .collect();
    roots.extend(analysis.global_modules.iter().cloned());
    thinpack_caps::closure(&roots)
        .unwrap()
        .iter()
        .map(|module| module.name.to_owned())
        .collect()
}

#[test]
fn walks_relative_and_builtin_requires() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", "{}"),
        (
            "/app/main.js",
            "const path = require('node:path');\nrequire('./lib');\n",
        ),
        ("/app/lib/index.js", "require('node:events');\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.files,
        vec![
            PathBuf::from("/app/lib/index.js"),
            PathBuf::from("/app/main.js")
        ]
    );
    assert_eq!(capabilities(&analysis), vec!["events", "path", "process"]);
    assert_eq!(
        analysis.builtins["events"],
        BTreeSet::from([PathBuf::from("/app/lib/index.js")])
    );
    assert_eq!(analysis.warnings, Vec::new());
}

#[test]
fn collects_esm_specifiers() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "module"}"#),
        (
            "/app/main.js",
            "import './a.js';\nexport * from './b.js';\n",
        ),
        ("/app/a.js", "export const a = 1;\n"),
        ("/app/b.js", "export const b = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(analysis.files.len(), 3);
}

#[test]
fn a_nested_manifest_decides_the_dialect_of_its_files() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name": "app"}"#),
        ("/app/main.js", "require('./sub/x.js');\n"),
        ("/app/sub/package.json", r#"{"type": "module"}"#),
        ("/app/sub/x.js", "export const x = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.files.contains(&PathBuf::from("/app/sub/x.js")));
}

#[test]
fn typescript_is_stripped_and_format_checked() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "module"}"#),
        (
            "/app/main.ts",
            "import { helper } from './helper.ts';\nconst value: number = helper(1);\nconsole.log(value);\n",
        ),
        (
            "/app/helper.ts",
            "export function helper(value: number): number { return value; }\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
    assert!(analysis.files.contains(&PathBuf::from("/app/helper.ts")));
    assert!(
        analysis
            .manifests
            .contains(&PathBuf::from("/app/package.json"))
    );
    assert!(analysis.formats.is_empty());

    let main = &analysis.stripped[Path::new("/app/main.ts")];
    assert!(!main.contains(": number"), "{main}");
    assert!(main.contains("helper(1)"), "{main}");
    let helper = &analysis.stripped[Path::new("/app/helper.ts")];
    assert!(!helper.contains(": number"), "{helper}");
    assert!(helper.contains("return value;"), "{helper}");
}

#[test]
fn typescript_in_node_modules_is_rejected() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.ts",
            "import { value } from 'dep';\nconsole.log(value);\n",
        ),
        (
            "/app/node_modules/dep/package.json",
            r#"{"name": "dep", "type": "module", "exports": "./index.ts"}"#,
        ),
        (
            "/app/node_modules/dep/index.ts",
            "export const value: number = 1;\n",
        ),
    ]);
    match analyze(Path::new("/app/main.ts"), &fs) {
        Err(Error::Unsupported { path, message }) => {
            assert_eq!(path, PathBuf::from("/app/node_modules/dep/index.ts"));
            assert!(
                message.contains("ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING"),
                "{message}"
            );
        }
        other => panic!("expected an unsupported TypeScript error, got {other:?}"),
    }
}

#[test]
fn typescript_type_only_imports_are_erased_before_analysis() {
    let fs = MemoryFs::new(&[(
        "/app/main.ts",
        "import type { Missing } from './missing.ts';\nconst value: Missing = 1 as Missing;\nconsole.log(value);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
    assert_eq!(analysis.files, vec![PathBuf::from("/app/main.ts")]);
    assert!(analysis.formats.is_empty());
    assert_eq!(analysis.warnings, Vec::new());
}

#[test]
fn typescript_transform_only_syntax_is_rejected() {
    for (source, expected) in [
        (
            "enum Mode { A }\nconsole.log(Mode.A);\n",
            "TypeScript enum is not supported in strip-only mode",
        ),
        (
            "namespace Foo { export const x = 1; }\nconsole.log(Foo.x);\n",
            "TypeScript namespace declaration is not supported in strip-only mode",
        ),
        (
            "class C { constructor(public x: number) {} }\nconsole.log(new C(1));\n",
            "TypeScript parameter property is not supported in strip-only mode",
        ),
        (
            "import helper = require('./helper');\nconsole.log(helper);\n",
            "TypeScript import equals declaration is not supported in strip-only mode",
        ),
        (
            "export = 42;\n",
            "TypeScript export assignment is not supported in strip-only mode",
        ),
        (
            "const value: unknown = 1;\nconst n = <number>value;\nconsole.log(n);\n",
            "angle-bracket syntax",
        ),
    ] {
        let fs = MemoryFs::new(&[("/app/main.ts", source)]);
        match analyze(Path::new("/app/main.ts"), &fs) {
            Err(Error::Unsupported { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/main.ts"));
                assert!(message.contains(expected), "{source}: {message}");
                assert!(
                    message.starts_with("1:") || message.starts_with("2:"),
                    "{source}: {message}"
                );
                assert!(
                    message.contains("Node.js strip-only TypeScript"),
                    "{source}: {message}"
                );
                assert!(
                    message.contains("`tsc`, `esbuild`, or `tsdown`"),
                    "{source}: {message}"
                );
                assert!(
                    message.contains("emitted JavaScript entry"),
                    "{source}: {message}"
                );
                assert!(!message.contains(".."), "{source}: {message}");
            }
            other => panic!("{source}: expected an unsupported TypeScript error, got {other:?}"),
        }
    }
}

#[test]
fn tsx_and_jsx_are_rejected_with_prebuild_hints() {
    for (entry, expected) in [
        ("/app/main.tsx", "TypeScript JSX (.tsx) is not supported"),
        ("/app/main.jsx", "JSX (.jsx) is not supported directly"),
    ] {
        let fs = MemoryFs::new(&[(entry, "console.log(<div />);\n")]);
        match analyze(Path::new(entry), &fs) {
            Err(Error::Unsupported { path, message }) => {
                assert_eq!(path, PathBuf::from(entry));
                assert!(message.contains(expected), "{entry}: {message}");
                assert!(
                    message.contains("`tsc`, `esbuild`, or `tsdown`"),
                    "{entry}: {message}"
                );
                assert!(
                    message.contains("emitted JavaScript entry"),
                    "{entry}: {message}"
                );
            }
            other => panic!("{entry}: expected an unsupported JSX error, got {other:?}"),
        }
    }

    let imported_jsx = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "module"}"#),
        ("/app/main.js", "import './App.jsx';\n"),
        ("/app/App.jsx", "export const App = () => <div />;\n"),
    ]);
    match analyze(Path::new("/app/main.js"), &imported_jsx) {
        Err(Error::Unsupported { path, message }) => {
            assert_eq!(path, PathBuf::from("/app/App.jsx"));
            assert!(
                message.contains("JSX (.jsx) is not supported directly"),
                "{message}"
            );
            assert!(
                message.contains("`tsc`, `esbuild`, or `tsdown`"),
                "{message}"
            );
        }
        other => panic!("expected an unsupported JSX error for imported .jsx, got {other:?}"),
    }

    let missing_jsx = MemoryFs::new(&[]);
    match analyze(Path::new("/app/missing.jsx"), &missing_jsx) {
        Err(Error::Read { path, .. }) => {
            assert_eq!(path, PathBuf::from("/app/missing.jsx"));
        }
        other => panic!("expected a read error for missing .jsx, got {other:?}"),
    }
}

#[test]
fn mts_and_cts_fix_their_format() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "commonjs"}"#),
        ("/app/main.mts", "export const value: number = 1;\n"),
        (
            "/app/main.cts",
            "const value: number = require('./other.cjs');\nmodule.exports = value;\n",
        ),
        ("/app/other.cjs", "module.exports = 1;\n"),
    ]);
    let esm = analyze(Path::new("/app/main.mts"), &fs).unwrap();
    assert!(esm.formats.is_empty());
    let commonjs = analyze(Path::new("/app/main.cts"), &fs).unwrap();
    assert!(commonjs.formats.is_empty());
    assert!(commonjs.stripped.contains_key(Path::new("/app/main.cts")));
}

#[test]
fn reports_format_mismatches_with_actionable_diagnostics() {
    for (manifest, entry, source, required, forbidden) in [
        (
            r#"{"type": "commonjs"}"#,
            "/app/main.ts",
            "import 'node:fs';\n",
            &["rename it to .mts"][..],
            &[".mjs"][..],
        ),
        (
            r#"{"name": "esm-bundle", "type": "commonjs"}"#,
            "/app/main.js",
            "import { readFileSync } from 'node:fs';\nconsole.log(readFileSync);\n",
            &[
                "loaded as CommonJS",
                "rename it to .mjs",
                "\"type\": \"module\"",
                "The analyzer does not run loader hooks",
            ][..],
            &[][..],
        ),
        (
            r#"{"type": "module"}"#,
            "/app/main.js",
            "return;\n",
            &[
                "loaded as an ES module",
                "remove \"type\": \"module\"",
                "The analyzer does not run loader hooks",
            ][..],
            &[][..],
        ),
        (
            r#"{"type":"commonjs"}"#,
            "/app/main.js",
            "export const answer = 42;\n",
            &[][..],
            &[][..],
        ),
    ] {
        let fs = MemoryFs::new(&[("/app/package.json", manifest), (entry, source)]);
        match analyze(Path::new(entry), &fs) {
            Err(Error::Format { path, message }) => {
                assert_eq!(path, PathBuf::from(entry));
                for expected in required {
                    assert!(
                        message.contains(expected),
                        "{entry}: missing {expected:?} in {message}"
                    );
                }
                for unexpected in forbidden {
                    assert!(
                        !message.contains(unexpected),
                        "{entry}: unexpected {unexpected:?} in {message}"
                    );
                }
            }
            other => panic!("{entry}: expected a format error, got {other:?}"),
        }
    }
}

#[test]
fn a_cjs_file_keeps_the_parser_message_for_module_syntax() {
    let fs = MemoryFs::new(&[("/app/main.cjs", "import 'node:fs';\n")]);
    match analyze(Path::new("/app/main.cjs"), &fs) {
        Err(Error::Parse { path, message }) => {
            assert_eq!(path, PathBuf::from("/app/main.cjs"));
            assert!(message.contains("import"), "{message}");
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
}

#[test]
fn detects_esm_syntax_in_a_typeless_js_file_without_warnings() {
    let fs = MemoryFs::new(&[("/app/main.js", "export const answer = 42;\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.formats.get(Path::new("/app/main.js")),
        Some(&Format::Esm)
    );
    assert_eq!(analysis.warnings, Vec::new());
}

#[test]
fn detects_esm_syntax_in_typeless_typescript_project_without_warnings() {
    for manifest in [None, Some(r#"{"name": "ts-cli"}"#)] {
        let mut files = vec![
            (
                "/app/main.ts",
                "import { add } from './helper.ts';\nconsole.log(add(1, 2));\n",
            ),
            (
                "/app/helper.ts",
                "export function add(a: number, b: number): number { return a + b; }\n",
            ),
        ];
        if let Some(manifest) = manifest {
            files.push(("/app/package.json", manifest));
        }
        let fs = MemoryFs::new(&files);
        let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
        assert_eq!(
            analysis.warnings,
            Vec::new(),
            "manifest={manifest:?}: unexpected warnings"
        );
        assert_eq!(
            analysis.formats.get(Path::new("/app/main.ts")),
            Some(&Format::Esm)
        );
        assert_eq!(
            analysis.formats.get(Path::new("/app/helper.ts")),
            Some(&Format::Esm)
        );
        assert!(analysis.stripped.contains_key(Path::new("/app/main.ts")));
        let helper = &analysis.stripped[Path::new("/app/helper.ts")];
        assert!(!helper.contains(": number"), "{helper}");
    }
}

fn assert_resolve_hint(
    entry: &str,
    files: &[(&str, &str)],
    expected_specifier: &str,
    expected_parts: &[&str],
) {
    let fs = MemoryFs::new(files);
    match analyze(Path::new(entry), &fs) {
        Err(Error::Resolve {
            specifier,
            from,
            message,
        }) => {
            assert_eq!(specifier, expected_specifier);
            assert_eq!(from, PathBuf::from(entry));
            let normalized = message.replace('\\', "/");
            for part in expected_parts {
                assert!(
                    normalized.contains(part),
                    "{entry} ({expected_specifier}): missing {part:?} in {message}"
                );
            }
        }
        other => panic!("{entry}: expected resolve error, got {other:?}"),
    }
}

#[test]
fn typescript_nodenext_js_specifier_reports_actionable_hint() {
    assert_resolve_hint(
        "/app/main.ts",
        &[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/main.ts",
                "import { add } from './helper.js';\nconsole.log(add(1, 2));\n",
            ),
            (
                "/app/helper.ts",
                "export function add(a: number, b: number): number { return a + b; }\n",
            ),
        ],
        "./helper.js",
        &[
            "/app/helper.ts",
            "requires the on-disk `.ts` extension",
            "import './helper.ts'",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
    assert_resolve_hint(
        "/app/main.mts",
        &[
            (
                "/app/main.mts",
                "import { add } from './helper.mjs';\nconsole.log(add);\n",
            ),
            ("/app/helper.mts", "export const add = (a: number) => a;\n"),
        ],
        "./helper.mjs",
        &[
            "/app/helper.mts",
            "requires the on-disk `.mts` extension",
            "import './helper.mts'",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
    assert_resolve_hint(
        "/app/main.cts",
        &[
            (
                "/app/main.cts",
                "const h = require('./helper.cjs');\nconsole.log(h);\n",
            ),
            ("/app/helper.cts", "exports.value = 1 as number;\n"),
        ],
        "./helper.cjs",
        &[
            "/app/helper.cts",
            "requires the on-disk `.cts` extension",
            "require('./helper.cts')",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
    assert_resolve_hint(
        "/app/src/main.ts",
        &[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/src/main.ts",
                "import { add } from '../lib/helper.js';\nconsole.log(add);\n",
            ),
            (
                "/app/lib/helper.ts",
                "export const add = (a: number) => a;\n",
            ),
        ],
        "../lib/helper.js",
        &[
            "/app/lib/helper.ts",
            "import '../lib/helper.ts'",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
}

#[test]
fn typescript_extensionless_file_import_reports_actionable_hint() {
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper';\nconsole.log(add);\n",
            ),
            ("/app/helper.ts", "export const add = (a: number) => a;\n"),
        ],
        "./helper",
        &[
            "/app/helper.ts",
            "does not resolve extensionless imports",
            "`.ts` extension",
            "import './helper.ts'",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper';\nconsole.log(add);\n",
            ),
            ("/app/helper.mts", "export const add = (a: number) => a;\n"),
        ],
        "./helper",
        &[
            "/app/helper.mts",
            "`.mts` extension",
            "import './helper.mts'",
        ],
    );
    assert_resolve_hint(
        "/app/main.cts",
        &[
            (
                "/app/main.cts",
                "const h = require('./helper');\nconsole.log(h);\n",
            ),
            ("/app/helper.cts", "exports.value = 1 as number;\n"),
        ],
        "./helper",
        &[
            "/app/helper.cts",
            "`.cts` extension",
            "require('./helper.cts')",
        ],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { schema } from './config.schema';\nconsole.log(schema);\n",
            ),
            (
                "/app/config.schema.ts",
                "export const schema: string = 'v1';\n",
            ),
        ],
        "./config.schema",
        &["/app/config.schema.ts", "import './config.schema.ts'"],
    );
}

#[test]
fn typescript_extensionless_directory_import_reports_actionable_hint() {
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper';\nconsole.log(add);\n",
            ),
            (
                "/app/helper/index.ts",
                "export const add = (a: number) => a;\n",
            ),
        ],
        "./helper",
        &[
            "/app/helper/index.ts",
            "import './helper/index.ts'",
            "`tsc`, `esbuild`, or `tsdown`",
        ],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper/';\nconsole.log(add);\n",
            ),
            (
                "/app/helper/index.ts",
                "export const add = (a: number) => a;\n",
            ),
        ],
        "./helper/",
        &["/app/helper/index.ts", "import './helper/index.ts'"],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { root } from '.';\nconsole.log(root);\n",
            ),
            ("/app/index.ts", "export const root: number = 1;\n"),
        ],
        ".",
        &["/app/index.ts", "import './index.ts'"],
    );
    assert_resolve_hint(
        "/app/sub/main.ts",
        &[
            (
                "/app/sub/main.ts",
                "import { root } from '..';\nconsole.log(root);\n",
            ),
            ("/app/index.ts", "export const root: number = 1;\n"),
        ],
        "..",
        &["/app/index.ts", "import '../index.ts'"],
    );
    assert_resolve_hint(
        "/app/sub/main.ts",
        &[
            (
                "/app/sub/main.ts",
                "import { root } from '../';\nconsole.log(root);\n",
            ),
            ("/app/index.ts", "export const root: number = 1;\n"),
        ],
        "../",
        &["/app/index.ts", "import '../index.ts'"],
    );
}

#[test]
fn typescript_relative_import_hints_preserve_esm_query_hash_and_normalize_backslashes() {
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper.js?v=1';\nconsole.log(add);\n",
            ),
            ("/app/helper.ts", "export const add = (a: number) => a;\n"),
        ],
        "./helper.js?v=1",
        &["/app/helper.ts", "import './helper.ts?v=1'"],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper.js#frag';\nconsole.log(add);\n",
            ),
            ("/app/helper.ts", "export const add = (a: number) => a;\n"),
        ],
        "./helper.js#frag",
        &["/app/helper.ts", "import './helper.ts#frag'"],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper?v=1';\nconsole.log(add);\n",
            ),
            ("/app/helper.ts", "export const add = (a: number) => a;\n"),
        ],
        "./helper?v=1",
        &["/app/helper.ts", "import './helper.ts?v=1'"],
    );
    assert_resolve_hint(
        "/app/main.ts",
        &[
            (
                "/app/main.ts",
                "import { add } from './helper/#hash';\nconsole.log(add);\n",
            ),
            (
                "/app/helper/index.ts",
                "export const add = (a: number) => a;\n",
            ),
        ],
        "./helper/#hash",
        &["/app/helper/index.ts", "import './helper/index.ts#hash'"],
    );
    for (files, expected_specifier, expected_path, expected_snippet) in [
        (
            &[
                (
                    "/app/main.cts",
                    "const h = require('.\\\\sub\\\\helper.cjs');\nconsole.log(h);\n",
                ),
                ("/app/sub/helper.cts", "exports.value = 1 as number;\n"),
            ][..],
            ".\\sub\\helper.cjs",
            "/app/sub/helper.cts",
            "require('./sub/helper.cts')",
        ),
        (
            &[
                (
                    "/app/main.cts",
                    "const h = require('.\\\\helper');\nconsole.log(h);\n",
                ),
                ("/app/helper/index.ts", "export const value: number = 1;\n"),
            ][..],
            ".\\helper",
            "/app/helper/index.ts",
            "require('./helper/index.ts')",
        ),
    ] {
        let fs = MemoryFs::new(files);
        match analyze(Path::new("/app/main.cts"), &fs) {
            Err(Error::Resolve {
                specifier,
                from,
                message,
            }) => {
                assert_eq!(specifier, expected_specifier);
                assert_eq!(from, PathBuf::from("/app/main.cts"));
                assert!(
                    message.replace('\\', "/").contains(expected_path),
                    "missing {expected_path:?} in {message}"
                );
                // Assert directly on the raw message so backslash normalization is verified.
                assert!(
                    message.contains(expected_snippet),
                    "missing normalized snippet {expected_snippet:?} in {message}"
                );
            }
            other => panic!("expected resolve error, got {other:?}"),
        }
    }
}

#[test]
fn typescript_relative_import_hints_skip_non_matching_cases() {
    for (entry, files) in [
        (
            "/app/main.ts",
            &[("/app/main.ts", "import './missing.js';\n")][..],
        ),
        (
            "/app/main.ts",
            &[("/app/main.ts", "import './missing';\n")][..],
        ),
        (
            "/app/main.js",
            &[
                ("/app/package.json", r#"{"type": "module"}"#),
                ("/app/main.js", "import './helper.js';\n"),
                ("/app/helper.ts", "export const x: number = 1;\n"),
            ][..],
        ),
        (
            "/app/main.ts",
            &[
                ("/app/main.ts", "import './types.d.js';\n"),
                ("/app/types.d.ts", "export type T = number;\n"),
            ][..],
        ),
        (
            "/app/main.ts",
            &[
                ("/app/main.ts", "import './types.d';\n"),
                ("/app/types.d.ts", "export type T = number;\n"),
            ][..],
        ),
        (
            "/app/main.cts",
            &[
                (
                    "/app/main.cts",
                    "const h = require('./helper?v=1');\nconsole.log(h);\n",
                ),
                ("/app/helper.ts", "export const x: number = 1;\n"),
            ][..],
        ),
    ] {
        let fs = MemoryFs::new(files);
        match analyze(Path::new(entry), &fs) {
            Err(Error::Resolve { message, .. }) => {
                assert_eq!(message, "module not found", "{entry}: {message}");
            }
            other => panic!("{entry}: expected plain resolve error, got {other:?}"),
        }
    }
}
