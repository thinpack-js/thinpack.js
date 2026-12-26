use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{Analysis, AnalyzeOptions, Error, WarningHint, analyze, analyze_with};

use super::{MemoryFs, analyze_roots, analyze_target_with_dirs, analyze_with_dirs, capabilities};

#[test]
fn missing_optional_dependency_only_warns() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('optional-dep'); } catch {}\nrequire('./lib.js');\n",
        ),
        ("/app/lib.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("optional-dep"))
    );
    assert_eq!(analysis.files.len(), 2);

    let required = MemoryFs::new(&[("/app/main.js", "require('required-dep');\n")]);
    let error = analyze(Path::new("/app/main.js"), &required).unwrap_err();
    assert_eq!(error.missing_package(), Some("required-dep"));
    let text = error.to_string();
    assert!(
        text.replace('\\', "/")
            .contains("cannot resolve `required-dep` from /app/main.js:"),
        "{text}"
    );
    assert!(!text.contains("--"), "{text}");

    let scoped = MemoryFs::new(&[("/app/main.js", "require('@scope/missing/subpath');\n")]);
    let error = analyze(Path::new("/app/main.js"), &scoped).unwrap_err();
    assert_eq!(error.missing_package(), Some("@scope/missing"));
    assert!(!error.to_string().contains("--"), "{error}");

    let relative = MemoryFs::new(&[("/app/main.js", "require('./missing.js');\n")]);
    let error = analyze(Path::new("/app/main.js"), &relative).unwrap_err();
    assert_eq!(error.missing_package(), None);
    let text = error.to_string();
    assert!(!text.contains("npm install"), "{text}");
    assert!(!text.contains("--"), "{text}");
}

#[test]
fn conditional_missing_dependency_only_warns() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const options = process.argv[2] ? {} : {};\nif (options.spdy) require('spdy');\nconst fallback = options.spdy ? require('spdy2') : null;\nconst chained = options.spdy && require('spdy3');\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    for specifier in ["spdy", "spdy2", "spdy3"] {
        assert!(
            analysis.warnings.iter().any(|warning| warning
                .message
                .contains(&format!("conditional dependency `{specifier}` is missing"))),
            "{specifier}: {:?}",
            analysis.warnings
        );
    }

    let required = MemoryFs::new(&[(
        "/app/main.js",
        "if (process.argv[2]) require('spdy');\nrequire('spdy');\n",
    )]);
    assert!(matches!(
        analyze(Path::new("/app/main.js"), &required),
        Err(Error::Resolve { specifier, .. }) if specifier == "spdy"
    ));
}

#[test]
fn an_optional_native_addon_is_included_without_parsing() {
    let fs = MemoryFs::new(&[
        ("/app/main.js", "try { require('./addon.node'); } catch {}"),
        ("/app/addon.node", "not UTF-8 \u{1} binary"),
        ("/app/required.js", "require('./direct.node');"),
        ("/app/direct.node", "not UTF-8 \u{1} binary"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/addon.node"))
    );
    assert!(!analysis.data_files.contains(Path::new("/app/addon.node")));

    let required = analyze(Path::new("/app/required.js"), &fs).unwrap();
    assert!(
        required
            .files
            .iter()
            .any(|path| path == Path::new("/app/direct.node"))
    );
}

#[test]
fn a_missing_dependency_under_a_guarded_import_only_warns() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "try { await import('./feature.mjs'); } catch (error) { if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error; }\n",
        ),
        ("/app/feature.mjs", "import './nested.mjs';\n"),
        (
            "/app/nested.mjs",
            "import 'optional-package-not-installed';\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    for path in ["/app/feature.mjs", "/app/nested.mjs"] {
        assert!(analysis.files.contains(&PathBuf::from(path)), "{path}");
        assert!(!analysis.required.contains(&PathBuf::from(path)), "{path}");
    }
    assert!(
        analysis.warnings.iter().any(|warning| warning
            .message
            .contains("optional dependency `optional-package-not-installed` is missing")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_required_edge_keeps_a_shared_file_required() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./optional-path'); } catch {}\nrequire('./required-path');\n",
        ),
        ("/app/optional-path.js", "require('./feature');\n"),
        ("/app/required-path.js", "require('./feature');\n"),
        (
            "/app/feature.js",
            "require('optional-package-not-installed');\n",
        ),
    ]);
    match analyze(Path::new("/app/main.js"), &fs) {
        Err(Error::Resolve { specifier, .. }) => {
            assert_eq!(specifier, "optional-package-not-installed");
        }
        other => panic!("expected a resolve error, got {other:?}"),
    }
}

#[test]
fn files_reached_only_through_optional_edges_are_optional() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./guarded'); } catch {}\nrequire('./needed');\n",
        ),
        (
            "/app/guarded/index.js",
            "module.exports = require('./nested');\n",
        ),
        ("/app/guarded/nested.js", "module.exports = 1;\n"),
        ("/app/needed.js", "module.exports = 2;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.required.contains(&PathBuf::from("/app/main.js")));
    assert!(analysis.required.contains(&PathBuf::from("/app/needed.js")));
    assert!(
        !analysis
            .required
            .contains(&PathBuf::from("/app/guarded/index.js"))
    );
    // The whole subtree keeps the optionality of the edge that reached it.
    assert!(
        !analysis
            .required
            .contains(&PathBuf::from("/app/guarded/nested.js"))
    );
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/guarded/nested.js"))
    );
}

#[test]
fn a_later_required_edge_beats_an_earlier_optional_one() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./a'); } catch {}\nrequire('./b');\n",
        ),
        ("/app/a.js", "try { require('./shared'); } catch {}\n"),
        ("/app/b.js", "require('./shared');\n"),
        ("/app/shared.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
}

#[test]
fn a_new_required_dependency_fails_before_a_prepared_sibling() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('./a.cjs'); require('./z.cjs');"),
        ("/app/z.cjs", "require('./child.cjs');"),
        ("/app/a.cjs", "const = 1;"),
        ("/app/child.cjs", "require('./missing.cjs');"),
    ]);
    assert!(matches!(
        analyze(Path::new("/app/main.cjs"), &fs),
        Err(Error::Resolve { specifier, from, .. })
            if specifier == "./missing.cjs" && from == Path::new("/app/child.cjs")
    ));
}

#[test]
fn a_require_in_a_catch_or_finally_block_is_required() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./primary'); } catch { require('./fallback'); } finally { require('./cleanup'); }\n",
        ),
        ("/app/primary.js", "module.exports = 1;\n"),
        ("/app/fallback.js", "module.exports = 2;\n"),
        ("/app/cleanup.js", "module.exports = 3;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(
        !analysis
            .required
            .contains(&PathBuf::from("/app/primary.js"))
    );
    assert!(
        analysis
            .required
            .contains(&PathBuf::from("/app/fallback.js"))
    );
    assert!(
        analysis
            .required
            .contains(&PathBuf::from("/app/cleanup.js"))
    );
}

#[test]
fn records_the_manifests_the_loader_reads() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "module"}"#),
        ("/app/main.mjs", "require('./lib');\nrequire('./helper');\n"),
        ("/app/helper.js", "module.exports = 1;\n"),
        ("/app/lib/package.json", r#"{"main": "entry.js"}"#),
        ("/app/lib/entry.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis
            .manifests
            .contains(&PathBuf::from("/app/package.json"))
    );
    assert!(
        analysis
            .manifests
            .contains(&PathBuf::from("/app/lib/package.json"))
    );
    assert_eq!(analysis.manifests.len(), 2);
    assert_eq!(
        fs.reads.lock().unwrap().get(Path::new("/app/package.json")),
        Some(&1)
    );
    assert_eq!(
        fs.reads
            .lock()
            .unwrap()
            .get(Path::new("/app/lib/package.json")),
        Some(&1)
    );
}

#[test]
fn records_a_malformed_manifest_read_by_an_optional_lookup() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", "{}"),
        ("/app/main.js", "try { require('broken'); } catch {}\n"),
        ("/app/node_modules/broken/package.json", "{invalid"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    let manifest = Path::new("/app/node_modules/broken/package.json");
    assert!(analysis.manifests.contains(manifest));
    assert_eq!(fs.reads.lock().unwrap().get(manifest), Some(&1));
}

#[test]
fn a_file_reached_both_ways_is_required() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./shared'); } catch {}\nrequire('./shared');\n",
        ),
        ("/app/shared.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
}

#[test]
fn shared_roots_are_read_once_and_promote_required_files() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", "{}"),
        (
            "/app/main.js",
            "try { require('./shared'); } catch {}\ntry { require('./guarded'); } catch {}\nrequire('./entry-only');\n",
        ),
        ("/app/entry-only.js", "require('node:events');\n"),
        (
            "/app/extra.js",
            "require('./shared');\nrequire('node:fs');\n",
        ),
        (
            "/app/shared.js",
            "require('./leaf');\nrequire('node:path');\n",
        ),
        ("/app/leaf.js", "require('node:os');\n"),
        ("/app/guarded.js", "module.exports = 1;\n"),
    ]);
    let roots = [
        PathBuf::from("/app/extra.js"),
        PathBuf::from("/app/shared.js"),
        PathBuf::from("/app/leaf.js"),
    ];

    let analysis = analyze_roots(Path::new("/app/main.js"), &roots, &fs).unwrap();
    assert_eq!(
        analysis.files,
        vec![
            PathBuf::from("/app/entry-only.js"),
            PathBuf::from("/app/extra.js"),
            PathBuf::from("/app/guarded.js"),
            PathBuf::from("/app/leaf.js"),
            PathBuf::from("/app/main.js"),
            PathBuf::from("/app/shared.js"),
        ]
    );
    assert_eq!(
        analysis.required,
        BTreeSet::from([
            PathBuf::from("/app/entry-only.js"),
            PathBuf::from("/app/extra.js"),
            PathBuf::from("/app/leaf.js"),
            PathBuf::from("/app/main.js"),
            PathBuf::from("/app/shared.js"),
        ])
    );
    assert_eq!(
        analysis.builtins,
        BTreeMap::from([
            (
                "events".to_owned(),
                BTreeSet::from([PathBuf::from("/app/entry-only.js")])
            ),
            (
                "fs".to_owned(),
                BTreeSet::from([PathBuf::from("/app/extra.js")])
            ),
            (
                "os".to_owned(),
                BTreeSet::from([PathBuf::from("/app/leaf.js")])
            ),
            (
                "path".to_owned(),
                BTreeSet::from([PathBuf::from("/app/shared.js")])
            ),
        ])
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    for root in [
        "/app/main.js",
        "/app/entry-only.js",
        "/app/extra.js",
        "/app/shared.js",
        "/app/leaf.js",
        "/app/guarded.js",
    ] {
        assert_eq!(
            fs.reads.lock().unwrap().get(Path::new(root)),
            Some(&1),
            "{root} was read more than once"
        );
    }
}

#[test]
fn warns_about_dynamic_requires() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "const name = process.argv[2];\nrequire(name);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(analysis.warnings.len(), 1);
    assert!(analysis.warnings[0].message.contains("non-literal"));
    assert_eq!(
        analysis.warnings[0].hint,
        Some(WarningHint::WithBuiltinAndInclude)
    );
    assert!(!analysis.warnings[0].message.contains("--"));
    assert!(analysis.warnings[0].strict);
    assert!(analysis.static_dirs.is_empty());
}

#[test]
fn dependency_dynamic_load_records_package_runtime_fallback() {
    for (package, main, body, expected_accept) in [
        (
            "widget",
            "index.cjs",
            "const name = process.argv[2];\nmodule.exports = () => require('./lib/' + name + '/index.cjs');\n",
            Some("lib/rule/index.cjs"),
        ),
        (
            "@scope/widget",
            "index.cjs",
            "const name = process.argv[2];\nmodule.exports = require('./lib/' + name + '/index.cjs');\n",
            None,
        ),
        (
            "widget",
            "index.cjs",
            "const path = require('node:path');\nconst name = process.argv[2];\nmodule.exports = require(path.join(__dirname, name));\n",
            None,
        ),
    ] {
        let manifest = format!(r#"{{"name":"{package}","main":"{main}"}}"#);
        let entry = format!("require('{package}');\n");
        let manifest_path = format!("/app/node_modules/{package}/package.json");
        let main_path = format!("/app/node_modules/{package}/{main}");
        let mut files = vec![
            ("/app/main.cjs", entry.as_str()),
            (manifest_path.as_str(), manifest.as_str()),
            (main_path.as_str(), body),
        ];
        let accepted_path = expected_accept.map(|rel| format!("/app/node_modules/{package}/{rel}"));
        if let Some(ref path) = accepted_path {
            files.push((path.as_str(), "module.exports = 1;\n"));
        }
        let fs = MemoryFs::new(&files);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let root = PathBuf::from(format!("/app/node_modules/{package}"));
        let filter = analysis
            .static_dirs
            .get(&root)
            .unwrap_or_else(|| panic!("{package}: missing fallback dir"));
        assert!(filter.is_runtime_package(), "{package}");
        if let Some(rel) = expected_accept {
            assert!(filter.accepts(&root.join(rel)), "{package}: {rel}");
        }
        assert!(
            analysis.warnings.iter().any(|warning| {
                warning.strict
                    && warning
                        .message
                        .contains("including the runtime files of package")
                    && warning.message.replace('\\', "/").contains(package)
            }),
            "{package}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn an_incomplete_nested_node_modules_directory_falls_back_to_the_parent_package() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","dependencies":{"@theqrl/cli":"1.11.0","eccrypto":"1.1.5"}}"#,
        ),
        ("/app/main.cjs", "require('@theqrl/cli');\n"),
        (
            "/app/node_modules/@theqrl/cli/package.json",
            r#"{"name":"@theqrl/cli","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@theqrl/cli/index.js",
            "module.exports = require('eccrypto');\n",
        ),
        (
            "/app/node_modules/@theqrl/cli/node_modules/eccrypto/build/Release/ecdh.node",
            "native shadow",
        ),
        (
            "/app/node_modules/eccrypto/package.json",
            r#"{"name":"eccrypto","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/eccrypto/index.js",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/eccrypto/index.js")),
        "{:?}",
        analysis.files
    );
    assert!(!analysis.files.contains(&PathBuf::from(
        "/app/node_modules/@theqrl/cli/node_modules/eccrypto/build/Release/ecdh.node"
    )));
}

#[test]
fn a_nested_exports_package_does_not_fall_back_to_an_ancestor_package() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('@theqrl/cli');\n"),
        (
            "/app/node_modules/@theqrl/cli/package.json",
            r#"{"name":"@theqrl/cli","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@theqrl/cli/index.js",
            "module.exports = require('eccrypto/private');\n",
        ),
        (
            "/app/node_modules/@theqrl/cli/node_modules/eccrypto/package.json",
            r#"{"name":"eccrypto","exports":{".":"./index.js"}}"#,
        ),
        (
            "/app/node_modules/@theqrl/cli/node_modules/eccrypto/index.js",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/eccrypto/package.json",
            r#"{"name":"eccrypto","main":"private.js"}"#,
        ),
        (
            "/app/node_modules/eccrypto/private.js",
            "module.exports = 2;\n",
        ),
    ]);
    match analyze(Path::new("/app/main.cjs"), &fs) {
        Err(Error::Resolve {
            specifier, message, ..
        }) => {
            assert_eq!(specifier, "eccrypto/private");
            assert!(message.contains("not exported"), "{message}");
        }
        other => panic!("expected a resolve error, got {other:?}"),
    }
}

#[test]
fn a_non_local_dependency_dynamic_load_does_not_include_package_files() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "const plugin = process.argv[2];\nmodule.exports = require(plugin);\n",
        ),
        (
            "/app/node_modules/widget/unused.cjs",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.static_dirs.is_empty());
    assert!(
        analysis.warnings.iter().any(|warning| warning.strict
            && warning.message.contains("non-literal")
            && warning.hint == Some(WarningHint::WithBuiltinAndInclude)
            && !warning
                .message
                .contains("including the runtime files of package")),
        "{:?}",
        analysis.warnings
    );
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/widget/unused.cjs"))
    );
}

#[test]
fn a_package_root_computed_load_records_package_runtime_fallback() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('@scope/tool');\n"),
        (
            "/app/node_modules/@scope/tool/package.json",
            r#"{"name":"@scope/tool","version":"1.0.0","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/@scope/tool/bin/tool.cjs",
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             const _ = { find: (items, predicate) => items.find(predicate) };\n\
             const cores = [\n\
               path.join(process.cwd(), 'plugins', '@lando', 'core'),\n\
               path.resolve(__dirname, '..'),\n\
             ];\n\
             const COREBASE = _.find(cores, core => fs.existsSync(path.join(core, 'index.js')));\n\
             const Cli = require(`${COREBASE}/lib/cli`);\n\
             const getTasks = require(`${COREBASE}/utils/get-tasks`);\n\
             const platform = require(`${COREBASE}/utils/is-wsl-interop`)() ? 'wsl' : process.platform;\n\
             const Tool = require(COREBASE);\n\
             module.exports = { Cli, getTasks, platform, Tool };\n",
        ),
        (
            "/app/node_modules/@scope/tool/index.js",
            "module.exports = 1;\n",
        ),
        (
            "/app/node_modules/@scope/tool/lib/cli.js",
            "module.exports = 2;\n",
        ),
        (
            "/app/node_modules/@scope/tool/utils/get-tasks.js",
            "module.exports = 3;\n",
        ),
        (
            "/app/node_modules/@scope/tool/utils/is-wsl-interop.js",
            "module.exports = () => false;\n",
        ),
        (
            "/app/node_modules/@scope/tool/tests/tool.test.js",
            "require('missing-test-package');\n",
        ),
    ]);
    let analysis =
        analyze_with_dirs(Path::new("/app/node_modules/@scope/tool/bin/tool.cjs"), &fs).unwrap();
    let root = PathBuf::from("/app/node_modules/@scope/tool");
    let filter = analysis
        .static_dirs
        .get(&root)
        .expect("package runtime fallback static directory");
    assert!(filter.is_runtime_package());
    for path in [
        "/app/node_modules/@scope/tool/index.js",
        "/app/node_modules/@scope/tool/lib/cli.js",
        "/app/node_modules/@scope/tool/utils/get-tasks.js",
        "/app/node_modules/@scope/tool/utils/is-wsl-interop.js",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "{path} was not packed: {:?}",
            analysis.files
        );
    }
    assert!(!analysis.files.contains(&PathBuf::from(
        "/app/node_modules/@scope/tool/tests/tool.test.js"
    )));
    assert!(
        analysis.warnings.iter().any(|warning| {
            warning
                .message
                .contains("including the runtime files of package")
                && warning.message.replace('\\', "/").contains("@scope/tool")
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_static_template_require_is_resolved_like_a_literal() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "const path = require(`node:path`);\nconst helper = require(`./helper.cjs`);\n",
        ),
        ("/app/helper.cjs", "module.exports = path;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert_eq!(
        analysis.files,
        vec![
            PathBuf::from("/app/helper.cjs"),
            PathBuf::from("/app/main.js")
        ]
    );
    assert_eq!(
        analysis.builtins["path"],
        BTreeSet::from([PathBuf::from("/app/main.js")])
    );
}

#[test]
fn a_static_template_require_inside_a_package_does_not_include_package_files() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "const { TextEncoder } = require(`util`);\nmodule.exports = TextEncoder;\n",
        ),
        (
            "/app/node_modules/widget/glue.mjs",
            "import wasm from './glue.wasm';\nexport default wasm;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.static_dirs.is_empty());
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/widget/glue.mjs"))
    );
}

#[test]
fn package_runtime_fallback_packs_runtime_modules_optionally_and_skips_non_runtime_files() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('widget');\n"),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/widget/index.cjs",
            "const name = process.argv[2];\nmodule.exports = () => require('./lib/' + name + '/index.cjs');\n",
        ),
        (
            "/app/node_modules/widget/unused.cjs",
            "module.exports = require('missing-dep');\n",
        ),
        (
            "/app/node_modules/widget/lib/rule/index.cjs",
            "module.exports = require('./helper.cjs');\n",
        ),
        (
            "/app/node_modules/widget/lib/rule/helper.cjs",
            "module.exports = 1;\n",
        ),
        ("/app/node_modules/widget/lib/rule/data.json", "{}\n"),
        (
            "/app/node_modules/widget/tests/rule.test.cjs",
            "require('missing-test-package');\n",
        ),
        (
            "/app/node_modules/widget/docs/example.cjs",
            "require('missing-doc-package');\n",
        ),
        (
            "/app/node_modules/widget/example/run.cjs",
            "require('missing-example-package');\n",
        ),
        (
            "/app/node_modules/widget/types/index.d.ts",
            "declare const value: number;\n",
        ),
        ("/app/node_modules/widget/lib/rule/index.cjs.map", "{}\n"),
    ]);
    let analysis = analyze_with_dirs(Path::new("/app/main.cjs"), &fs).unwrap();
    let unused = PathBuf::from("/app/node_modules/widget/unused.cjs");
    assert!(analysis.files.contains(&unused));
    assert!(!analysis.required.contains(&unused));
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("optional dependency `missing-dep` is missing")
        }),
        "{:?}",
        analysis.warnings
    );
    for path in [
        "/app/main.cjs",
        "/app/node_modules/widget/index.cjs",
        "/app/node_modules/widget/lib/rule/index.cjs",
        "/app/node_modules/widget/lib/rule/helper.cjs",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "missing {path}: {:?}",
            analysis.files
        );
    }
    assert!(analysis.data_files.contains(&PathBuf::from(
        "/app/node_modules/widget/lib/rule/data.json"
    )));
    for excluded in [
        "/app/node_modules/widget/tests/rule.test.cjs",
        "/app/node_modules/widget/docs/example.cjs",
        "/app/node_modules/widget/example/run.cjs",
        "/app/node_modules/widget/types/index.d.ts",
        "/app/node_modules/widget/lib/rule/index.cjs.map",
    ] {
        assert!(
            !analysis.files.contains(&PathBuf::from(excluded))
                && !analysis.data_files.contains(&PathBuf::from(excluded)),
            "packed excluded package file {excluded}"
        );
    }
}

#[test]
fn dynamic_import_is_required_unless_guarded() {
    let direct = MemoryFs::new(&[("/app/main.js", "import('./missing.js');\n")]);
    assert!(matches!(
        analyze(Path::new("/app/main.js"), &direct),
        Err(Error::Resolve { .. })
    ));

    let transitive = MemoryFs::new(&[
        ("/app/main.mjs", "await import('./feature.mjs');\n"),
        (
            "/app/feature.mjs",
            "import 'optional-package-not-installed';\n",
        ),
    ]);
    match analyze(Path::new("/app/main.mjs"), &transitive) {
        Err(Error::Resolve { specifier, .. }) => {
            assert_eq!(specifier, "optional-package-not-installed");
        }
        other => panic!("expected a resolve error, got {other:?}"),
    }

    let guarded = MemoryFs::new(&[("/app/main.js", "try { import('./missing.js'); } catch {}\n")]);
    let analysis = analyze(Path::new("/app/main.js"), &guarded).unwrap();
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.message.contains("optional dependency")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn follows_a_guarded_require_binding() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "var exports = exports || this,\n\
             require = require || function () { return exports; };\n\
             module.exports = require('./dependency').value;\n",
        ),
        ("/app/dependency.js", "exports.value = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/dependency.js")),
        "{analysis:?}"
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_shadowed_require_is_not_a_dependency() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "(function (require) { return require('./bundle-only.cjs'); })(() => 42);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(analysis.files, vec![PathBuf::from("/app/main.js")]);
}

#[test]
fn browserify_module_maps_keep_bundled_dependencies_out_of_host_resolution() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "(function (modules) {\n\
           return modules[1][0];\n\
         })({\n\
           1: [function (require, module, exports) {\n\
             const local = require('./bundled-only');\n\
             const builtin = require('child_process');\n\
             exports.value = [local, builtin];\n\
           }, {\n\
             './bundled-only': 2,\n\
             'child_process': undefined\n\
           }],\n\
           2: [function (require, module, exports) {}, {}]\n\
         });\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(analysis.files, vec![PathBuf::from("/app/main.js")]);
    assert!(analysis.builtins.contains_key("child_process"));
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn follows_a_function_built_import_target() {
    let factory = "const load = new Function('specifier', 'return import(specifier)');\n";
    for source in [
        format!("{factory}load('./late.mjs');\n"),
        format!("export function run() {{\n  {factory}  return load('./late.mjs');\n}}\nrun();\n"),
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", &source),
            ("/app/late.mjs", "export const answer = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.files.contains(&PathBuf::from("/app/late.mjs")),
            "{source}: {:?}",
            analysis.files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn a_function_built_import_with_a_computed_target_warns() {
    for argument in ["process.argv[2]", "...['./late.mjs']"] {
        let source = format!(
            "const load = new Function('specifier', 'return import(specifier)');\nload({argument});\n"
        );
        let fs = MemoryFs::new(&[("/app/main.mjs", &source)]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        let [warning] = analysis.warnings.as_slice() else {
            panic!(
                "{source}: expected one warning, got {:?}",
                analysis.warnings
            );
        };
        assert!(warning.strict, "{source}");
        assert!(
            warning.message.contains("`Function`-built import"),
            "{source}"
        );
        assert_eq!(
            warning.hint,
            Some(WarningHint::IncludeDynamicFiles),
            "{source}"
        );
        assert!(!warning.message.contains("--"), "{source}");
    }
}

#[test]
fn a_function_built_import_that_escapes_warns() {
    let factory = "const load = new Function('specifier', 'return import(specifier)');\n";
    let cases = [
        (
            "alias",
            format!("{factory}const alias = load;\nalias('./late.mjs');\n"),
        ),
        (
            "object",
            format!("{factory}({{ load }}).load('./late.mjs');\n"),
        ),
        (
            "return",
            format!("function get() {{\n  {factory}  return load;\n}}\nget()('./late.mjs');\n"),
        ),
        ("reference", format!("{factory}pass(load);\n")),
        (
            "inline",
            "(new Function('specifier', 'return import(specifier)'))('./late.mjs');\n".to_owned(),
        ),
        (
            "exported declaration",
            "export const load = new Function('specifier', 'return import(specifier)');\nload('./late.mjs');\n"
                .to_owned(),
        ),
        (
            "exported reference",
            format!("{factory}export {{ load }};\nload('./late.mjs');\n"),
        ),
    ];
    for (case, source) in cases {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", &source),
            ("/app/late.mjs", "export const answer = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            !analysis.files.contains(&PathBuf::from("/app/late.mjs")),
            "{case}: {:?}",
            analysis.files
        );
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.strict
                    && warning.hint == Some(WarningHint::IncludeDynamicFiles)),
            "{case}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn a_guarded_function_built_import_keeps_its_optionality() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "const load = new Function('specifier', 'return import(specifier)');\ntry { await load('./feature.mjs'); } catch {}\n",
        ),
        ("/app/feature.mjs", "import './nested.mjs';\n"),
        (
            "/app/nested.mjs",
            "import 'optional-package-not-installed';\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    for path in ["/app/feature.mjs", "/app/nested.mjs"] {
        assert!(analysis.files.contains(&PathBuf::from(path)), "{path}");
        assert!(!analysis.required.contains(&PathBuf::from(path)), "{path}");
    }
    assert!(
        analysis.warnings.iter().any(|warning| warning
            .message
            .contains("optional dependency `optional-package-not-installed` is missing")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn warns_about_function_constructed_imports() {
    let fs = MemoryFs::new(&[(
        "/app/main.js",
        "new Function('module', \"return import(module + '.js')\");\n",
    )]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert_eq!(analysis.warnings.len(), 1);
    assert_eq!(
        analysis.warnings[0].hint,
        Some(WarningHint::IncludeDynamicFiles)
    );
    assert!(!analysis.warnings[0].message.contains("--"));
}

#[test]
fn missing_dependency_strictness_depends_on_declaration_and_top_level_reach() {
    for (manifest, body, should_fail) in [
        (
            r#"{"name":"widget","main":"index.cjs","dependencies":{}}"#,
            "module.exports = function spawnTerminal() { return require('pty.js'); };\n",
            false,
        ),
        (
            r#"{"name":"widget","main":"index.cjs","dependencies":{}}"#,
            "module.exports = require('pty.js');\n",
            true,
        ),
        (
            r#"{"name":"widget","main":"index.cjs","dependencies":{"pty.js":"1.0.0"}}"#,
            "module.exports = require('pty.js');\n",
            true,
        ),
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            ("/app/node_modules/widget/package.json", manifest),
            ("/app/node_modules/widget/index.cjs", body),
        ]);
        if should_fail {
            assert!(matches!(
                analyze(Path::new("/app/main.cjs"), &fs),
                Err(Error::Resolve { specifier, .. }) if specifier == "pty.js"
            ));
        } else {
            let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
            assert!(
                analysis.warnings.iter().any(|warning| {
                    !warning.strict
                        && warning
                            .message
                            .contains("undeclared dependency `pty.js` is missing")
                }),
                "{:?}",
                analysis.warnings
            );
            assert!(
                analysis
                    .files
                    .contains(&PathBuf::from("/app/node_modules/widget/index.cjs"))
            );
        }
    }
}

#[test]
fn a_resolve_only_javascript_target_includes_its_dependencies() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "console.log(require.resolve('./runner.cjs'));\n",
        ),
        (
            "/app/runner.cjs",
            "module.exports = require('./helper.cjs');\n",
        ),
        ("/app/helper.cjs", "module.exports = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(analysis.files.contains(&PathBuf::from("/app/runner.cjs")));
    assert!(analysis.files.contains(&PathBuf::from("/app/helper.cjs")));
    assert!(analysis.data_files.is_empty());
}

#[test]
fn a_bin_selection_does_not_leak_to_another_importer() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            r#"const path = require("node:path");
               const name = require.resolve("tool/package.json");
               const pkg = require(name);
               require(path.resolve(path.dirname(name), pkg.bin.tool));
               require("./viewer/view.cjs");"#,
        ),
        (
            "/app/node_modules/tool/package.json",
            r#"{"name":"tool","bin":{"tool":"entry.cjs"}}"#,
        ),
        ("/app/node_modules/tool/entry.cjs", "module.exports = 1;"),
        (
            "/app/viewer/view.cjs",
            r#"require.resolve("tool/package.json");"#,
        ),
        (
            "/app/viewer/node_modules/tool/package.json",
            r#"{"name":"tool","bin":{"tool":"entry.cjs"}}"#,
        ),
        (
            "/app/viewer/node_modules/tool/entry.cjs",
            "module.exports = 2;",
        ),
    ]);
    let result = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        result
            .files
            .contains(&PathBuf::from("/app/node_modules/tool/entry.cjs"))
    );
    assert!(
        !result
            .files
            .contains(&PathBuf::from("/app/viewer/node_modules/tool/entry.cjs"))
    );
    assert!(
        result
            .data_files
            .contains(Path::new("/app/viewer/node_modules/tool/package.json"))
    );
}

#[test]
fn follows_esbuild_require_wrapper() {
    let source = include_str!("../../../../tests/esbuild/require-wrapper.mjs");
    let fs = MemoryFs::new(&[("/app/main.mjs", source)]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert!(analysis.builtins.contains_key("tty"));
    assert!(analysis.builtins.contains_key("constants"));
}

#[test]
fn follows_await_import_create_require_banner() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"type": "module"}"#),
        (
            "/app/main.mjs",
            "import { load } from './chunk.mjs';\nload('constants');\n",
        ),
        (
            "/app/chunk.mjs",
            r#"
const require = (await import('node:module')).createRequire(import.meta.url);
var __require = ((x) => typeof require !== "undefined" ? require : x)(function(x) {
  return require.apply(this, arguments);
});
export { __require as load };
var http2 = __require("http2");
"#,
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis.builtins.contains_key("constants"),
        "{:?}",
        analysis.builtins
    );
    assert!(
        analysis.builtins.contains_key("http2"),
        "{:?}",
        analysis.builtins
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn follows_split_esbuild_require_for_builtin_calls_only() {
    let fs = MemoryFs::new(&[
        (
            "/app/chunks/shim.mjs",
            "import { createRequire } from 'node:module';
             const require = createRequire(import.meta.url);
             var r = (x => typeof require < 'u' ? require : x)(null);
             export { r };
             export { r as identity } from './identity.mjs';",
        ),
        ("/app/chunks/identity.mjs", "export const r = x => x;"),
        (
            "/app/main.mjs",
            "import { r as load, identity } from './chunks/shim.mjs';
             load('constants');
             identity('os');
             function run(load) { return load('tty'); }
             run(x => x);",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(analysis.builtins.contains_key("constants"));
    assert!(!analysis.builtins.contains_key("tty"));
    assert!(!analysis.builtins.contains_key("os"));
}

#[test]
fn follows_exported_create_require_aliases_for_builtin_calls() {
    for runtime in [
        "import { createRequire as e } from 'node:module';
         const p = e(import.meta.url);
         export { p as i };",
        "import { createRequire as e } from 'node:module';
         const p = (() => e(import.meta.url))();
         export { p as i };",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/chunks/runtime.mjs", runtime),
            (
                "/app/main.mjs",
                "import { i as load } from './chunks/runtime.mjs';
                 load('constants');",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.builtins.contains_key("constants"),
            "{runtime}: {:?}",
            analysis.builtins
        );
    }
}

#[test]
fn follows_a_create_require_result_alias_from_a_factory() {
    for (source, expected) in [
        (
            "import { createRequire } from 'node:module';\nvar __require = (() => createRequire(import.meta.url))();\nconsole.log(typeof __require('constants'));\nconsole.log(typeof __require('node:dns').lookup);\n",
            &["constants", "dns"][..],
        ),
        (
            "import { createRequire } from 'node:module';\nconst __require = (function () { return createRequire(import.meta.url); })();\n__require('node:dns');\n",
            &["dns"][..],
        ),
        (
            "import { createRequire as cr } from 'module';\nconst load = (() => { return cr(import.meta.url); })();\nload('constants');\n",
            &["constants"][..],
        ),
    ] {
        let fs = MemoryFs::new(&[("/app/main.mjs", source)]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        for builtin in expected {
            assert!(
                analysis.builtins.contains_key(*builtin),
                "{source} did not include {builtin}: {:?}",
                analysis.builtins
            );
        }
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }

    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import { createRequire } from 'node:module';\nvar __require = (() => createRequire(import.meta.url))();\n__require('./lib.cjs');\n",
        ),
        ("/app/lib.cjs", "module.exports = require('constants');\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis.files.contains(&PathBuf::from("/app/lib.cjs")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.builtins.contains_key("constants"));

    let lookalike = MemoryFs::new(&[(
        "/app/main.mjs",
        "const __require = (() => (specifier) => specifier)();\n__require('node:tty');\n",
    )]);
    let analysis = analyze(Path::new("/app/main.mjs"), &lookalike).unwrap();
    assert!(!analysis.builtins.contains_key("tty"));
}

#[test]
fn follows_type_script_umd_factory_requires() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "(function (factory) {\n\
               if (typeof module === 'object' && typeof module.exports === 'object') {\n\
                 var v = factory(require, exports);\n\
                 if (v !== undefined) module.exports = v;\n\
               } else if (typeof define === 'function' && define.amd) {\n\
                 define(['require', 'exports', './impl/format', './impl/edit'], factory);\n\
               }\n\
             })(function (require, exports) {\n\
               'use strict';\n\
               Object.defineProperty(exports, '__esModule', { value: true });\n\
               const formatter = require('./impl/format');\n\
               const edit = require('./impl/edit');\n\
               exports.format = formatter.format;\n\
               exports.edit = edit;\n\
             });\n",
        ),
        (
            "/app/impl/format.js",
            "exports.format = (value) => value;\n",
        ),
        ("/app/impl/edit.js", "exports.edit = () => {};\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    for path in ["/app/impl/format.js", "/app/impl/edit.js"] {
        let path = PathBuf::from(path);
        assert!(
            analysis.files.contains(&path) && analysis.required.contains(&path),
            "missing {path:?}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn follows_umd_iife_require_parameter_receiving_runtime_require() {
    let fs = MemoryFs::new(&[
        ("/app/main.js", "console.log(require('wrapper').value);\n"),
        (
            "/app/node_modules/wrapper/package.json",
            r#"{"name":"wrapper","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/wrapper/index.js",
            "(function (require, exports, module) {\n\
               if (!require) {\n\
                 require = function () { return null; };\n\
               }\n\
               module.exports = { value: require('target').value };\n\
             })(typeof require === 'function' ? require : null, this, typeof module === 'object' ? module : null);\n",
        ),
        (
            "/app/node_modules/target/package.json",
            r#"{"name":"target","main":"index.js"}"#,
        ),
        ("/app/node_modules/target/index.js", "exports.value = 42;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    for path in [
        "/app/node_modules/wrapper/index.js",
        "/app/node_modules/target/index.js",
    ] {
        let path = PathBuf::from(path);
        assert!(
            analysis.files.contains(&path) && analysis.required.contains(&path),
            "missing {path:?}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn unproven_umd_require_parameters_are_not_followed() {
    for source in [
        "(function (require) {\n\
           module.exports = require('./only-if-real.cjs');\n\
         })(typeof require === 'function' ? () => 1 : null);\n",
        "(function (require) {\n\
           require = function () { return 1; };\n\
           module.exports = require('./only-if-real.cjs');\n\
         })(typeof require === 'function' ? require : null);\n",
        "(function (factory) {\n\
           if (typeof module === 'object') module.exports = factory(function () {});\n\
         })(function (require) {\n\
           module.exports = require('./only-if-real.cjs');\n\
         });\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.js", source),
            ("/app/only-if-real.cjs", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/only-if-real.cjs")),
            "{source}"
        );
    }
}

#[test]
fn follows_import_lazy_factory_requires() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const importLazy = require('import-lazy')(require);\n\
             const load = importLazy('configstore');\n\
             module.exports = load;\n",
        ),
        (
            "/app/node_modules/import-lazy/index.js",
            "module.exports = (fn) => (id) => () => fn(id);\n",
        ),
        (
            "/app/node_modules/configstore/index.js",
            "module.exports = require('./dep.js');\n",
        ),
        (
            "/app/node_modules/configstore/dep.js",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in [
        "/app/node_modules/import-lazy/index.js",
        "/app/node_modules/configstore/index.js",
        "/app/node_modules/configstore/dep.js",
    ] {
        let path = PathBuf::from(path);
        assert!(
            analysis.files.contains(&path),
            "missing {path:?}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn follows_require_aliases_and_minified_wrappers() {
    let cases = [
        ("const load = require;\nload('node:tty');\n", "tty"),
        (
            "function startup() { r.resolve('constants'); } var r = (e => typeof require < 'u' ? require : e)(null); startup();",
            "constants",
        ),
        (
            "var r = (function(e) { return typeof require < 'u' ? require : e; })(null); r('tty');",
            "tty",
        ),
    ];
    for (source, expected) in cases {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        assert!(
            capabilities.iter().any(|capability| capability == expected),
            "{source} did not pull {expected}: {capabilities:?}"
        );
    }
}

/// Analyze `/app/main.mjs` against the files the direct-load cases name: the
/// literal `cli-runtime.js` target, a lookalike helper module, and another base.
fn analyze_importer(source: &str) -> Analysis {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", source),
        (
            "/app/helper.js",
            "module.exports.createRequire = () => () => {};\n",
        ),
        ("/app/other.js", ""),
        ("/app/cli-runtime.js", "module.exports = 1;\n"),
    ]);
    analyze(Path::new("/app/main.mjs"), &fs).unwrap()
}

fn followed(analysis: &Analysis) -> bool {
    analysis
        .files
        .contains(&PathBuf::from("/app/cli-runtime.js"))
}

#[test]
fn follows_only_a_proven_direct_create_require_of_the_importer() {
    // The named import, an import alias, and a module that also binds a
    // require from the same import.
    for source in [
        "import { createRequire } from 'node:module';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire as cr } from 'module';\ncr(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nconst bound = createRequire(import.meta.url);\nconsole.log(bound);\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
    ] {
        let analysis = analyze_importer(source);
        assert!(
            followed(&analysis) && analysis.warnings.is_empty(),
            "{source}: {analysis:?}"
        );
    }
    // A local helper, shadowed binding, local re-export, another base, or a
    // computed member is not the named import.
    for source in [
        "function createRequire(name) { return require; }\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nfunction wrap(createRequire) { createRequire(import.meta.url)('./cli-runtime.js'); }\nwrap(() => () => {});\n",
        "import { createRequire } from './helper.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\ncreateRequire('/app/other.js')('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\ncreateRequire(import.meta['url'])('./cli-runtime.js');\n",
    ] {
        assert!(!followed(&analyze_importer(source)), "{source}");
    }
}

#[test]
fn a_path_property_read_keeps_the_importer_url_stable() {
    for source in [
        "import { createRequire } from 'node:module';\nconsole.log(import.meta.url.includes('main'));\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nconst url = `${import.meta.url}`;\nconsole.log(url.endsWith('.mjs'));\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nconsole.log(typeof import.meta, import.meta.resolve('node:fs'));\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nfunction run(meta) { return meta; }\nrun(import.meta);\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
    ] {
        let analysis = analyze_importer(source);
        assert!(
            followed(&analysis) && analysis.warnings.is_empty(),
            "{source}: {analysis:?}"
        );
    }
}

#[test]
fn follows_a_chained_create_require_resolve() {
    for source in [
        "import { createRequire } from 'module';\nconsole.log(createRequire(import.meta.url).resolve('skills/bin/cli.mjs'));\n",
        "import { createRequire as cr } from 'node:module';\nconsole.log(cr(import.meta.url).resolve('skills/bin/cli.mjs'));\n",
        "import { createRequire } from 'module';\nconst req = createRequire(import.meta.url);\nconsole.log(req.resolve('skills/bin/cli.mjs'));\n",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", source),
            (
                "/app/node_modules/skills/package.json",
                r#"{"name":"skills"}"#,
            ),
            (
                "/app/node_modules/skills/bin/cli.mjs",
                "export const cli = 1;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        let target = PathBuf::from("/app/node_modules/skills/bin/cli.mjs");
        assert!(analysis.files.contains(&target), "{source}: {analysis:?}");
        assert!(
            analysis.warnings.is_empty(),
            "{source}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn only_a_proven_chained_create_require_resolve_of_the_importer_is_followed() {
    let fixture = |source: &str| {
        MemoryFs::new(&[
            ("/app/main.mjs", source),
            (
                "/app/helper.js",
                "module.exports.createRequire = () => () => {};\n",
            ),
            ("/app/other.js", ""),
            (
                "/app/node_modules/skills/package.json",
                r#"{"name":"skills"}"#,
            ),
            (
                "/app/node_modules/skills/bin/cli.mjs",
                "export const cli = 1;\n",
            ),
        ])
    };
    for source in [
        "function createRequire(name) { return require; }\ncreateRequire(import.meta.url).resolve('skills/bin/cli.mjs');\n",
        "import { createRequire } from './helper.js';\ncreateRequire(import.meta.url).resolve('skills/bin/cli.mjs');\n",
        "import { createRequire } from 'node:module';\ncreateRequire('/app/other.js').resolve('skills/bin/cli.mjs');\n",
        "import { createRequire } from 'node:module';\ncreateRequire(import.meta['url']).resolve('skills/bin/cli.mjs');\n",
    ] {
        let analysis = analyze(Path::new("/app/main.mjs"), &fixture(source)).unwrap();
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/node_modules/skills/bin/cli.mjs")),
            "{source}: {analysis:?}"
        );
    }

    let changed = analyze(
        Path::new("/app/main.mjs"),
        &fixture("import { createRequire } from 'node:module';\nimport.meta.url = '/app/other.js';\ncreateRequire(import.meta.url).resolve('skills/bin/cli.mjs');\n"),
    )
    .unwrap();
    assert!(
        !changed
            .files
            .contains(&PathBuf::from("/app/node_modules/skills/bin/cli.mjs"))
            && changed.warnings.iter().any(|warning| warning.strict
                && warning.message.contains("changed URL")
                && warning
                    .message
                    .contains("createRequire(import.meta.url).resolve")),
        "{changed:?}"
    );

    let dynamic = analyze(
        Path::new("/app/main.mjs"),
        &fixture("import { createRequire } from 'node:module';\ncreateRequire(import.meta.url).resolve(process.argv[2]);\n"),
    )
    .unwrap();
    let strict_warnings = dynamic
        .warnings
        .iter()
        .filter(|warning| warning.strict)
        .collect::<Vec<_>>();
    let [warning] = strict_warnings.as_slice() else {
        panic!("expected one strict warning, got {:?}", dynamic.warnings);
    };
    assert!(
        warning
            .message
            .contains("`createRequire(import.meta.url).resolve(...)`")
            && warning.hint == Some(WarningHint::WithBuiltinAndInclude),
        "{warning:?}"
    );
}

#[test]
fn a_changed_importer_url_is_not_followed() {
    // A write or a write through an alias makes every `import.meta.url` read unproven.
    for source in [
        "import { createRequire } from 'node:module';\nimport.meta.url = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nconst meta = import.meta;\nmeta.url = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nconst meta = import.meta;\nconst alias = meta;\nalias['url'] = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        "import { createRequire } from 'node:module';\nlet meta;\nmeta = import.meta;\nmeta.url = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
    ] {
        let analysis = analyze_importer(source);
        assert!(
            !followed(&analysis)
                && analysis.warnings.iter().any(|warning| warning.strict
                    && warning.message.contains("changed URL")
                    && warning.hint == Some(WarningHint::IncludeDynamicFiles)),
            "{source}: {analysis:?}"
        );
    }
}

#[test]
fn a_computed_direct_create_require_is_a_strict_warning() {
    let analysis = analyze_importer(
        "import { createRequire } from 'node:module';\ncreateRequire(import.meta.url)(process.argv[2]);\n",
    );
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(
        warning.strict
            && warning
                .message
                .contains("`createRequire(import.meta.url)(...)`")
            && warning.hint == Some(WarningHint::WithBuiltinAndInclude),
        "{warning:?}"
    );
}

#[test]
fn a_local_require_lookalike_is_not_a_loader() {
    for source in [
        "function __require(specifier) { return specifier; }\n__require('node:tty');\n",
        "const __require = (specifier) => [require, specifier]; __require('node:tty');",
        "const __require = require; (__require => __require('node:tty'))(x => x);",
        "function wrap(require) { const load = require; load('node:tty'); } wrap(x => x);",
        "function wrap(require) { const load = (e => typeof require !== 'undefined' ? require : e)(null); load('node:tty'); } wrap(x => x);",
        "let __require = require; __require = x => x; __require('node:tty');",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.builtins.contains_key("tty"),
            "{source} pulled tty: {:?}",
            analysis.builtins
        );
    }
}

#[test]
fn warns_about_dynamic_wrapper_requests() {
    let source = "var load = (e => typeof require !== 'undefined' ? require : e)(null); load(process.argv[2]);";
    let fs = MemoryFs::new(&[("/app/main.cjs", source)]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(warning.strict);
    assert!(warning.message.contains("`load(...)`"));
    assert_eq!(warning.hint, Some(WarningHint::WithBuiltinAndInclude));
    assert!(!warning.message.contains("--"));
}

#[test]
fn a_module_specifier_passed_through_a_same_file_call_is_followed() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "function load(module) { return require(module); }\nload('./plugin.js');\n",
        ),
        ("/app/plugin.js", "require('./plugin-helper.js');\n"),
        ("/app/plugin-helper.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in ["/app/plugin.js", "/app/plugin-helper.js"] {
        assert!(
            analysis
                .files
                .iter()
                .any(|candidate| candidate == Path::new(path)),
            "{path}: {analysis:?}"
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let class = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "class Loader {\n  load(module) { return require(module); }\n  run() { return this.load('./plugin.js'); }\n}\nnew Loader().run();\n",
        ),
        ("/app/plugin.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &class).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/plugin.js"))
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn an_escaping_wrapper_keeps_the_diagnostic() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "function load(module) { return require(module); }\nmodule.exports = load;\nload('./plugin.js');\n",
        ),
        ("/app/plugin.js", "module.exports = 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .any(|path| path == Path::new("/app/plugin.js")),
        "{analysis:?}"
    );
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_missing_constant_path_does_not_fail_the_pack() {
    let fs = MemoryFs::new(&[(
        "/app/main.cjs",
        "const path = require('path');\nconst constants = { entry: './missing.js' };\nrequire(path.join(__dirname, constants.entry));\n",
    )]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .iter()
            .all(|path| path != Path::new("/app/missing.js")),
        "{analysis:?}"
    );
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn an_existing_dependency_manifest_is_still_required() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const pkg = require('dep/package.json');\nconsole.log(pkg.version);\n",
        ),
        (
            "/app/node_modules/dep/package.json",
            "{\"name\":\"dep\",\"version\":\"1.0.0\"}\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/dep/package.json")),
        "{analysis:?}"
    );
}

#[test]
fn a_specifier_read_from_a_plain_object_is_followed() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const defaults = { testEnvironment: 'jest-environment-node', description: 'The test environment to use' };\nmodule.exports = defaults;\nrequire.resolve(defaults.testEnvironment);\n",
        ),
        (
            "/app/node_modules/jest-environment-node/package.json",
            "{\"name\":\"jest-environment-node\",\"main\":\"build/index.js\"}\n",
        ),
        (
            "/app/node_modules/jest-environment-node/build/index.js",
            "module.exports = 1;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let entry = PathBuf::from("/app/node_modules/jest-environment-node/build/index.js");
    // A resolved JavaScript module can be loaded later (Jest loads its runner
    // and environment this way), so its dependency graph joins the payload.
    assert!(analysis.files.contains(&entry), "{analysis:?}");
    assert!(!analysis.data_files.contains(&entry), "{analysis:?}");
    assert!(
        !analysis
            .files
            .iter()
            .chain(&analysis.data_files)
            .any(|path| path.ends_with("jest-environment-node")),
        "{analysis:?}"
    );
}

#[test]
fn an_optional_unparseable_module_stays_raw_with_a_warning() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "try { require('./bad.js'); } catch {}\n"),
        ("/app/bad.js", "const = broken;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let bad = PathBuf::from("/app/bad.js");
    assert!(analysis.files.contains(&bad), "{analysis:?}");
    assert!(!analysis.required.contains(&bad), "{analysis:?}");
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("optional module could not be analyzed")
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_loaded_dependency_package_carries_its_root_manifest() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"fixture","type":"module"}"#),
        (
            "/app/node_modules/widget/package.json",
            r#"{"name":"widget","version":"1.2.3","type":"module"}"#,
        ),
        (
            "/app/node_modules/widget/dist/bin.mjs",
            "import fs from 'node:fs';\nconsole.log(JSON.parse(fs.readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version);\n",
        ),
        (
            "/app/node_modules/widget/dist/package.json",
            r#"{"type":"module"}"#,
        ),
    ]);
    let entry = PathBuf::from("/app/node_modules/widget/dist/bin.mjs");
    let analysis = analyze(&entry, &fs).unwrap();
    let manifest = PathBuf::from("/app/node_modules/widget/package.json");
    assert!(analysis.files.contains(&entry));
    assert!(analysis.manifests.contains(&manifest), "{analysis:?}");
    assert!(analysis.contents.contains_key(&manifest), "{analysis:?}");
}

#[test]
fn a_dynamic_call_keeps_the_parameter_diagnostic() {
    let fs = MemoryFs::new(&[(
        "/app/main.cjs",
        "function load(module) { return require(module); }\nload(process.argv[2]);\n",
    )]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_required_factory_relative_path_packs_the_wrapped_entry() {
    let fs = MemoryFs::new(&[
        (
            "/app/node_modules/pkg/package.json",
            r#"{"name":"pkg","type":"module","main":"lib/cli.js"}"#,
        ),
        (
            "/app/node_modules/pkg/bin/entry.cjs",
            "require('wrapper')('../lib/cli.js', 12, 22);\n",
        ),
        (
            "/app/node_modules/pkg/lib/cli.js",
            "import './dep.js';\nexport const cli = 1;\n",
        ),
        (
            "/app/node_modules/pkg/lib/dep.js",
            "export const dep = 1;\n",
        ),
        (
            "/app/node_modules/wrapper/package.json",
            r#"{"name":"wrapper","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/wrapper/index.cjs",
            "module.exports = (file) => file;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/pkg/bin/entry.cjs"), &fs).unwrap();
    for path in [
        "/app/node_modules/pkg/lib/cli.js",
        "/app/node_modules/pkg/lib/dep.js",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "{path}: {:?}",
            analysis.files
        );
    }
}

#[test]
fn a_factory_relative_path_cannot_leave_the_package() {
    let fs = MemoryFs::new(&[
        ("/app/node_modules/pkg/package.json", r#"{"name":"pkg"}"#),
        (
            "/app/node_modules/pkg/bin/entry.cjs",
            "require('wrapper')('../../escape.js', 1);\n",
        ),
        ("/app/node_modules/escape.js", "module.exports = 1;\n"),
        (
            "/app/node_modules/wrapper/package.json",
            r#"{"name":"wrapper","main":"index.cjs"}"#,
        ),
        (
            "/app/node_modules/wrapper/index.cjs",
            "module.exports = (file) => file;\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/node_modules/pkg/bin/entry.cjs"), &fs).unwrap();
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/escape.js")),
        "{:?}",
        analysis.files
    );
}

#[test]
fn deferred_require_of_a_binary_asset_is_packed_as_data() {
    for (source, asset) in [
        (
            "module.exports = function loadFont() { return require('./handlee.woff2'); };\n",
            "/app/handlee.woff2",
        ),
        (
            "const getFontSources = () => ({ 'Handwriting': require('./handlee-regular.woff2') });\nmodule.exports = getFontSources;\n",
            "/app/handlee-regular.woff2",
        ),
    ] {
        let mut fs = MemoryFs::new(&[("/app/main.cjs", source)]);
        fs.insert_bytes(asset, &[0, 0x9f, 0x92, 0x96]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let font = PathBuf::from(asset);
        assert!(
            analysis.data_files.contains(&font),
            "{asset}: {:?}",
            analysis.data_files
        );
        assert!(
            !analysis.files.contains(&font),
            "{asset}: {:?}",
            analysis.files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{asset}: {:?}",
            analysis.warnings
        );
    }
}

#[test]
fn a_deferred_missing_relative_import_only_warns() {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", "import '@agent-tars/core';\n"),
        (
            "/app/node_modules/@agent-tars/core/package.json",
            r#"{"name":"@agent-tars/core","type":"module","main":"dist/index.js"}"#,
        ),
        (
            "/app/node_modules/@agent-tars/core/dist/index.js",
            "export async function connect() {\n  const first = await import('../bidi/bidi.js');\n  const second = await import('./bidi.js');\n  return [first, second];\n}\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    for expected in ["../bidi/bidi.js", "./bidi.js"] {
        assert!(
            analysis.warnings.iter().any(|warning| {
                !warning.strict
                    && warning
                        .message
                        .contains(&format!("deferred dependency `{expected}` is missing"))
            }),
            "{expected}: {:?}",
            analysis.warnings
        );
    }
    assert!(analysis.files.contains(&PathBuf::from(
        "/app/node_modules/@agent-tars/core/dist/index.js"
    )));
}

#[test]
fn pino_literal_transport_targets_are_packed_or_warn_when_missing() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            "import pino from 'pino';\nexport function createLogger() {\n  return pino({\n    transport: process.env.NODE_ENV !== 'production'\n      ? { target: 'pino-pretty', options: { colorize: true } }\n      : undefined,\n  });\n}\n",
        ),
        (
            "/app/node_modules/pino/package.json",
            r#"{"name":"pino","main":"pino.js"}"#,
        ),
        (
            "/app/node_modules/pino/pino.js",
            "module.exports = () => ({});\n",
        ),
        (
            "/app/node_modules/pino-pretty/package.json",
            r#"{"name":"pino-pretty","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/pino-pretty/index.js",
            "module.exports = () => ({ write() {} });\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    let target = PathBuf::from("/app/node_modules/pino-pretty/index.js");
    assert!(analysis.files.contains(&target), "{:?}", analysis.files);
    assert!(analysis.required.contains(&target), "{analysis:?}");
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let missing = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const pino = require('pino');\npino.transport({ targets: [{ target: 'pino-missing' }] });\n",
        ),
        (
            "/app/node_modules/pino/package.json",
            r#"{"name":"pino","main":"pino.js"}"#,
        ),
        (
            "/app/node_modules/pino/pino.js",
            "module.exports = () => ({});\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &missing).unwrap();
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("pino transport target `pino-missing` is missing")
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn follows_module_create_require_alias_and_concatenated_module_source() {
    let fs = MemoryFs::new(&[
        ("/app/main.cjs", "require('node-datachannel');\n"),
        (
            "/app/node_modules/node-datachannel/package.json",
            r#"{"name":"node-datachannel","main":"lib/index.cjs"}"#,
        ),
        (
            "/app/node_modules/node-datachannel/lib/index.cjs",
            r"var module$1 = require('module');
const require$1 = module$1.createRequire((typeof document === 'undefined' ? require('u' + 'rl').pathToFileURL(__filename).href : ''));
const addon = require$1('../build/Release/node_datachannel.node');
module.exports = addon;
",
        ),
        (
            "/app/node_modules/node-datachannel/build/Release/node_datachannel.node",
            "native addon\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    let addon =
        PathBuf::from("/app/node_modules/node-datachannel/build/Release/node_datachannel.node");
    assert!(analysis.files.contains(&addon), "{:?}", analysis.files);
    assert!(
        analysis.builtins.contains_key("url"),
        "{:?}",
        analysis.builtins
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn a_deferred_bare_import_keeps_its_transitive_dependencies_optional() {
    let fs = MemoryFs::new(&[
        ("/app/main.mjs", "import 'consumer';\n"),
        (
            "/app/node_modules/consumer/package.json",
            r#"{"name":"consumer","type":"module","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/consumer/index.js",
            "export async function load() { return import('lazy-sdk'); }\n",
        ),
        (
            "/app/node_modules/lazy-sdk/package.json",
            r#"{"name":"lazy-sdk","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/lazy-sdk/index.js",
            "module.exports = require('missing-dep');\n",
        ),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    let lazy = PathBuf::from("/app/node_modules/lazy-sdk/index.js");
    assert!(analysis.files.contains(&lazy), "{:?}", analysis.files);
    assert!(!analysis.required.contains(&lazy), "{analysis:?}");
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("optional dependency `missing-dep` is missing")
        }),
        "{:?}",
        analysis.warnings
    );

    let missing = MemoryFs::new(&[(
        "/app/main.mjs",
        "export async function load() { return import('missing-package'); }\n",
    )]);
    let analysis = analyze(Path::new("/app/main.mjs"), &missing).unwrap();
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("deferred dependency `missing-package` is missing")
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn computed_platform_resolve_includes_matching_optional_platform_package() {
    let mut fs = MemoryFs::new(&[
        (
            "/app/node_modules/memex-cli/package.json",
            r#"{"name":"memex-cli","bin":{"memex-cli":"bin.js"},"optionalDependencies":{"@memex-cli/darwin-arm64":"1.3.5","@memex-cli/linux-x64":"1.3.5","@memex-cli/win32-x64":"1.3.5"}}"#,
        ),
        (
            "/app/node_modules/memex-cli/bin.js",
            r#"#!/usr/bin/env node
const { execFileSync } = require("child_process");
const { join } = require("path");
const PLATFORMS = {
  "darwin-arm64": "@memex-cli/darwin-arm64",
  "linux-x64": "@memex-cli/linux-x64",
  "win32-x64": "@memex-cli/win32-x64",
};
function getPlatformPackage() {
  const platform = process.platform;
  const arch = process.arch;
  const key = `${platform}-${arch}`;
  return PLATFORMS[key];
}
function getBinaryPath() {
  const pkg = getPlatformPackage();
  const binaryName = process.platform === "win32" ? "memex-cli.exe" : "memex-cli";
  try {
    const pkgPath = require.resolve(`${pkg}/package.json`);
    return join(pkgPath, "..", binaryName);
  } catch (e) {
    console.error(`Failed to find package ${pkg}`);
    process.exit(1);
  }
}
execFileSync(getBinaryPath(), process.argv.slice(2), { stdio: "inherit" });
"#,
        ),
        (
            "/app/node_modules/@memex-cli/linux-x64/package.json",
            r#"{"name":"@memex-cli/linux-x64","os":["linux"],"cpu":["x64"]}"#,
        ),
        (
            "/app/node_modules/@memex-cli/darwin-arm64/package.json",
            r#"{"name":"@memex-cli/darwin-arm64","os":["darwin"],"cpu":["arm64"]}"#,
        ),
    ]);
    fs.insert_bytes(
        "/app/node_modules/@memex-cli/linux-x64/memex-cli",
        &[0x7f, b'E', b'L', b'F', 0, 1, 2],
    );
    fs.insert_bytes(
        "/app/node_modules/@memex-cli/darwin-arm64/memex-cli",
        &[0xcf, 0xfa, 0xed, 0xfe, 0, 1, 2],
    );
    let target = crate::TargetPlatform::new("linux", "x64", Some("glibc"));
    let analysis =
        analyze_target_with_dirs(Path::new("/app/node_modules/memex-cli/bin.js"), &fs, target)
            .unwrap();
    assert!(
        analysis.data_files.contains(Path::new(
            "/app/node_modules/@memex-cli/linux-x64/memex-cli"
        )),
        "{:?}",
        analysis.data_files
    );
    assert!(
        !analysis.data_files.contains(Path::new(
            "/app/node_modules/@memex-cli/darwin-arm64/memex-cli"
        )),
        "{:?}",
        analysis.data_files
    );
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning.message.contains(
                    "including matching platform optional package(s) @memex-cli/linux-x64",
                )
        }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn folds_string_raw_requires_and_imports() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const one = require(String.raw`./data.json`);\n\
             const part = 'extra';\n\
             const two = require(String.raw`./${part}.json`);\n",
        ),
        ("/app/data.json", "{}\n"),
        ("/app/extra.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    for path in ["/app/data.json", "/app/extra.json"] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "missing {path}: {:?}",
            analysis.files
        );
    }
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        ("/app/main.mjs", "await import(String.raw`./data.mjs`);\n"),
        ("/app/data.mjs", "export default 1;\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(
        analysis.files.contains(&PathBuf::from("/app/data.mjs")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

    let fs = MemoryFs::new(&[
        (
            "/app/main.cjs",
            "const String = { raw: (value) => './data.json' };\n\
             require(String.raw`./data.json`);\n",
        ),
        ("/app/data.json", "{}\n"),
    ]);
    let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
    assert!(
        !analysis.files.contains(&PathBuf::from("/app/data.json")),
        "{:?}",
        analysis.files
    );
    assert!(
        analysis
            .warnings
            .iter()
            .any(|warning| { warning.strict && warning.message.contains("non-literal") }),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_resolved_package_manifest_bin_read_for_a_spawn_is_packed() {
    let fs = MemoryFs::new(&[
        ("/app/package.json", r#"{"name":"app","type":"module"}"#),
        (
            "/app/node_modules/@sentry/wizard/package.json",
            r#"{"name":"@sentry/wizard","type":"module","bin":{"sentry-wizard":"./bin/sentry-wizard.js"}}"#,
        ),
        (
            "/app/node_modules/@sentry/wizard/bin/sentry-wizard.js",
            r#"import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
function findSentryBin() {
  let dir;
  try {
    dir = dirname(createRequire(import.meta.url).resolve("sentry"));
  } catch {
    return undefined;
  }
  for (;;) {
    const manifestPath = join(dir, "package.json");
    if (existsSync(manifestPath)) {
      const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
      if (manifest.name === "sentry") {
        const bin = typeof manifest.bin === "string" ? manifest.bin : manifest.bin?.["sentry"];
        return bin === undefined ? undefined : resolve(dir, bin);
      }
    }
    const parent = dirname(dir);
    if (parent === dir) return undefined;
    dir = parent;
  }
}
export const bin = findSentryBin();
"#,
        ),
        (
            "/app/node_modules/sentry/package.json",
            r#"{"name":"sentry","type":"module","main":"./dist/index.mjs","bin":{"sentry":"./dist/bin.cjs","other":"./dist/other.cjs"}}"#,
        ),
        (
            "/app/node_modules/sentry/dist/index.mjs",
            "export default 1;\n",
        ),
        (
            "/app/node_modules/sentry/dist/bin.cjs",
            "module.exports = require('./helper.cjs');\n",
        ),
        (
            "/app/node_modules/sentry/dist/helper.cjs",
            "module.exports = 2;\n",
        ),
        (
            "/app/node_modules/sentry/dist/other.cjs",
            "module.exports = 3;\n",
        ),
    ]);
    let entry = Path::new("/app/node_modules/@sentry/wizard/bin/sentry-wizard.js");
    let analysis = analyze(entry, &fs).unwrap();
    for path in [
        "/app/node_modules/sentry/dist/bin.cjs",
        "/app/node_modules/sentry/dist/helper.cjs",
    ] {
        assert!(
            analysis.files.contains(&PathBuf::from(path)),
            "missing {path}: {:?}",
            analysis.files
        );
    }
    assert!(
        !analysis
            .files
            .contains(&PathBuf::from("/app/node_modules/sentry/dist/other.cjs")),
        "{:?}",
        analysis.files
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn an_unreachable_unsupported_builtin_in_a_platform_optional_package_only_warns() {
    let fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"scriptc","type":"module","optionalDependencies":{"@scope/cli-linux-x64":"0.6.0"}}"#,
        ),
        (
            "/app/launcher.mjs",
            r#"import { createRequire } from "node:module";
const packageName = process.platform === "linux" ? "@scope/cli-linux-x64" : "other";
const require = createRequire(import.meta.url);
try {
  console.log(require.resolve(`${packageName}/package.json`));
} catch {}
"#,
        ),
        (
            "/app/node_modules/@scope/cli-linux-x64/package.json",
            r#"{"name":"@scope/cli-linux-x64","version":"0.6.0","os":["linux"],"cpu":["x64"]}"#,
        ),
        (
            "/app/node_modules/@scope/cli-linux-x64/dist/bin/scriptc",
            "native binary",
        ),
        (
            "/app/node_modules/@scope/cli-linux-x64/dist/lib/wasi/cli/wasi-runner.js",
            "import { WASI } from 'node:wasi';\nexport const runner = WASI;\n",
        ),
    ]);
    let target = crate::TargetPlatform::new("linux", "x64", Some("glibc"));
    let analysis = analyze_target_with_dirs(Path::new("/app/launcher.mjs"), &fs, target).unwrap();
    assert!(
        analysis.warnings.iter().any(|warning| {
            !warning.strict
                && warning
                    .message
                    .contains("unsupported Node.js builtin `node:wasi`")
        }),
        "{:?}",
        analysis.warnings
    );
    assert!(
        analysis.data_files.contains(Path::new(
            "/app/node_modules/@scope/cli-linux-x64/dist/bin/scriptc"
        )),
        "{:?}",
        analysis.data_files
    );
}

#[test]
fn library_diagnostics_never_name_cli_flags() {
    let outside = Error::OutsideRoot {
        path: PathBuf::from("/outside/dep.js"),
        root: PathBuf::from("/app"),
    };
    assert_eq!(outside.missing_package(), None);
    let outside_text = outside.to_string();
    assert!(
        outside_text.contains("resolves outside the project root"),
        "{outside_text}"
    );
    assert!(!outside_text.contains("--"), "{outside_text}");

    let fs = MemoryFs::new(&[
        (
            "/app/main.js",
            r"
const fs = require('node:fs');
const path = require('node:path');
const pino = require('pino');
const { Worker } = require('threads');
const loadGyp = require('node-gyp-build');
require('allowed-pkg');
require(process.argv[2]);
import(process.argv[3]);
fs.readFileSync('cwd-relative.txt');
fs.readFileSync(path.join(__dirname, 'missing.txt'));
pino({ transport: { target: 'pino-pretty-missing' } });
new Worker('./missing-worker.js');
loadGyp(path.join(__dirname, 'native'));
",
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
            "/app/node_modules/threads/package.json",
            r#"{"name":"threads","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/threads/index.js",
            "module.exports = { Worker: class {} };\n",
        ),
        (
            "/app/node_modules/node-gyp-build/package.json",
            r#"{"name":"node-gyp-build","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/node-gyp-build/index.js",
            "module.exports = () => {};\n",
        ),
        ("/app/native/README.md", "placeholder"),
    ]);
    let allow_missing = BTreeSet::from(["allowed-pkg".to_owned()]);
    let analysis = analyze_with(
        Path::new("/app/main.js"),
        &fs,
        &AnalyzeOptions::new().with_allow_missing(&allow_missing),
    )
    .expect("analysis with warnings succeeds");

    for warning in &analysis.warnings {
        assert!(
            !warning.message.contains("--"),
            "CLI flag leaked into library warning: {}",
            warning.message
        );
    }

    let hints: Vec<_> = analysis
        .warnings
        .iter()
        .filter_map(|warning| warning.hint.as_ref())
        .collect();
    for expected in [
        WarningHint::ExcludedMissing,
        WarningHint::WithBuiltinAndInclude,
        WarningHint::IncludeDynamicFiles,
        WarningHint::IncludePath,
        WarningHint::InstallOrInclude,
    ] {
        assert!(hints.contains(&&expected), "{:?}", analysis.warnings);
    }
    assert!(
        hints
            .iter()
            .any(|hint| matches!(hint, WarningHint::IncludeSpecificPath(_))),
        "{:?}",
        analysis.warnings
    );
    assert!(
        !hints.iter().any(|hint| matches!(
            hint,
            WarningHint::IncludeOrAsset | WarningHint::IncludeOrAssetPath(_)
        )),
        "fs/native-addon warnings must not suggest --asset: {:?}",
        analysis.warnings
    );
}

#[cfg(unix)]
struct TempDirGuard(PathBuf);

#[cfg(unix)]
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn temp_host_dir(label: &str) -> (TempDirGuard, PathBuf) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use thinpack_resolve::{FileSystem as _, HostFs};

    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "thinpack-analyze-{label}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = HostFs.realpath(&dir).unwrap();
    (TempDirGuard(dir), root)
}

#[cfg(unix)]
fn write_host_file(root: &Path, rel: &str, text: &str) -> PathBuf {
    let full = root.join(rel);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, text).unwrap();
    full
}

#[cfg(unix)]
#[test]
fn pnpm_symlinks_deduplicate_physical_files_and_preserve_peer_deps() {
    use std::os::unix::fs::symlink;
    use thinpack_resolve::HostFs;

    let (_guard, root) = temp_host_dir("pnpm");
    write_host_file(&root, "package.json", r#"{"name":"app","type":"commonjs"}"#);
    let entry = write_host_file(
        &root,
        "main.js",
        "const a = require('shared-pkg');\nconst b = require('pkg-a');\nconsole.log(a, b);\n",
    );
    for (rel, body) in [
        (
            "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/package.json",
            r#"{"name":"shared-pkg","version":"1.0.0"}"#,
        ),
        (
            "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/index.js",
            "class Token {}\nmodule.exports = { Token };\n",
        ),
        (
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/package.json",
            r#"{"name":"pkg-a","version":"1.0.0"}"#,
        ),
        (
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/index.js",
            "module.exports = [require('shared-pkg'), require('peer-only')];\n",
        ),
        (
            "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/package.json",
            r#"{"name":"peer-only","version":"1.0.0"}"#,
        ),
        (
            "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/index.js",
            "module.exports = 'peer';\n",
        ),
        (
            "node_modules/.pnpm/unused@1.0.0/node_modules/unused/index.js",
            "module.exports = 'unused';\n",
        ),
    ] {
        write_host_file(&root, rel, body);
    }
    for (target, link) in [
        (
            ".pnpm/shared-pkg@1.0.0/node_modules/shared-pkg",
            "node_modules/shared-pkg",
        ),
        (".pnpm/pkg-a@1.0.0/node_modules/pkg-a", "node_modules/pkg-a"),
        (
            ".pnpm/unused@1.0.0/node_modules/unused",
            "node_modules/unused",
        ),
        (
            "../../shared-pkg@1.0.0/node_modules/shared-pkg",
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/shared-pkg",
        ),
        (
            "../../peer-only@1.0.0/node_modules/peer-only",
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/peer-only",
        ),
    ] {
        symlink(target, root.join(link)).unwrap();
    }

    let analysis = analyze(&entry, &HostFs).unwrap();
    let layout = analysis.payload_layout(&root, &HostFs, |_| {}).unwrap();
    assert_eq!(layout.entry, "/__thinpack__/main.js");

    let paths: Vec<&str> = layout.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        paths
            .iter()
            .filter(|path| path.ends_with("/shared-pkg/index.js"))
            .count(),
        1,
        "shared-pkg must be packed once: {paths:?}"
    );
    assert!(paths.contains(
        &"/__thinpack__/node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/index.js"
    ));
    assert!(paths.contains(
        &"/__thinpack__/node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/index.js"
    ));
    assert!(paths.iter().all(|path| !path.contains("unused")));

    let symlinks: BTreeMap<&str, &str> = layout
        .symlinks
        .iter()
        .map(|link| (link.path.as_str(), link.target.as_str()))
        .collect();
    assert_eq!(
        symlinks.get("/__thinpack__/node_modules/shared-pkg"),
        Some(&"/__thinpack__/node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg")
    );
    assert_eq!(
        symlinks.get("/__thinpack__/node_modules/.pnpm/pkg-a@1.0.0/node_modules/peer-only"),
        Some(&"/__thinpack__/node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only")
    );
    assert!(!symlinks.contains_key("/__thinpack__/node_modules/unused"));
}

#[cfg(unix)]
fn build_monorepo_fixture(label: &str, direct_escape: bool) -> (TempDirGuard, PathBuf, PathBuf) {
    use std::os::unix::fs::symlink;

    let (guard, root) = temp_host_dir(label);
    let app_root = root.join("apps/web");
    let escape_line = if direct_escape {
        "require('../../outside-direct.js');\n"
    } else {
        ""
    };
    let entry = write_host_file(
        &root,
        "apps/web/main.js",
        &format!("require('shared-pkg');\nrequire('pkg-a');\n{escape_line}"),
    );
    for (rel, body) in [
        (
            "apps/web/package.json",
            r#"{"name":"web","type":"commonjs"}"#,
        ),
        ("outside-direct.js", "module.exports = 'escape';\n"),
        (
            "apps/web/node_modules/pkg-a/package.json",
            r#"{"name":"pkg-a"}"#,
        ),
        (
            "apps/web/node_modules/pkg-a/index.js",
            "module.exports = require('shared-pkg');\n",
        ),
        (
            "packages/shared/package.json",
            r#"{"name":"shared-pkg","main":"index.js"}"#,
        ),
        (
            "packages/shared/index.js",
            "import dep from 'hoisted-leaf';\nexport default dep;\n",
        ),
        (
            "node_modules/hoisted-leaf/package.json",
            r#"{"name":"hoisted-leaf"}"#,
        ),
        (
            "node_modules/hoisted-leaf/index.js",
            "module.exports = 'leaf';\n",
        ),
    ] {
        write_host_file(&root, rel, body);
    }
    symlink(
        root.join("packages/shared"),
        app_root.join("node_modules/shared-pkg"),
    )
    .unwrap();
    std::fs::create_dir_all(app_root.join("node_modules/pkg-a/node_modules")).unwrap();
    symlink(
        root.join("packages/shared"),
        app_root.join("node_modules/pkg-a/node_modules/shared-pkg"),
    )
    .unwrap();
    (guard, app_root, entry)
}

#[cfg(unix)]
#[test]
fn out_of_root_monorepo_symlinks_mount_deterministically_and_still_reject_direct_escapes() {
    use thinpack_resolve::{Format, HostFs};

    let (_guard_a, app_a, entry_a) = build_monorepo_fixture("alpha-host-dir", false);
    let (_guard_b, app_b, entry_b) = build_monorepo_fixture("beta-completely-different", false);

    let analysis_a = analyze(&entry_a, &HostFs).unwrap();
    let layout_a = analysis_a.payload_layout(&app_a, &HostFs, |_| {}).unwrap();
    let analysis_b = analyze(&entry_b, &HostFs).unwrap();
    let layout_b = analysis_b.payload_layout(&app_b, &HostFs, |_| {}).unwrap();

    let paths_a: Vec<&str> = layout_a.files.iter().map(|f| f.path.as_str()).collect();
    let paths_b: Vec<&str> = layout_b.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths_a, paths_b);
    assert_eq!(layout_a.symlinks, layout_b.symlinks);
    assert_eq!(layout_a.formats, layout_b.formats);
    assert!(paths_a.iter().all(|path| !path.contains("alpha-host-dir")));
    assert_eq!(
        paths_a
            .iter()
            .filter(|path| path.ends_with("/packages/shared/index.js"))
            .count(),
        1
    );
    assert!(
        paths_a.contains(&"/__thinpack__/.thinpack-external/0/node_modules/hoisted-leaf/index.js")
    );
    assert_eq!(
        layout_a.formats,
        vec![(
            "/__thinpack__/.thinpack-external/0/packages/shared/index.js".to_owned(),
            Format::Esm
        )]
    );

    let (_guard_c, app_c, entry_c) = build_monorepo_fixture("escape-check", true);
    let analysis_c = analyze(&entry_c, &HostFs).unwrap();
    assert!(matches!(
        analysis_c.payload_layout(&app_c, &HostFs, |_| {}),
        Err(Error::OutsideRoot { .. })
    ));
}

#[cfg(unix)]
#[test]
fn symlinked_project_root_maps_payload_without_spurious_parent_symlinks() {
    use std::os::unix::fs::symlink;
    use thinpack_resolve::HostFs;

    let (_guard, base) = temp_host_dir("symlinked-root");
    let real_parent = base.join("private/var");
    let real_root = real_parent.join("app");
    write_host_file(&real_root, "package.json", r#"{"name":"app"}"#);
    write_host_file(
        &real_root,
        "main.js",
        "module.exports = require('./dep');\n",
    );
    write_host_file(&real_root, "dep.js", "module.exports = 42;\n");

    let link_parent = base.join("var");
    symlink(&real_parent, &link_parent).unwrap();
    let link_root = link_parent.join("app");
    let link_entry = link_root.join("main.js");

    let analysis = analyze(&link_entry, &HostFs).unwrap();
    let layout = analysis
        .payload_layout(&link_root, &HostFs, |_| {})
        .unwrap();
    assert_eq!(layout.entry, "/__thinpack__/main.js");
    let paths: Vec<&str> = layout.files.iter().map(|file| file.path.as_str()).collect();
    assert!(paths.contains(&"/__thinpack__/main.js"), "{paths:?}");
    assert!(paths.contains(&"/__thinpack__/dep.js"), "{paths:?}");
    assert!(
        layout.symlinks.is_empty(),
        "parent root symlink must not leak into payload symlinks: {:?}",
        layout.symlinks
    );
}

#[test]
fn esm_whatwg_url_specifiers_resolve_while_cjs_stays_literal() {
    let fs = MemoryFs::new(&[
        (
            "/app/main.mjs",
            r"
import { a } from './has%20space.mjs';
import { b } from './a%23b.mjs';
import { id as id1 } from './rand.mjs?a=1';
import { id as id2 } from './rand.mjs?a=2';
import { id as id3 } from './rand.mjs#frag';
console.log(a, b, id1, id2, id3);
",
        ),
        ("/app/has space.mjs", "export const a = 1;\n"),
        ("/app/a#b.mjs", "export const b = 2;\n"),
        ("/app/rand.mjs", "export const id = Math.random();\n"),
        ("/app/cjs.cjs", "module.exports = require('./a%20b.cjs');\n"),
        ("/app/a%20b.cjs", "module.exports = 'literal';\n"),
    ]);

    let esm = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
    assert!(esm.warnings.is_empty(), "{:?}", esm.warnings);
    for expected in [
        "/app/main.mjs",
        "/app/has space.mjs",
        "/app/a#b.mjs",
        "/app/rand.mjs",
    ] {
        assert!(
            esm.files.contains(&PathBuf::from(expected)),
            "missing {expected} in {:?}",
            esm.files
        );
    }

    let cjs = analyze(Path::new("/app/cjs.cjs"), &fs).unwrap();
    assert!(cjs.files.contains(&PathBuf::from("/app/a%20b.cjs")));
}
