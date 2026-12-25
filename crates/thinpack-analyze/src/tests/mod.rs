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
    let fs = MemoryFs::new(&[("/app/main.ts", "enum Mode { A }\nconsole.log(Mode.A);\n")]);
    match analyze(Path::new("/app/main.ts"), &fs) {
        Err(Error::Unsupported { path, message }) => {
            assert_eq!(path, PathBuf::from("/app/main.ts"));
            assert!(
                message.contains("TypeScript enum is not supported in strip-only mode"),
                "{message}"
            );
            assert!(message.starts_with("1:"), "{message}");
        }
        other => panic!("expected an unsupported TypeScript error, got {other:?}"),
    }
}

#[test]
fn tsx_is_rejected() {
    let fs = MemoryFs::new(&[("/app/main.tsx", "console.log(<div />);\n")]);
    match analyze(Path::new("/app/main.tsx"), &fs) {
        Err(Error::Unsupported { path, message }) => {
            assert_eq!(path, PathBuf::from("/app/main.tsx"));
            assert!(
                message.contains("TypeScript JSX (.tsx) is not supported"),
                "{message}"
            );
        }
        other => panic!("expected an unsupported TypeScript error, got {other:?}"),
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
fn detects_esm_syntax_in_a_typeless_js_file() {
    let fs = MemoryFs::new(&[("/app/main.js", "export const answer = 42;\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(
        analysis.formats.get(Path::new("/app/main.js")),
        Some(&Format::Esm)
    );
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("without \"type\"")),
        "{:?}",
        analysis.warnings
    );
}
