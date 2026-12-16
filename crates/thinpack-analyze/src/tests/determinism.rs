use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use thinpack_resolve::Format;

use crate::{Analysis, Error, analyze, analyze_with};

use super::{MemoryFs, capabilities};

fn add_fixture_file(
    files: &mut Vec<(String, String)>,
    path: impl Into<String>,
    source: impl Into<String>,
) {
    files.push((path.into(), source.into()));
}

fn add_tree_wave_files(files: &mut Vec<(String, String)>) {
    for index in 0..31 {
        let mut source = format!(
            "export const declaration = 'types-{index:02}.d.ts';\nexport const value = {index};\n"
        );
        for child in [index * 2 + 1, index * 2 + 2] {
            if child < 31 {
                writeln!(
                    source,
                    "export {{ value as child_{child} }} from './w{child:02}.mjs';"
                )
                .expect("writing to a String cannot fail");
            }
        }
        add_fixture_file(files, format!("/app/tree/w{index:02}.mjs"), source);
        add_fixture_file(
            files,
            format!("/app/tree/types-{index:02}.d.ts"),
            format!("export interface Tree{index} {{}}\n"),
        );
    }
}

fn add_multi_tier_files(files: &mut Vec<(String, String)>) {
    for (path, source) in [
        (
            "/app/tier1/entry.mjs",
            "import './direct.cjs';\nimport './globals.cjs';\nimport './shadow.cjs';\nawait import('./dynamic.cjs');\nexport const tier = 1;\n",
        ),
        (
            "/app/tier1/direct.cjs",
            "const path = require('node:path');\nprocess.getBuiltinModule('node:os');\nrequire('./direct-leaf.cjs');\nmodule.exports = path.sep;\n",
        ),
        (
            "/app/tier1/direct-leaf.cjs",
            "require('node:events');\nmodule.exports = 1;\n",
        ),
        (
            "/app/tier1/globals.cjs",
            "Buffer.from('x');\ncrypto.randomUUID();\nmodule.exports = 1;\n",
        ),
        (
            "/app/tier1/shadow.cjs",
            "function local(require, crypto) { return [require('./must-not-follow.cjs'), crypto.randomBytes(1)]; }\nlocal(() => {}, {});\nmodule.exports = 1;\n",
        ),
        (
            "/app/tier1/dynamic.cjs",
            "module.exports = import('./dynamic-leaf.cjs');\n",
        ),
        ("/app/tier1/dynamic-leaf.cjs", "module.exports = 1;\n"),
        (
            "/app/tier2/alias.cjs",
            "const r = require;\nr('./alias-target.cjs');\nmodule.exports = 1;\n",
        ),
        ("/app/tier2/alias-target.cjs", "module.exports = 1;\n"),
        (
            "/app/tier2/read-assets.cjs",
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst cfg = require('./config.cjs');\nfs.readFileSync(path.join(__dirname, cfg.REL), 'utf8');\nmodule.exports = 1;\n",
        ),
        (
            "/app/tier2/config.cjs",
            "module.exports = { REL: 'assets/from-constants.txt' };\n",
        ),
        (
            "/app/tier2/assets/from-constants.txt",
            "asset through a cross-file constant\n",
        ),
        (
            "/app/tier2/cycle-a.cjs",
            "module.exports = require('./cycle-b.cjs');\n",
        ),
        (
            "/app/tier2/cycle-b.cjs",
            "module.exports = require('./cycle-a.cjs');\n",
        ),
        (
            "/app/tier2/worker-launcher.cjs",
            "const path = require('node:path');\nconst workerThreads = require('node:worker_threads');\nnew workerThreads.Worker(path.join(__dirname, 'worker.js'));\nmodule.exports = 1;\n",
        ),
        (
            "/app/tier2/worker.js",
            "import './worker-helper.mjs';\nexport const worker = true;\n",
        ),
        ("/app/tier2/worker-helper.mjs", "export const helper = 1;\n"),
        (
            "/app/tier2/types.ts",
            "import { helper } from './typed.mts';\nexport const typed: number = helper;\n",
        ),
        ("/app/tier2/typed.mts", "export const helper: number = 7;\n"),
        ("/app/loose/package.json", "{}\n"),
        ("/app/loose/entry.js", "export const detected = true;\n"),
        (
            "/app/optional/promoter.cjs",
            "module.exports = require('./target.cjs');\n",
        ),
        (
            "/app/optional/target.cjs",
            "module.exports = require('./nested.cjs');\n",
        ),
        ("/app/optional/nested.cjs", "module.exports = 1;\n"),
        (
            "/app/optional/warning.cjs",
            "module.exports = require('./warning-nested.cjs');\n",
        ),
        (
            "/app/optional/warning-nested.cjs",
            "try { require('optional-warning-package'); } catch {}\nmodule.exports = 1;\n",
        ),
    ] {
        add_fixture_file(files, path, source);
    }
}

fn multi_wave_fixture() -> MemoryFs {
    let mut files = Vec::new();
    add_fixture_file(&mut files, "/app/package.json", r#"{"type":"module"}"#);
    add_fixture_file(
        &mut files,
        "/app/main.mjs",
        "import './tree/w00.mjs';\n\
         import './tier1/entry.mjs';\n\
         import './tier2/alias.cjs';\n\
         import './tier2/read-assets.cjs';\n\
         import './tier2/cycle-a.cjs';\n\
         import './tier2/worker-launcher.cjs';\n\
         import './tier2/types.ts';\n\
         import './loose/entry.js';\n\
         import './optional/promoter.cjs';\n\
         try { await import('./optional/target.cjs'); } catch {}\n\
         try { await import('./optional/warning.cjs'); } catch {}\n\
         export const declaration = 'main.d.ts';\n",
    );
    add_fixture_file(&mut files, "/app/main.d.ts", "export interface Main {}\n");
    add_tree_wave_files(&mut files);
    add_multi_tier_files(&mut files);

    let references: Vec<_> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    MemoryFs::new(&references)
}

fn assert_same_analysis(expected: &Analysis, actual: &Analysis) {
    assert_eq!(actual.files, expected.files, "files changed");
    assert_eq!(actual.required, expected.required, "required changed");
    assert_eq!(actual.manifests, expected.manifests, "manifests changed");
    assert_eq!(actual.builtins, expected.builtins, "builtins changed");
    assert_eq!(actual.formats, expected.formats, "formats changed");
    assert_eq!(actual.data_files, expected.data_files, "data_files changed");
    assert_eq!(
        actual.static_dirs, expected.static_dirs,
        "static_dirs changed"
    );
    assert_eq!(actual.stripped, expected.stripped, "stripped changed");
    assert_eq!(actual.contents, expected.contents, "contents changed");
    assert_eq!(actual.warnings, expected.warnings, "warnings changed");
}

#[test]
fn parallel_multi_wave_analysis_is_deterministic() {
    let fs = multi_wave_fixture();
    let entry = Path::new("/app/main.mjs");
    let allow_missing = BTreeSet::new();
    let expected = analyze_with(entry, &fs, &allow_missing, &[]).unwrap();

    assert!(
        expected.files.len() >= 40,
        "only {} modules were analyzed",
        expected.files.len()
    );
    for index in 0..31 {
        assert!(
            expected
                .files
                .contains(&PathBuf::from(format!("/app/tree/w{index:02}.mjs")))
        );
        assert!(
            expected
                .data_files
                .contains(&PathBuf::from(format!("/app/tree/types-{index:02}.d.ts")))
        );
    }
    for path in [
        "/app/tier1/direct.cjs",
        "/app/tier1/direct-leaf.cjs",
        "/app/tier1/globals.cjs",
        "/app/tier1/shadow.cjs",
        "/app/tier1/dynamic.cjs",
        "/app/tier1/dynamic-leaf.cjs",
        "/app/tier2/alias-target.cjs",
        "/app/tier2/cycle-a.cjs",
        "/app/tier2/cycle-b.cjs",
        "/app/tier2/worker.js",
        "/app/tier2/worker-helper.mjs",
        "/app/tier2/types.ts",
        "/app/tier2/typed.mts",
        "/app/optional/target.cjs",
        "/app/optional/nested.cjs",
    ] {
        assert!(
            expected.files.contains(&PathBuf::from(path)),
            "missing {path}"
        );
        assert!(
            expected.required.contains(&PathBuf::from(path)),
            "not required: {path}"
        );
    }
    assert!(
        !expected
            .files
            .contains(&PathBuf::from("/app/tier1/must-not-follow.cjs"))
    );
    assert!(
        !expected
            .required
            .contains(&PathBuf::from("/app/optional/warning.cjs"))
    );
    assert!(
        !expected
            .required
            .contains(&PathBuf::from("/app/optional/warning-nested.cjs"))
    );
    assert!(expected.data_files.contains(Path::new("/app/main.d.ts")));
    assert!(
        expected
            .data_files
            .contains(Path::new("/app/tier2/assets/from-constants.txt"))
    );
    assert!(
        expected
            .stripped
            .contains_key(Path::new("/app/tier2/types.ts"))
    );
    assert!(
        expected
            .stripped
            .contains_key(Path::new("/app/tier2/typed.mts"))
    );
    assert_eq!(
        expected.formats.get(Path::new("/app/loose/entry.js")),
        Some(&Format::Esm)
    );
    assert!(expected.builtins.contains_key("path"));
    assert!(expected.builtins.contains_key("os"));
    assert!(expected.builtins.contains_key("events"));
    assert!(expected.builtins.contains_key("crypto"));
    assert!(expected.builtins.contains_key("worker_threads"));
    assert!(expected.builtins.contains_key("fs"));
    assert!(capabilities(&expected).iter().any(|name| name == "buffer"));
    assert!(expected.builtins["crypto"].contains(Path::new("/app/tier1/globals.cjs")));
    assert!(!expected.builtins["crypto"].contains(Path::new("/app/tier1/shadow.cjs")));
    assert!(!expected.builtins["fs"].contains(Path::new("/app/tier1/shadow.cjs")));
    assert!(expected.warnings.iter().any(|warning| {
        !warning.strict && warning.message.contains("optional-warning-package")
    }));

    for _ in 1..5 {
        let actual = analyze_with(entry, &fs, &allow_missing, &[]).unwrap();
        assert_same_analysis(&expected, &actual);
    }
}

fn promotion_fixture(promote: bool) -> MemoryFs {
    let mut files = [
        ("/app/main.cjs".to_owned(), String::new()),
        (
            "/app/valid/a.cjs".to_owned(),
            "module.exports = 1;\n".to_owned(),
        ),
        (
            "/app/valid/b.cjs".to_owned(),
            "module.exports = 2;\n".to_owned(),
        ),
        (
            "/app/valid/c.cjs".to_owned(),
            "module.exports = 3;\n".to_owned(),
        ),
        (
            "/app/optional/target.cjs".to_owned(),
            "require('a-promoted-missing-dependency');\nrequire('z-promoted-missing-dependency');\n"
                .to_owned(),
        ),
        (
            "/app/optional/promoter.cjs".to_owned(),
            "module.exports = require('./target.cjs');\n".to_owned(),
        ),
        (
            "/app/optional/warning.cjs".to_owned(),
            "module.exports = require('./warning-leaf.cjs');\n".to_owned(),
        ),
        (
            "/app/optional/warning-leaf.cjs".to_owned(),
            "try { require('optional-subtree-warning'); } catch {}\nmodule.exports = 1;\n"
                .to_owned(),
        ),
    ];
    let promotion_edge = if promote {
        "require('./optional/promoter.cjs');\n"
    } else {
        ""
    };
    files[0].1 = format!(
        "require('./valid/a.cjs');\nrequire('./valid/b.cjs');\nrequire('./valid/c.cjs');\ntry {{ require('./optional/target.cjs'); }} catch {{}}\ntry {{ require('./optional/warning.cjs'); }} catch {{}}\n{promotion_edge}"
    );
    let references: Vec<_> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    MemoryFs::new(&references)
}

#[test]
fn optional_subtree_warnings_and_promoted_errors_are_deterministic() {
    let optional_only = promotion_fixture(false);
    let optional_analysis = analyze(Path::new("/app/main.cjs"), &optional_only).unwrap();
    assert!(
        !optional_analysis
            .required
            .contains(Path::new("/app/optional/target.cjs"))
    );
    assert!(optional_analysis.warnings.iter().any(|warning| {
        !warning.strict && warning.message.contains("a-promoted-missing-dependency")
    }));
    assert!(optional_analysis.warnings.iter().any(|warning| {
        !warning.strict && warning.message.contains("optional-subtree-warning")
    }));
    for path in ["/app/valid/a.cjs", "/app/valid/b.cjs", "/app/valid/c.cjs"] {
        assert!(
            optional_analysis.required.contains(Path::new(path)),
            "{path}"
        );
    }

    let promoted = promotion_fixture(true);
    let mut first_error = None;
    for _ in 0..5 {
        let error = analyze(Path::new("/app/main.cjs"), &promoted).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Resolve { specifier, from, .. }
                    if specifier == "a-promoted-missing-dependency"
                        && from == Path::new("/app/optional/target.cjs")
            ),
            "unexpected error: {error}"
        );
        let message = error.to_string();
        if let Some(expected) = &first_error {
            assert_eq!(message, *expected, "error reporting changed between runs");
        } else {
            first_error = Some(message);
        }
    }
}

fn same_frontier_error_fixture(has_missing_target: bool) -> MemoryFs {
    let error_source = if has_missing_target {
        "require('./missing-required-target.cjs');\n"
    } else {
        "module.exports = 0;\n"
    };
    MemoryFs::new(&[
        (
            "/app/main.cjs",
            "require('./modules/a-error.cjs');\n\
             require('./modules/b-valid.cjs');\n\
             require('./modules/c-valid.cjs');\n\
             require('./modules/d-valid.cjs');\n\
             try { require('./optional/index.cjs'); } catch {}\n",
        ),
        ("/app/modules/a-error.cjs", error_source),
        ("/app/modules/b-valid.cjs", "module.exports = 1;\n"),
        ("/app/modules/c-valid.cjs", "module.exports = 2;\n"),
        ("/app/modules/d-valid.cjs", "module.exports = 3;\n"),
        (
            "/app/optional/index.cjs",
            "module.exports = require('./leaf.cjs');\n",
        ),
        (
            "/app/optional/leaf.cjs",
            "try { require('optional-frontier-warning'); } catch {}\nmodule.exports = 1;\n",
        ),
    ])
}

#[test]
fn parallel_frontier_error_is_stable_with_valid_siblings_and_optional_warning() {
    let entry = Path::new("/app/main.cjs");
    let warning_graph = same_frontier_error_fixture(false);
    let warning_analysis = analyze(entry, &warning_graph).unwrap();
    for path in [
        "/app/modules/a-error.cjs",
        "/app/modules/b-valid.cjs",
        "/app/modules/c-valid.cjs",
        "/app/modules/d-valid.cjs",
    ] {
        assert!(
            warning_analysis.files.contains(&PathBuf::from(path)),
            "{path}"
        );
    }
    assert!(warning_analysis.warnings.iter().any(|warning| {
        !warning.strict && warning.message.contains("optional-frontier-warning")
    }));

    // These required children are all queued by the entry before the analyzer
    // prepares the next frontier, so the failing module shares its batch with
    // three valid modules. The optional warning remains in a later subtree.
    let error_graph = same_frontier_error_fixture(true);
    let mut first_error = None;
    for _ in 0..5 {
        let error = analyze(entry, &error_graph).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Resolve { specifier, from, .. }
                    if specifier == "./missing-required-target.cjs"
                        && from == Path::new("/app/modules/a-error.cjs")
            ),
            "unexpected error: {error}"
        );
        let message = error.to_string();
        if let Some(expected) = &first_error {
            assert_eq!(message, *expected, "error reporting changed between runs");
        } else {
            first_error = Some(message);
        }
    }
}
