#![allow(
    unused_crate_dependencies,
    reason = "these integration cases invoke the CLI binary and inspect packs; other dependencies belong to the CLI implementation"
)]

#[cfg(unix)]
mod unix {
    use std::fmt::Write as _;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

    // A concurrent fork can keep a fixture executable's writer open until exec,
    // causing ETXTBSY when another test tries to run that executable.
    static EXECUTABLE_FIXTURES: Mutex<()> = Mutex::new(());

    #[test]
    fn packing_over_existing_files_and_template_aliases_preserves_artifact_bytes() {
        let directory = TempDir::new("artifact-output-paths");
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "console.log('hello');").unwrap();
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let pack = |template: &Path, output: &Path| {
            let result = run_pack(
                cli,
                root,
                &entry,
                &[
                    "--template",
                    template.to_str().unwrap(),
                    "-o",
                    output.to_str().unwrap(),
                ],
            );
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            fs::read(output).unwrap()
        };

        let template = fake_template(&root.join("runtime"), env!("CARGO_PKG_VERSION"));
        let original = fs::read(&template).unwrap();
        let expected = pack(&template, &root.join("reference"));
        let existing = root.join("existing");
        fs::write(&existing, vec![0; expected.len() + 4096]).unwrap();
        assert_eq!(pack(&template, &existing), expected);

        for alias in ["same", "hard", "sym"] {
            let template = fake_template(
                &root.join(format!("runtime-{alias}")),
                env!("CARGO_PKG_VERSION"),
            );
            let output = root.join(alias);
            let output = match alias {
                "hard" => {
                    fs::hard_link(&template, &output).unwrap();
                    output
                }
                "sym" => {
                    std::os::unix::fs::symlink(&template, &output).unwrap();
                    output
                }
                _ => template.clone(),
            };
            assert_eq!(pack(&template, &output), expected, "{alias}");
            assert_eq!(fs::read(&template).unwrap(), expected, "{alias}");
            if alias == "sym" {
                assert_eq!(fs::read_link(&output).unwrap(), template);
            }
        }
        assert_eq!(fs::read(&template).unwrap(), original);
    }

    #[test]
    fn cjs_top_level_return_can_be_packed() {
        let directory = TempDir::new("cjs-top-level-return");
        let entry = directory.path().join("main.cjs");
        let output = directory.path().join("packed-app");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let source = "return;\nmodule.exports = 'after return';\n";
        fs::write(&entry, source).expect("write CJS entry");

        let mut command = Command::new(cli);
        command
            .current_dir(directory.path())
            .env("THINPACK_CACHE", directory.path().join("cache"))
            .args(["pack"])
            .arg(&entry)
            .arg("--template")
            .arg(&template)
            .arg("--output")
            .arg(&output);
        let result = run_with_timeout(&mut command);
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.entry, "/app/main.cjs");
        let entry = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path == "/app/main.cjs")
            .expect("packed CJS entry");
        assert_eq!(pack.slice_of(entry), Some(source.as_bytes()));
    }

    #[test]
    fn esm_syntax_in_an_explicit_commonjs_entry_fails_during_packing() {
        let directory = TempDir::new("esm-syntax-in-commonjs");
        let entry = directory.path().join("main.js");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "esm-bundle", "type": "commonjs" }"#,
        )
        .expect("write an explicit CommonJS package manifest");
        fs::write(
            &entry,
            "import { createRequire } from 'node:module';\n\
             const require = createRequire(import.meta.url);\n",
        )
        .expect("write ESM entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(
            !result.status.success(),
            "packed a CommonJS entry that uses ES module syntax"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("main.js: uses ES module syntax but is loaded as CommonJS"),
            "{error}"
        );
        assert!(error.contains("rename it to .mjs"), "{error}");
        assert!(error.contains("add \"type\": \"module\""), "{error}");
        assert!(
            error.contains("The analyzer does not run loader hooks"),
            "{error}"
        );
    }

    #[test]
    fn a_js_entry_in_a_module_package_analyzes_as_esm() {
        let directory = TempDir::new("esm-entry-in-module-package");
        let entry = directory.path().join("main.js");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { sep } from 'node:path';\nconsole.log(sep);\n",
        )
        .expect("write ESM entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(
            result.status.success(),
            "rejected a JS entry in a module package:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        assert!(
            listed.lines().any(|line| line.starts_with("path ")),
            "{listed}"
        );
    }

    #[test]
    fn a_dependency_resolved_above_the_project_root_fails_packing() {
        let directory = TempDir::new("hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('hoisted');\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            !result.status.success(),
            "packed a dependency the artifact cannot resolve"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");
        assert!(
            !output.exists(),
            "pack wrote an executable that cannot load its dependency"
        );
    }

    #[test]
    fn a_guarded_dependency_above_the_project_root_is_left_out() {
        let directory = TempDir::new("guarded-hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "try { require('hoisted'); } catch {}\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional module resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("hoisted")),
            "packed an unreachable optional module: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_optional_dependency_above_the_project_root_is_left_out() {
        let directory = TempDir::new("optional-hoisted-dependency");
        let project = directory.path().join("project");
        fs::create_dir(&project).expect("create project directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "app", "optionalDependencies": { "hoisted": "1" } }"#,
        )
        .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('hoisted');\n").expect("write entry");
        let dependency = directory.path().join("node_modules/hoisted");
        fs::create_dir_all(&dependency).expect("create hoisted dependency");
        fs::write(dependency.join("index.js"), "module.exports = 1;\n")
            .expect("write hoisted module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional module resolves outside the project root"),
            "{error}"
        );
        assert!(error.contains("hoisted/index.js"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("hoisted")),
            "packed an unreachable optional module: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn require_resolve_keeps_a_non_javascript_asset_without_parsing_it() {
        let directory = TempDir::new("resolve-only-asset");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "console.log(require.resolve('./tool').endsWith('/tool'));\n",
        )
        .expect("write entry");
        let tool = b"#!/usr/bin/env bash\nset -e\necho never-run\n";
        fs::write(directory.path().join("tool"), tool).expect("write shell asset");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let asset = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path == "/app/tool")
            .expect("the resolve-only target is in the payload");
        assert_eq!(pack.slice_of(asset), Some(tool.as_slice()));
    }

    #[test]
    fn requiring_a_resolve_only_asset_still_fails_during_packing() {
        let directory = TempDir::new("required-resolve-only-asset");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "console.log(require.resolve('./tool'));\nrequire('./tool');\n",
        )
        .expect("write entry");
        fs::write(
            directory.path().join("tool"),
            "#!/usr/bin/env bash\nset -e\necho never-run\n",
        )
        .expect("write shell asset");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            !result.status.success(),
            "packed a shell asset that the app requires"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("/tool:"), "{error}");
        assert!(!output.exists(), "pack wrote an executable it cannot run");
    }

    #[test]
    fn a_missing_resolve_only_target_packs_with_a_warning() {
        let directory = TempDir::new("missing-resolve-only-target");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(&entry, "console.log(require.resolve('./missing.js'));\n").expect("write entry");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("resolve-only target `./missing.js` is missing"),
            "{error}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/main.cjs"),
            "{:?}",
            pack.manifest.files
        );
        assert!(
            pack.manifest
                .files
                .iter()
                .all(|file| file.path != "/app/missing.js"),
            "{:?}",
            pack.manifest.files
        );
    }

    #[test]
    fn a_strict_pack_refuses_an_unproven_object_require_target() {
        for (name, source) in [
            (
                "constant-provenance-duplicate",
                "const paths = { entry: './old.cjs', entry: './needed.cjs' };\nconsole.log(require(paths.entry));\n",
            ),
            (
                "constant-provenance-alias",
                "const paths = { entry: './old.cjs' };\nconst alias = paths;\nalias.entry = './needed.cjs';\nconsole.log(require(paths.entry));\n",
            ),
        ] {
            let directory = TempDir::new(name);
            fs::write(
                directory.path().join("package.json"),
                r#"{ "name": "app", "type": "commonjs" }"#,
            )
            .expect("write package manifest");
            let entry = directory.path().join("main.cjs");
            fs::write(&entry, source).expect("write entry");
            fs::write(
                directory.path().join("old.cjs"),
                "module.exports = 'old';\n",
            )
            .expect("write old target");
            fs::write(
                directory.path().join("needed.cjs"),
                "module.exports = 'needed';\n",
            )
            .expect("write needed target");
            let template = fake_template(
                &directory.path().join("thinpack-rt"),
                env!("CARGO_PKG_VERSION"),
            );
            let output = directory.path().join("packed-app");
            let result = run_pack(
                Path::new(env!("CARGO_BIN_EXE_thinpack")),
                directory.path(),
                &entry,
                &[
                    "--strict",
                    "--template",
                    template.to_str().expect("template path is UTF-8"),
                    "--output",
                    output.to_str().expect("output path is UTF-8"),
                ],
            );
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{name} packed: {error}");
            assert!(error.contains("non-literal argument"), "{name}: {error}");
            assert!(!output.exists(), "{name} wrote an unprovable pack");
        }
    }

    #[test]
    fn a_missing_dependency_manifest_is_metadata_not_a_pack_failure() {
        let directory = TempDir::new("dependency-manifest");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "try { throw new Error('config'); } catch { const pkg = require('missing-peer/package.json'); console.log(pkg.version); }\n",
        )
        .expect("write entry");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional dependency `missing-peer/package.json` is missing"),
            "{error}"
        );

        fs::write(&entry, "require('./missing.json');\n").expect("write relative entry");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
            ],
        );
        assert!(
            !result.status.success(),
            "a missing relative manifest was treated as optional"
        );
    }

    #[test]
    fn a_resolved_package_manifest_packs_its_declared_bin() {
        let directory = TempDir::new("package-bin");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const path = require('node:path');\n             const cli = { package: 'tool', binName: 'tool' };\n             const run = (options) => {\n               const manifest = require.resolve(`${options.package}/package.json`);\n               const pkg = require(manifest);\n               require(path.resolve(path.dirname(manifest), pkg.bin[options.binName]));\n             };\n             run(cli);\n",
        )
        .expect("write launcher entry");
        let package = directory.path().join("node_modules/tool");
        fs::create_dir_all(package.join("bin")).expect("create dependency");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "bin": { "tool": "./bin/tool.js", "other": "./bin/other.js" } }"#,
        )
        .expect("write dependency manifest");
        fs::write(
            package.join("bin/tool.js"),
            "module.exports = require('./helper');\n",
        )
        .expect("write declared bin");
        fs::write(package.join("bin/helper.js"), "module.exports = 42;\n")
            .expect("write bin dependency");
        fs::write(package.join("bin/other.js"), "module.exports = 'other';\n")
            .expect("write unselected bin");
        fs::write(package.join("unused.js"), "module.exports = 0;\n")
            .expect("write unused package file");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for expected in [
            "/app/node_modules/tool/package.json",
            "/app/node_modules/tool/bin/tool.js",
            "/app/node_modules/tool/bin/helper.js",
        ] {
            assert!(files.contains(&expected), "missing {expected}: {files:?}");
        }
        assert!(
            !files.contains(&"/app/node_modules/tool/bin/other.js"),
            "packed an unselected bin: {files:?}"
        );
        assert!(
            !files.contains(&"/app/node_modules/tool/unused.js"),
            "packed an undeclared package file: {files:?}"
        );
    }

    #[test]
    fn a_package_manifest_resolved_for_its_version_packs_no_bins() {
        let directory = TempDir::new("manifest-version");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst manifest = require.resolve('tool/package.json');\nconsole.log(JSON.parse(fs.readFileSync(manifest, 'utf8')).version);\n",
        )
        .expect("write entry");
        let package = directory.path().join("node_modules/tool");
        fs::create_dir_all(package.join("bin")).expect("create dependency");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "tool", "version": "1.2.3", "bin": { "tool": "./bin/tool.js" } }"#,
        )
        .expect("write dependency manifest");
        fs::write(package.join("bin/tool.js"), "module.exports = 42;\n")
            .expect("write declared bin");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .all(|file| !file.path.starts_with("/app/node_modules/tool/bin/")),
            "packed a bin for a version-only manifest resolve: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_typeless_js_file_with_esm_syntax_is_packed_as_esm() {
        let directory = TempDir::new("detect-module");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "export const answer = 42;\nconsole.log(answer);\n")
            .expect("write ESM entry without a package type");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("without \"type\""), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let format = pack
            .manifest
            .formats
            .iter()
            .find(|record| record.path == "/app/main.js")
            .expect("the detected format is recorded");
        assert_eq!(format.format, thinpack_resolve::Format::Esm);
    }

    #[test]
    fn typescript_is_stripped_into_the_payload() {
        let directory = TempDir::new("typescript");
        let entry = directory.path().join("main.ts");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { greet } from './helper.ts';\n\
             const name: string = 'world';\n\
             console.log(greet(name));\n",
        )
        .expect("write TypeScript entry");
        fs::write(
            directory.path().join("helper.ts"),
            "export function greet(name: string): string {\n\
             \x20 return `hello ${name}`;\n\
             }\n",
        )
        .expect("write TypeScript helper");
        fs::write(
            directory.path().join("types.d.ts"),
            "declare const answer: number;\n",
        )
        .expect("write declaration file");
        fs::create_dir_all(directory.path().join("node_modules/pkg"))
            .expect("create installed package");
        fs::write(
            directory.path().join("node_modules/pkg/types.d.ts"),
            "declare const installed: number;\n",
        )
        .expect("write installed declaration file");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--include",
                "types.d.ts",
                "--include",
                "node_modules/pkg/types.d.ts",
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let contents = |path: &str| {
            let file = pack
                .manifest
                .files
                .iter()
                .find(|file| file.path == path)
                .unwrap_or_else(|| panic!("{path} is packed"));
            std::str::from_utf8(pack.slice_of(file).expect("the file has contents"))
                .expect("packed JavaScript is UTF-8")
        };

        assert_eq!(pack.manifest.entry, "/app/main.ts");
        assert!(!contents("/app/main.ts").contains(": string"));
        assert!(contents("/app/main.ts").contains("greet(name)"));
        assert!(!contents("/app/helper.ts").contains(": string"));
        assert!(contents("/app/helper.ts").contains("return `hello ${name}`;"));
        // Declaration files are data the app may read, not modules: keep them
        // byte for byte even though their last extension is TypeScript.
        assert_eq!(
            contents("/app/types.d.ts"),
            "declare const answer: number;\n"
        );
        assert_eq!(
            contents("/app/node_modules/pkg/types.d.ts"),
            "declare const installed: number;\n"
        );
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/package.json"),
            "the package scope is packed"
        );
    }

    #[test]
    fn overlapping_include_roots_keep_the_entry_capabilities() {
        let directory = TempDir::new("overlapping-includes");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "try { require('./src/shared.js'); } catch {}\nrequire('./src/app.js');\n",
        )
        .expect("write entry");
        let source = directory.path().join("src");
        fs::create_dir(&source).expect("create include directory");
        fs::write(
            source.join("shared.js"),
            "module.exports = require('node:path');\n",
        )
        .expect("write shared module");
        fs::write(
            source.join("app.js"),
            "module.exports = require('node:fs');\n",
        )
        .expect("write app module");
        fs::write(source.join("notes.txt"), "payload data\n").expect("write data file");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let entry_only = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
        assert!(
            entry_only.status.success(),
            "entry-only analysis failed:\n{}",
            String::from_utf8_lossy(&entry_only.stderr)
        );
        let included = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--list-capabilities", "--include", "src"],
        );
        assert!(
            included.status.success(),
            "analysis with overlapping include roots failed:\n{}",
            String::from_utf8_lossy(&included.stderr)
        );
        assert_eq!(entry_only.stdout, included.stdout);
    }

    #[test]
    fn typescript_in_node_modules_fails_packing() {
        let directory = TempDir::new("typescript-node-modules");
        let entry = directory.path().join("main.ts");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "type": "module" }"#,
        )
        .expect("write package manifest");
        fs::write(
            &entry,
            "import { greet } from 'dep';\nconsole.log(greet('world'));\n",
        )
        .expect("write TypeScript entry");
        let dependency = directory.path().join("node_modules/dep");
        fs::create_dir_all(&dependency).expect("create installed dependency");
        fs::write(
            dependency.join("package.json"),
            r#"{ "name": "dep", "type": "module", "exports": "./index.ts" }"#,
        )
        .expect("write dependency manifest");
        fs::write(
            dependency.join("index.ts"),
            "export const greet = (name: string): string => `hello ${name}`;\n",
        )
        .expect("write dependency source");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            !result.status.success(),
            "packed TypeScript from node_modules"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("node_modules/dep/index.ts"), "{error}");
        assert!(
            error.contains("ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING"),
            "{error}"
        );
        assert!(
            !output.exists(),
            "pack wrote an executable from TypeScript under node_modules"
        );
    }

    #[test]
    fn typescript_transform_only_syntax_fails_packing() {
        let directory = TempDir::new("typescript-enum");
        let entry = directory.path().join("main.ts");
        fs::write(&entry, "enum Mode { A }\nconsole.log(Mode.A);\n").expect("write TS entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities"],
        );
        assert!(!result.status.success(), "packed a TypeScript enum");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("main.ts: 1:1: TypeScript enum is not supported in strip-only mode"),
            "{error}"
        );
    }

    #[test]
    fn an_allowed_missing_package_packs_with_a_warning() {
        let directory = TempDir::new("allow-missing");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "require('spdy');\n").expect("write entry requiring a missing package");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let blocked = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(!blocked.status.success(), "packed an unresolved package");

        let allowed = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--allow-missing",
                "spdy",
            ],
        );
        assert!(
            allowed.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        let error = String::from_utf8_lossy(&allowed.stderr);
        assert!(error.contains("excluded by --allow-missing"), "{error}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("spdy")),
            "packed an excluded package"
        );
    }

    #[test]
    fn a_guarded_import_with_a_missing_static_dependency_packs() {
        let directory = TempDir::new("guarded-missing-dependency");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "optional-feature", "type": "module" }"#,
        )
        .expect("write package manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(
            &entry,
            "try {\n  await import('./feature.mjs');\n} catch (error) {\n  if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error;\n  console.log('optional feature unavailable');\n}\n",
        )
        .expect("write entry importing an optional feature");
        fs::write(
            directory.path().join("feature.mjs"),
            "import 'optional-package-not-installed';\n",
        )
        .expect("write feature with a missing static dependency");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("optional dependency `optional-package-not-installed` is missing"),
            "{error}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/feature.mjs"),
            "left out the handled feature: {:?}",
            pack.manifest.files
        );
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("optional-package-not-installed")),
            "packed the missing package"
        );
    }

    #[test]
    fn a_dirname_relative_asset_is_packed() {
        let directory = TempDir::new("static-asset");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, 'data.css'), 'utf8');\n",
        )
        .expect("write entry reading a sibling asset");
        fs::write(directory.path().join("data.css"), "body {}\n").expect("write the asset");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/data.css"),
            "asset was not packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn relative_module_url_assets_are_packed() {
        let directory = TempDir::new("module-url-assets");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "module-url-assets", "type": "module" }"#,
        )
        .expect("write package manifest");
        let cases = directory.path().join("cases");
        fs::create_dir(&cases).expect("create cases directory");
        let entry = cases.join("url.mjs");
        fs::write(
            &entry,
            r"
import fs, { readFileSync as read } from 'node:fs';

fs.readFileSync(new URL('./direct.json', import.meta.url), 'utf8');
const aliased = new URL('./aliased.json', import.meta.url);
read(aliased, 'utf8');
",
        )
        .expect("write entry reading module URL assets");
        fs::write(cases.join("direct.json"), "{\"direct\":true}\n").expect("write direct asset");
        fs::write(cases.join("aliased.json"), "{\"aliased\":true}\n").expect("write aliased asset");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        for expected in ["/app/cases/direct.json", "/app/cases/aliased.json"] {
            assert!(files.contains(&expected), "{expected} missing: {files:?}");
        }
    }

    #[test]
    fn a_named_worker_url_packs_the_worker_and_ignores_a_writable_url() {
        let directory = TempDir::new("named-worker-url");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "worker-app", "private": true }"#,
        )
        .expect("write project manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(
            &entry,
            r"
import { Worker } from 'node:worker_threads';
import { URL } from 'node:url';

new Worker(new URL('./worker.mjs', import.meta.url), { type: 'module' });
new Worker(new URL('./eval.mjs', import.meta.url), { eval: true });
",
        )
        .expect("write entry starting workers");
        fs::write(
            directory.path().join("control.mjs"),
            r"
import { Worker } from 'node:worker_threads';

globalThis.URL = function (_, base) { return base; };
new Worker(new URL('./not-used.mjs', import.meta.url));
",
        )
        .expect("write the writable-URL control");
        fs::write(
            directory.path().join("worker.mjs"),
            "import { helper } from './helper.mjs';\nconsole.log(helper);\n",
        )
        .expect("write the worker");
        fs::write(
            directory.path().join("helper.mjs"),
            "export const helper = 1;\n",
        )
        .expect("write the worker dependency");
        fs::write(
            directory.path().join("eval.mjs"),
            "export const evaluated = 1;\n",
        )
        .expect("write the eval decoy");
        // Only a followed worker file would be parsed; this one must stay unread.
        fs::write(
            directory.path().join("not-used.mjs"),
            "this is not JavaScript\n",
        )
        .expect("write the malformed decoy");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--strict",
                "--include",
                "control.mjs",
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let files = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        for expected in [
            "/app/main.mjs",
            "/app/control.mjs",
            "/app/worker.mjs",
            "/app/helper.mjs",
        ] {
            assert!(files.contains(&expected), "{expected} missing: {files:?}");
        }
        for decoy in ["/app/eval.mjs", "/app/not-used.mjs"] {
            assert!(!files.contains(&decoy), "{decoy} packed: {files:?}");
        }
    }

    #[test]
    fn a_resolved_require_and_bounded_command_directory_are_packed() {
        let directory = TempDir::new("resolved-require");
        let entry = directory.path().join("bin/main.js");
        fs::create_dir_all(directory.path().join("bin")).expect("create bin directory");
        fs::create_dir_all(directory.path().join("lib/cli")).expect("create cli directory");
        fs::create_dir_all(directory.path().join("lib/commands"))
            .expect("create commands directory");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "app", "private": true }"#,
        )
        .expect("write project manifest");
        fs::write(&entry, "require('../lib/cli.js')(process.argv[2]);\n").expect("write entry");
        fs::write(
            directory.path().join("lib/cli.js"),
            "const path = require('node:path');\nconst entry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = (command) => require(entry)(command);\n",
        )
        .expect("write the resolved require");
        fs::write(
            directory.path().join("lib/cli/entry.js"),
            "module.exports = (command) => require('../npm.js').run(command);\n",
        )
        .expect("write the resolved target");
        fs::write(
            directory.path().join("lib/npm.js"),
            "module.exports.run = (command) => require(`./commands/${command}.js`)();\n",
        )
        .expect("write the bounded dispatcher");
        fs::write(
            directory.path().join("lib/commands/pkg.js"),
            "module.exports = () => console.log('pkg');\n",
        )
        .expect("write the pkg command");
        fs::write(
            directory.path().join("lib/commands/get.js"),
            "module.exports = () => console.log('get');\n",
        )
        .expect("write the get command");
        fs::write(
            directory.path().join("lib/commands/README.md"),
            "not a command module\n",
        )
        .expect("write a non-matching sibling");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("non-literal"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        for path in [
            "/app/lib/cli/entry.js",
            "/app/lib/commands/pkg.js",
            "/app/lib/commands/get.js",
        ] {
            assert!(
                pack.manifest.files.iter().any(|file| file.path == path),
                "{path} was not packed: {:?}",
                pack.manifest
                    .files
                    .iter()
                    .map(|file| &file.path)
                    .collect::<Vec<_>>()
            );
        }
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/commands/README.md"),
            "packed a file outside the literal suffix"
        );
    }

    #[test]
    fn a_joined_asset_with_a_leading_slash_stays_under_dirname() {
        let directory = TempDir::new("leading-slash-asset");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("nested/public")).expect("create nested project");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("nested/main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst path = require('node:path');\nconsole.log(fs.readFileSync(path.join(__dirname, '/public/style.css'), 'utf8').trim());\n",
        )
        .expect("write entry reading a nested asset");
        fs::write(project.join("nested/public/style.css"), "body {}\n").expect("write the asset");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("static asset"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/nested/public/style.css"),
            "asset was not packed: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_dirname_scanned_directory_is_packed() {
        let directory = TempDir::new("scanned-directory");
        fs::write(
            directory.path().join("package.json"),
            r#"{ "name": "scanned-directory" }"#,
        )
        .expect("write the project manifest");
        let entry = directory.path().join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconst dir = __dirname + '/plugins';\nconsole.log(fs.readdirSync(dir).map(file => require(dir + '/' + file))[0]);\n",
        )
        .expect("write entry scanning a sibling directory");
        fs::create_dir_all(directory.path().join("plugins/nested"))
            .expect("create the scanned directory");
        fs::create_dir_all(directory.path().join("extra")).expect("create the second directory");
        fs::write(
            directory.path().join("plugins/plugin.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = path.join(__dirname, '../extra');\nmodule.exports = fs.readdirSync(dir).map(file => require(dir + '/' + file))[0];\n",
        )
        .expect("write a plugin module that scans another directory");
        fs::write(
            directory.path().join("plugins/nested/helper.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write a nested plugin module");
        fs::write(
            directory.path().join("extra/helper.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write a module in the second scanned directory");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(paths.contains(&"/app/plugins/plugin.cjs"), "{paths:?}");
        assert!(
            paths.contains(&"/app/plugins/nested/helper.cjs"),
            "{paths:?}"
        );
        assert!(paths.contains(&"/app/extra/helper.cjs"), "{paths:?}");
    }

    #[test]
    fn a_scanned_dependency_template_is_packed_as_data() {
        let directory = TempDir::new("scanned-dependency-data");
        let project = directory.path().join("project");
        let package = project.join("node_modules/dep");
        fs::create_dir_all(package.join("templates/starter"))
            .expect("create the template directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('dep');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "dep", "main": "index.cjs" }"#,
        )
        .expect("write the dependency manifest");
        fs::write(
            package.join("index.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nmodule.exports = fs.readdirSync(path.join(__dirname, 'templates'));\n",
        )
        .expect("write the dependency entry");
        fs::write(
            package.join("templates/starter/package.json"),
            r#"{ "name": "starter" }"#,
        )
        .expect("write the template manifest");
        let template_source = "require('template-only-package');\n";
        fs::write(package.join("templates/starter/index.cjs"), template_source)
            .expect("write the template module");
        fs::write(package.join("templates/starter/README.md"), "template\n")
            .expect("write the template readme");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "pack failed:\n{stderr}");
        assert!(!stderr.contains("template-only-package"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        for path in [
            "/app/node_modules/dep/templates/starter/index.cjs",
            "/app/node_modules/dep/templates/starter/package.json",
            "/app/node_modules/dep/templates/starter/README.md",
        ] {
            assert!(paths.contains(&path), "{path} was not packed: {paths:?}");
        }
        let data = pack
            .manifest
            .files
            .iter()
            .find(|file| file.path.ends_with("/templates/starter/index.cjs"))
            .expect("the template module is packed");
        assert_eq!(pack.slice_of(data), Some(template_source.as_bytes()));
    }

    #[test]
    fn a_scanned_dependency_plugin_is_still_analyzed() {
        let directory = TempDir::new("scanned-dependency-module");
        let project = directory.path().join("project");
        let package = project.join("node_modules/dep");
        fs::create_dir_all(package.join("plugins/starter")).expect("create the plugin directory");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(&entry, "require('dep');\n").expect("write the entry");
        fs::write(
            package.join("package.json"),
            r#"{ "name": "dep", "main": "index.cjs" }"#,
        )
        .expect("write the dependency manifest");
        fs::write(
            package.join("index.cjs"),
            "const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = path.join(__dirname, 'plugins');\nfor (const name of fs.readdirSync(dir)) require(dir + '/' + name);\n",
        )
        .expect("write the dependency entry");
        fs::write(
            package.join("plugins/starter/package.json"),
            r#"{ "name": "starter" }"#,
        )
        .expect("write the plugin manifest");
        fs::write(
            package.join("plugins/starter/index.cjs"),
            "require('template-only-package');\n",
        )
        .expect("write the plugin module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "pack succeeded:\n{stderr}");
        assert!(stderr.contains("template-only-package"), "{stderr}");
        assert!(stderr.contains("cannot resolve"), "{stderr}");
    }

    #[test]
    fn a_computed_module_load_packs_only_its_literal_extension() {
        let directory = TempDir::new("computed-module-directory");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("lib/formatters")).expect("create formatter directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "app", "type": "commonjs" }"#,
        )
        .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(
            &entry,
            "const path = require('node:path');\n\
             const { pathToFileURL } = require('node:url');\n\
             async function load(name) {\n\
               let formatterPath = path.resolve(process.cwd(), name);\n\
               formatterPath = path.resolve(__dirname, 'lib', 'formatters', `${name}.js`);\n\
               return import(pathToFileURL(formatterPath));\n\
             }\n\
             console.log(load);\n",
        )
        .expect("write entry loading a computed formatter path");
        fs::write(
            project.join("lib/formatters/stylish.js"),
            "module.exports = () => '';\n",
        )
        .expect("write shipped formatter");
        fs::write(project.join("lib/formatters/meta.json"), "[]\n")
            .expect("write formatter metadata");
        fs::write(project.join("lib/formatters/notes.txt"), "not a module\n")
            .expect("write unrelated file");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!stderr.contains("non-literal argument"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(
            paths.contains(&"/app/lib/formatters/stylish.js"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"/app/lib/formatters/meta.json"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"/app/lib/formatters/notes.txt"),
            "{paths:?}"
        );
    }

    #[test]
    fn a_scanned_directory_above_the_project_root_is_left_out() {
        let directory = TempDir::new("scanned-outside");
        let project = directory.path().join("project");
        fs::create_dir_all(&project).expect("create the project");
        fs::create_dir(directory.path().join("external")).expect("create the outside directory");
        fs::write(
            project.join("package.json"),
            r#"{ "name": "scanned-outside" }"#,
        )
        .expect("write the project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\nconsole.log(fs.readdirSync(__dirname + '/../external'));\n",
        )
        .expect("write entry scanning an outside directory");
        fs::write(
            directory.path().join("external/plugin.cjs"),
            "module.exports = 42;\n",
        )
        .expect("write the outside module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("is outside the project root"), "{stderr}");

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path.contains("external")),
            "outside module was packed"
        );
    }

    #[test]
    fn a_scanned_root_or_unrelated_readdir_is_left_out() {
        let directory = TempDir::new("scanned-bounded");
        let project = directory.path().join("project");
        for path in ["plugins", "lookalike", "vendor", "node_modules/dep"] {
            fs::create_dir_all(project.join(path)).expect("create fixture directory");
        }
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.cjs");
        fs::write(
            &entry,
            "const fs = require('node:fs');\n\
             const scanner = { readdirSync: () => [] };\n\
             scanner.readdirSync(__dirname + '/lookalike');\n\
             fs.readdirSync(__dirname);\n\
             fs.readdirSync(__dirname + '/node_modules');\n\
             fs.readdirSync(__dirname + '/vendor');\n\
             console.log(fs.readdirSync(__dirname + '/plugins'));\n",
        )
        .expect("write entry scanning several directories");
        for (path, source) in [
            ("plugins/plugin.cjs", "module.exports = 42;\n"),
            ("root-only.cjs", "module.exports = 'root';\n"),
            ("lookalike/lookalike.cjs", "module.exports = 'lookalike';\n"),
            ("vendor/package.json", r#"{ "name": "vendor" }"#),
            ("vendor/extra.cjs", "module.exports = 'vendor';\n"),
            ("node_modules/dep/index.js", "module.exports = 'dep';\n"),
        ] {
            fs::write(project.join(path), source).expect("write fixture file");
        }

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            &project,
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("is the project root, a package root, node_modules, or a symlink"),
            "{stderr}"
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        let paths: Vec<&str> = pack
            .manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(paths.contains(&"/app/plugins/plugin.cjs"), "{paths:?}");
        for path in [
            "/app/root-only.cjs",
            "/app/lookalike/lookalike.cjs",
            "/app/vendor/extra.cjs",
            "/app/node_modules/dep/index.js",
        ] {
            assert!(!paths.contains(&path), "{path} was packed: {paths:?}");
        }
    }

    #[test]
    fn custom_conditions_select_the_export_target() {
        let directory = TempDir::new("custom-conditions");
        let project = directory.path().join("project");
        fs::create_dir_all(project.join("node_modules/pkg")).expect("create package");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.js");
        fs::write(&entry, "require('pkg');\n").expect("write entry");
        fs::write(
            project.join("node_modules/pkg/package.json"),
            r#"{ "exports": { ".": { "custom": "./custom.js", "default": "./default.js" } } }"#,
        )
        .expect("write package exports");
        fs::write(
            project.join("node_modules/pkg/custom.js"),
            "module.exports = 'custom';\n",
        )
        .expect("write custom target");
        fs::write(
            project.join("node_modules/pkg/default.js"),
            "module.exports = 'default';\n",
        )
        .expect("write default target");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
                "--conditions",
                "custom",
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert_eq!(pack.manifest.conditions, vec!["custom".to_owned()]);
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/pkg/custom.js"),
            "{:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
        assert!(
            !pack
                .manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/pkg/default.js"),
            "packed the default condition"
        );
    }

    #[test]
    fn a_symlinked_package_manifest_is_packed() {
        let directory = TempDir::new("symlinked-package-manifest");
        let project = directory.path().join("project");
        let package = directory.path().join("packages/linked");
        fs::create_dir_all(&project).expect("create project directory");
        fs::create_dir_all(&package).expect("create linked package");
        fs::write(project.join("package.json"), r#"{ "name": "app" }"#)
            .expect("write project manifest");
        let entry = project.join("main.mjs");
        fs::write(&entry, "import 'linked';\n").expect("write ESM entry");
        fs::write(package.join("package.json"), r#"{ "type": "module" }"#)
            .expect("write linked manifest");
        fs::write(package.join("index.js"), "export const value = 1;\n")
            .expect("write linked module");
        fs::create_dir(project.join("node_modules")).expect("create node_modules");
        std::os::unix::fs::symlink(&package, project.join("node_modules/linked"))
            .expect("link the package into node_modules");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/node_modules/linked/package.json"),
            "missing linked manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_directory_manifest_with_an_escaping_main_is_packed() {
        let directory = TempDir::new("escaping-directory-main");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "require('./lib');\n").expect("write entry");
        fs::create_dir(directory.path().join("lib")).expect("create lib");
        fs::write(
            directory.path().join("lib/package.json"),
            r#"{ "main": "../shared/entry.js" }"#,
        )
        .expect("write directory manifest");
        fs::create_dir(directory.path().join("shared")).expect("create shared");
        fs::write(
            directory.path().join("shared/entry.js"),
            "module.exports = 1;\n",
        )
        .expect("write main module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/package.json"),
            "missing directory manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_nested_target_manifest_is_packed() {
        let directory = TempDir::new("nested-target-manifest");
        let entry = directory.path().join("main.mjs");
        fs::write(&entry, "import './lib/target/x.js';\n").expect("write ESM entry");
        let nested = directory.path().join("lib/target");
        fs::create_dir_all(&nested).expect("create nested target directory");
        fs::write(nested.join("package.json"), r#"{ "type": "module" }"#)
            .expect("write nested manifest");
        fs::write(nested.join("x.js"), "export const x = 1;\n").expect("write ESM module");

        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let pack = thinpack_pack::read_from_executable(&output)
            .expect("read packed executable")
            .expect("packed payload");
        assert!(
            pack.manifest
                .files
                .iter()
                .any(|file| file.path == "/app/lib/target/package.json"),
            "missing nested manifest: {:?}",
            pack.manifest
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn finite_conditional_require_is_complete_in_strict_mode() {
        let directory = TempDir::new("finite-conditional-require");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            r"
const loadBuiltin = require;
const networkModule = 'node:dns';
module.exports = function loadSystemModule(networkEnabled) {
  var selected = networkEnabled ? networkModule : 'node:os';
  return loadBuiltin(selected);
};
",
        )
        .expect("write conditional require entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities", "--strict"],
        );
        assert!(
            result.status.success(),
            "strict capability listing failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        assert!(
            listed.lines().any(|line| line.starts_with("dns ")),
            "{listed}"
        );
        assert!(
            listed.lines().any(|line| line.starts_with("os ")),
            "{listed}"
        );
        assert!(
            !String::from_utf8_lossy(&result.stderr).contains("non-literal argument"),
            "unexpected warning: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn truly_dynamic_require_remains_a_strict_error() {
        let directory = TempDir::new("dynamic-require-strict");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const selected = process.argv[2];\nrequire(selected);\n",
        )
        .expect("write dynamic require entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--list-capabilities", "--strict"],
        );
        assert!(
            !result.status.success(),
            "dynamic require passed strict mode"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("non-literal argument cannot be analyzed"),
            "{error}"
        );
        assert!(
            error.contains("--strict turns this warning into an error"),
            "{error}"
        );
    }

    #[test]
    fn dgram_is_a_selectable_capability() {
        let directory = TempDir::new("dgram-capability");
        let entry = directory.path().join("main.js");
        fs::write(
            &entry,
            "const dgram = require('dgram');\nconsole.log(typeof dgram.createSocket);\n",
        )
        .expect("write entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let listed = run_pack(cli, directory.path(), &entry, &["--list-capabilities"]);
        assert!(
            listed.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let output = String::from_utf8_lossy(&listed.stdout);
        assert!(
            output.lines().any(|line| line.starts_with("dgram ")),
            "missing dgram:\n{output}"
        );

        let removed = run_pack(
            cli,
            directory.path(),
            &entry,
            &["--list-capabilities", "--without", "dgram"],
        );
        assert!(!removed.status.success(), "removed a required capability");
        let error = String::from_utf8_lossy(&removed.stderr);
        assert!(error.contains("cannot remove `dgram`"), "{error}");
        assert!(error.contains("main.js"), "{error}");
    }

    #[test]
    fn comma_delimited_with_accumulates_capabilities() {
        let directory = TempDir::new("comma-with");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--with",
                "zlib,os",
                "--with",
                "vm,worker_threads",
                "--with",
                "async_hooks",
            ],
        );
        assert!(
            result.status.success(),
            "capability listing failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let listed = String::from_utf8_lossy(&result.stdout);
        for module in ["zlib", "os", "vm", "worker_threads", "async_hooks"] {
            assert!(
                listed
                    .lines()
                    .any(|line| line.starts_with(&format!("{module} "))),
                "missing {module}:\n{listed}"
            );
        }
    }

    #[test]
    fn comma_delimited_overrides_report_unknown_and_empty_names() {
        let directory = TempDir::new("comma-override-diagnostics");
        let entry = directory.path().join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let cli = Path::new(env!("CARGO_BIN_EXE_thinpack"));

        let unknown_with = run_pack(
            cli,
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--with",
                "dns,unknown_with_module",
                "--with",
                "os",
            ],
        );
        assert!(!unknown_with.status.success());
        let error = String::from_utf8_lossy(&unknown_with.stderr);
        assert!(
            error.contains("unknown module") && error.contains("unknown_with_module"),
            "{error}"
        );
        assert!(!error.contains("dns,unknown_with_module"), "{error}");
        assert!(error.contains("thinpack capabilities"), "{error}");

        let unknown_without = run_pack(
            cli,
            directory.path(),
            &entry,
            &[
                "--list-capabilities",
                "--without",
                "unknown_without_module,dns",
                "--without",
                "os,ffi",
            ],
        );
        assert!(!unknown_without.status.success());
        let error = String::from_utf8_lossy(&unknown_without.stderr);
        assert!(
            error.contains("unknown module") && error.contains("unknown_without_module"),
            "{error}"
        );
        assert!(!error.contains("unknown_without_module,dns"), "{error}");
        assert!(error.contains("thinpack capabilities"), "{error}");

        for (option, value) in [("--with", "dns,,os"), ("--without", ",dns")] {
            let result = run_pack(
                cli,
                directory.path(),
                &entry,
                &["--list-capabilities", option, value],
            );
            assert!(
                !result.status.success(),
                "accepted empty item in {option} {value}"
            );
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains(option), "{error}");
            assert!(error.contains("empty module name"), "{error}");
            assert!(error.contains(value), "{error}");
        }
    }

    #[test]
    fn capabilities_command_lists_the_cli_catalog() {
        let directory = TempDir::new("capabilities-catalog");
        let result = run_cli(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &["capabilities"],
        );
        assert!(result.status.success());
        let listed = String::from_utf8_lossy(&result.stdout);
        let names: Vec<_> = listed.lines().collect();
        let expected: Vec<_> = thinpack_caps::MODULES
            .iter()
            .map(|module| module.name)
            .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn pack_output_stays_quiet_with_an_explicit_template() {
        let directory = TempDir::new("pack-output");
        let entry = directory.path().join("main.js");
        let output = directory.path().join("packed-app");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(result.status.success(), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        assert!(result.stderr.is_empty(), "{result:?}");
    }

    #[test]
    fn pack_reports_large_payload_progress_on_stderr_only() {
        let directory = TempDir::new("pack-progress");
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").unwrap();
        fs::write(root.join("asset.bin"), vec![0; 1024 * 1024]).unwrap();
        let template = fake_template(&root.join("thinpack-rt"), env!("CARGO_PKG_VERSION"));
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            root,
            &entry,
            &[
                "--template",
                template.to_str().unwrap(),
                "--asset",
                "large=asset.bin",
                "-o",
                "packed-app",
            ],
        );
        assert!(result.status.success(), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(stdout.starts_with("packed 1 files, "), "{stdout}");
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.starts_with("thinpack: compressing "), "{stderr}");
        assert!(!stderr.contains("linking"), "{stderr}");
    }

    #[test]
    fn pack_requires_a_kit_unless_a_template_is_explicit() {
        let directory = TempDir::new("pack-distributed-kit");
        let root = directory.path();
        let cli = copy_cli(&directory);
        let entry = root.join("main.js");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        fake_template(
            &cli.with_file_name("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let result = run_pack(&cli, root, &entry, &[]);
        assert!(!result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cannot open link kit"));

        let kit = cli.with_file_name("link-kit");
        fs::create_dir(&kit).expect("create an incomplete distributed kit");

        let result = run_pack(&cli, root, &entry, &[]);
        assert!(!result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("kit.json"));

        let result = run_pack(&cli, root, &entry, &["--link-kit", "missing"]);
        assert!(!result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cannot open link kit"));

        let template = cli.with_file_name("thinpack-rt");
        let result = run_pack(
            &cli,
            root,
            &entry,
            &["--template", template.to_str().unwrap()],
        );
        assert!(result.status.success(), "{result:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quickjs_darwin_distribution_pack_links_only_the_payload() {
        let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-pack", false);
        assert_eq!(
            fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log"),
            "payload\n",
            "cold QuickJS pack should invoke the linker once with a payload"
        );
        assert!(
            !fixture.link_cache().exists(),
            "cold distribution pack populated the link cache"
        );

        let observed = fs::read(fixture.kit.join("observed-payload"))
            .expect("read payload passed to fake linker");
        assert_eq!(
            fs::read(&fixture.output).expect("read fake linker output"),
            observed,
            "fake linker output differs from the payload input"
        );
        let payload = thinpack_pack::Pack::read(&observed).expect("decode payload");
        assert_eq!(payload.manifest.entry, "/app/main.cjs");
        assert_eq!(
            payload.manifest.template.capabilities_hash,
            fixture.capabilities_hash
        );
        assert_eq!(
            payload.manifest.template.backend,
            thinpack_pack::Backend::QuickJs
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quickjs_darwin_distribution_warm_cache_makes_one_deferred_bare_link() {
        let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-warm-cache", false);
        fixture.assert_warm_cache();
        assert_eq!(
            fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log after warm"),
            "payload\nbare\n",
            "warm-cache should make one deferred bare link"
        );
        assert!(
            fixture.link_cache().join("thinpack-rt").is_file(),
            "warm-cache did not store the standalone runtime"
        );
        fs::remove_dir_all(&fixture.kit).expect("remove distribution kit after warming");
        fixture.assert_warm_cache();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quickjs_darwin_warm_cache_survives_custom_kit_removal_or_relocation() {
        for relocate in [false, true] {
            let fixture = quickjs_darwin_pack_fixture("darwin-quickjs-custom-kit", true);
            assert_eq!(
                fs::read_to_string(fixture.kit.join("link.log")).expect("read linker log"),
                "bare\npayload\n"
            );
            assert!(fixture.link_cache().join("thinpack-rt").is_file());
            let installed = fixture.cli.with_file_name("link-kit");
            if relocate {
                fs::rename(&fixture.kit, fixture.kit.with_file_name("relocated-kit"))
                    .expect("relocate the custom kit");
                write_fake_darwin_kit(
                    &installed,
                    &fixture.kit_id,
                    &darwin_ambient_capabilities(),
                    fixture.capabilities_hash,
                );
            } else {
                fs::remove_dir_all(&fixture.kit).expect("remove the custom kit");
            }
            fixture.assert_warm_cache();
            assert!(
                !installed.join("link.log").exists(),
                "warm-cache relinked a runtime already cached by the custom kit"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_darwin_kit_does_not_invoke_its_linker() {
        let directory = TempDir::new("darwin-invalid-kit");
        let entry = directory.path().join("main.cjs");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let kit = directory.path().join("invalid-kit");
        write_fake_darwin_kit_for_target(
            &kit,
            &"e".repeat(64),
            &all_capability_names(),
            0,
            "unsupported-darwin-target",
        );
        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &["--link-kit", kit.to_str().expect("kit path is UTF-8")],
        );
        assert!(
            !result.status.success(),
            "accepted an invalid link-kit target"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("unsupported link kit target"),
            "unexpected invalid-kit error: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            !kit.join("link.log").exists(),
            "invalid kit invoked its linker"
        );
    }

    #[test]
    fn explicit_template_backend_must_match_request() {
        let directory = TempDir::new("explicit-template-backend");
        let entry = directory.path().join("main.js");
        let template = fake_template(
            &directory.path().join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
        );
        let output = directory.path().join("packed-app");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");

        let result = run_pack(
            Path::new(env!("CARGO_BIN_EXE_thinpack")),
            directory.path(),
            &entry,
            &[
                "--template",
                template.to_str().expect("template path is UTF-8"),
                "--backend",
                "jsc",
                "--output",
                output.to_str().expect("output path is UTF-8"),
            ],
        );
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("uses the quickjs backend, but --backend jsc was requested"),
            "{error}"
        );
        assert!(!output.exists(), "wrote a pack from a mismatched template");
    }

    #[test]
    fn cache_does_not_select_a_template_from_another_version() {
        let directory = TempDir::new("stale-template-version");
        // Avoid the CLI's sibling-runtime fallback so only the cache is tested.
        let cli = copy_cli(&directory);
        let entry = directory.path().join("main.js");
        let cache = directory.path().join("cache");
        let stale = cache
            .join("templates")
            .join("0.0.0")
            .join("quickjs")
            .join("0000000000000000");
        fs::create_dir_all(&stale).expect("create stale template cache entry");
        fs::write(&entry, "module.exports = 1;\n").expect("write app entry");
        // A full capability list ensures the candidate reaches version matching.
        fake_template(&stale.join("thinpack-rt"), "0.0.0");
        let capabilities = thinpack_caps::MODULES
            .iter()
            .map(|module| module.name)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(stale.join("capabilities"), format!("{capabilities}\n"))
            .expect("write cached capabilities");

        let mut command = Command::new(cli);
        command
            .current_dir(directory.path())
            .env("THINPACK_CACHE", &cache)
            .args(["run"])
            .arg(&entry);
        let result = run_with_timeout(&mut command);
        assert!(!result.status.success(), "stale template was selected");
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("no quickjs template covers these capabilities"),
            "unexpected error: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn cache_skips_same_version_runtime_without_template_api_marker() {
        let directory = TempDir::new("legacy-template-api");
        let cli = copy_cli(&directory);
        let entry = directory.path().join("main.js");
        let cache = directory.path().join("cache");
        let stale = cache
            .join("templates")
            .join(env!("CARGO_PKG_VERSION"))
            .join("quickjs")
            .join("0000000000000000");
        fs::create_dir_all(&stale).expect("create same-version legacy cache entry");
        fs::write(&entry, "module.exports = 1;\n").expect("write app entry");
        let capabilities = all_capability_names();
        fake_template_with(
            &stale.join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &capabilities,
            false,
        );
        write_cached_capabilities(&stale, &capabilities);

        let result = run_entry(&cli, directory.path(), &entry);
        assert!(!result.status.success(), "legacy runtime was selected");
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("no quickjs template covers these capabilities"),
            "unexpected error: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn cache_metadata_cannot_hide_missing_runtime_capabilities() {
        let directory = TempDir::new("cache-actual-capabilities");
        let cli = copy_cli(&directory);
        let entry = directory.path().join("main.js");
        let cache = directory.path().join("cache");
        let cached = cache
            .join("templates")
            .join(env!("CARGO_PKG_VERSION"))
            .join("quickjs")
            .join("0000000000000000");
        fs::create_dir_all(&cached).expect("create cache entry");
        fs::write(&entry, "require('node:crypto');\n").expect("write crypto entry");

        let all = all_capability_names();
        let actual: Vec<_> = all
            .iter()
            .copied()
            .filter(|name| *name != "crypto")
            .collect();
        fake_template_with(
            &cached.join("thinpack-rt"),
            env!("CARGO_PKG_VERSION"),
            "quickjs",
            &actual,
            true,
        );
        write_cached_capabilities(&cached, &all);

        let result = run_entry(&cli, directory.path(), &entry);
        assert!(
            !result.status.success(),
            "insufficient cached runtime was selected"
        );
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("no quickjs template covers these capabilities"),
            "{error}"
        );
    }

    #[test]
    fn warm_cache_uses_the_packed_template_without_running_the_artifact() {
        let directory = TempDir::new("warm-cache-command");
        let root = directory.path();
        let cli = copy_cli(&directory);
        let entry = root.join("main.js");
        fs::write(
            &entry,
            "require('node:fs').writeFileSync('app-ran', 'yes');\n",
        )
        .expect("write entry");
        let template = root.join("template-runtime");
        let all = all_capability_names();
        fake_template_with(&template, env!("CARGO_PKG_VERSION"), "quickjs", &all, true);
        let packed = root.join("packed-app");
        let packed_arg = packed.to_str().expect("packed path is UTF-8");
        let template_arg = template.to_str().expect("template path is UTF-8");
        let result = run_pack(
            &cli,
            root,
            &entry,
            &["--template", template_arg, "--output", packed_arg],
        );
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let cache = root.join("cache");
        let cached = cache
            .join("templates")
            .join(env!("CARGO_PKG_VERSION"))
            .join("quickjs")
            .join("0000000000000000");
        fs::create_dir_all(&cached).expect("create cache entry");
        fs::copy(&template, cached.join("thinpack-rt")).expect("install cached runtime");
        write_cached_capabilities(&cached, &all);

        let explicit_log = root.join("warm-explicit.log");
        let explicit = run_warm(
            &cli,
            root,
            &cache,
            &explicit_log,
            &["--template", template_arg, packed_arg],
        );
        assert!(
            explicit.status.success(),
            "explicit warm failed:\n{}",
            String::from_utf8_lossy(&explicit.stderr)
        );
        assert!(
            String::from_utf8_lossy(&explicit.stdout).contains("warmed 0 modules"),
            "unexpected warm output: {}",
            String::from_utf8_lossy(&explicit.stdout)
        );
        assert_eq!(
            fs::read_to_string(&explicit_log).expect("read explicit warm log"),
            format!("--warm-cache\n{packed_arg}\n")
        );
        assert!(!root.join("app-ran").exists(), "warm ran the artifact");

        let cached_log = root.join("warm-cached.log");
        let cached_result = run_warm(&cli, root, &cache, &cached_log, &[packed_arg]);
        assert!(
            cached_result.status.success(),
            "cached warm failed:\n{}",
            String::from_utf8_lossy(&cached_result.stderr)
        );
        assert_eq!(
            fs::read_to_string(&cached_log).expect("read cached warm log"),
            format!("--warm-cache\n{packed_arg}\n")
        );

        let wrong = root.join("wrong-runtime");
        fake_template_with(&wrong, env!("CARGO_PKG_VERSION"), "jsc", &all, true);
        let mismatch_log = root.join("warm-mismatch.log");
        let mismatch = run_warm(
            &cli,
            root,
            &cache,
            &mismatch_log,
            &[
                "--template",
                wrong.to_str().expect("wrong path is UTF-8"),
                packed_arg,
            ],
        );
        assert!(
            !mismatch.status.success(),
            "mismatched template warmed the artifact"
        );
        let error = String::from_utf8_lossy(&mismatch.stderr);
        assert!(error.contains("artifact was packed for"), "{error}");
        assert!(!mismatch_log.exists(), "mismatched template was executed");
    }

    #[test]
    fn sibling_template_requires_current_version_and_capabilities() {
        for (name, version, missing_crypto) in [
            ("sibling-stale-version", "0.0.0", false),
            (
                "sibling-missing-capability",
                env!("CARGO_PKG_VERSION"),
                true,
            ),
        ] {
            let directory = TempDir::new(name);
            let cli = copy_cli(&directory);
            let entry = directory.path().join("main.js");
            fs::write(&entry, "require('node:crypto');\n").expect("write crypto entry");

            let all = all_capability_names();
            let capabilities: Vec<_> = all
                .iter()
                .copied()
                .filter(|capability| !missing_crypto || *capability != "crypto")
                .collect();
            fake_template_with(
                &directory.path().join("thinpack-rt"),
                version,
                "quickjs",
                &capabilities,
                true,
            );

            let result = run_entry(&cli, directory.path(), &entry);
            assert!(
                !result.status.success(),
                "invalid sibling template was selected"
            );
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                error.contains("no quickjs template covers these capabilities"),
                "{error}"
            );
        }
    }

    fn fake_template(path: &Path, version: &str) -> PathBuf {
        let capabilities = all_capability_names();
        fake_template_with(path, version, "quickjs", &capabilities, true)
    }

    fn fake_template_with(
        path: &Path,
        version: &str,
        backend: &str,
        capabilities: &[&str],
        template_api: bool,
    ) -> PathBuf {
        let mut module_output = String::new();
        for capability in capabilities {
            writeln!(module_output, "    printf 'module {capability}\\n'")
                .expect("writing to a String cannot fail");
        }
        let template_api = if template_api {
            "template-api 1\\n"
        } else {
            ""
        };
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --template-info)\n    printf 'version {version}\\nbackend {backend}\\n{template_api}capabilities-hash 0x0000000000000000\\n'\n    ;;\n  --capabilities)\n{module_output}    ;;\n  --warm-cache)\n    if [ -z \"$THINPACK_TEST_WARM_LOG\" ]; then exit 2; fi\n    printf '%s\\n' \"$@\" > \"$THINPACK_TEST_WARM_LOG\"\n    printf 'warmed 0 modules\\n'\n    ;;\n  *) exit 2 ;;\nesac\n",
        );
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        fs::write(path, script).expect("write fake runtime template");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make fake runtime template executable");
        path.to_path_buf()
    }

    #[cfg(target_os = "macos")]
    struct DarwinPackFixture {
        directory: TempDir,
        cli: PathBuf,
        kit: PathBuf,
        output: PathBuf,
        cache: PathBuf,
        kit_id: String,
        capabilities_hash: u64,
    }

    #[cfg(target_os = "macos")]
    impl DarwinPackFixture {
        fn link_cache(&self) -> PathBuf {
            self.cache
                .join("link-kits")
                .join(&self.kit_id)
                .join(format!("{:016x}", self.capabilities_hash))
        }

        fn assert_warm_cache(&self) {
            let payload = fs::read(&self.output).expect("read packed payload");
            let artifact = thinpack_pack::append_to_binary(b"fake Mach-O image", &payload)
                .expect("append a readable payload trailer");
            let packed = self.output.with_file_name("warm-app");
            fs::write(&packed, artifact).expect("write trailer-bearing artifact fixture");

            let warm_log = self.directory.path().join("warm-cache.log");
            let packed_arg = packed.to_str().expect("packed path is UTF-8");
            let warm = run_warm(
                &self.cli,
                self.directory.path(),
                &self.cache,
                &warm_log,
                &[packed_arg],
            );
            assert!(
                warm.status.success(),
                "warm-cache failed:\n{}",
                String::from_utf8_lossy(&warm.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&warm.stdout), "warmed 0 modules\n");
            assert_eq!(
                fs::read_to_string(warm_log).expect("read warm-cache runtime log"),
                format!("--warm-cache\n{packed_arg}\n")
            );
        }
    }

    #[cfg(target_os = "macos")]
    fn quickjs_darwin_pack_fixture(name: &str, custom: bool) -> DarwinPackFixture {
        let directory = TempDir::new(name);
        let cli = copy_cli(&directory);
        let root = directory.path();
        let entry = root.join("main.cjs");
        let output = root.join("packed-app");
        fs::write(&entry, "module.exports = 1;\n").expect("write entry");
        let capabilities = darwin_ambient_capabilities();
        let capabilities_hash = thinpack_caps::capabilities_hash(&capabilities);
        let kit_id = "d".repeat(64);
        let kit = root.join(if custom { "custom-kit" } else { "link-kit" });
        write_fake_darwin_kit(&kit, &kit_id, &capabilities, capabilities_hash);

        let mut args = vec!["--output", output.to_str().expect("output path is UTF-8")];
        if custom {
            args.extend(["--link-kit", kit.to_str().expect("kit path is UTF-8")]);
        }
        let result = run_pack(&cli, root, &entry, &args);
        assert!(
            result.status.success(),
            "pack failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );

        let cache = root.join("cache");
        DarwinPackFixture {
            directory,
            cli,
            kit,
            output,
            cache,
            kit_id,
            capabilities_hash,
        }
    }

    #[cfg(target_os = "macos")]
    fn darwin_ambient_capabilities() -> Vec<&'static str> {
        let roots = thinpack_caps::baseline()
            .map(|module| module.name.to_owned())
            .collect::<Vec<_>>();
        let mut modules =
            thinpack_caps::closure(&roots).expect("ambient capability dependencies are valid");
        modules.sort_unstable_by_key(|module| module.registration_order);
        modules.into_iter().map(|module| module.name).collect()
    }

    #[cfg(target_os = "macos")]
    fn write_fake_darwin_kit(path: &Path, id: &str, capabilities: &[&str], capabilities_hash: u64) {
        let target = if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        };
        write_fake_darwin_kit_for_target(path, id, capabilities, capabilities_hash, target);
    }

    #[cfg(target_os = "macos")]
    fn write_fake_darwin_kit_for_target(
        path: &Path,
        id: &str,
        capabilities: &[&str],
        capabilities_hash: u64,
        target: &str,
    ) {
        fs::create_dir_all(path.join("bin")).expect("create fake linker directory");
        fs::write(path.join("link.args"), "").expect("write fake link arguments");
        let manifest_modules = all_capability_names()
            .iter()
            .map(|module| format!("\"{module}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest = format!(
            "{{\n  \"format\": 2,\n  \"target\": \"{target}\",\n  \"abi\": \"darwin\",\n  \"backend\": \"quickjs\",\n  \"version\": \"{}\",\n  \"template_api\": \"{}\",\n  \"id\": \"{id}\",\n  \"modules\": [{manifest_modules}],\n  \"linker\": \"lld\"\n}}\n",
            env!("CARGO_PKG_VERSION"),
            thinpack_pack::TEMPLATE_API
        );
        fs::write(path.join("kit.json"), manifest).expect("write fake kit manifest");

        let mut module_lines = String::new();
        for module in capabilities {
            writeln!(module_lines, "    printf 'module {module}\\n'")
                .expect("writing to a String cannot fail");
        }
        let runtime = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --template-info)\n    printf 'version {}\\nbackend quickjs\\ntemplate-api {}\\ncapabilities-hash 0x{capabilities_hash:016x}\\n'\n    ;;\n  --capabilities)\n{module_lines}    ;;\n  --warm-cache)\n    printf '%s\\n' \"$@\" > \"$THINPACK_TEST_WARM_LOG\"\n    printf 'warmed 0 modules\\n'\n    ;;\n  *) exit 2 ;;\nesac\n",
            env!("CARGO_PKG_VERSION"),
            thinpack_pack::TEMPLATE_API,
        );
        write_executable_fixture(&path.join("runtime-template"), &runtime);

        let linker = "#!/bin/sh\nset -eu\nkit=${0%/bin/rust-lld}\npayload=\noutput=\ncodesign=false\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -sectcreate)\n      [ \"$2\" = \"__DATA_CONST\" ] && [ \"$3\" = \"__thinpack\" ] || exit 3\n      payload=$4\n      shift 4\n      ;;\n    -adhoc_codesign)\n      codesign=true\n      shift\n      ;;\n    -o)\n      output=$2\n      shift 2\n      ;;\n    *) shift ;;\n  esac\ndone\n[ \"$codesign\" = true ] && [ -n \"$output\" ] || exit 4\nif [ -n \"$payload\" ]; then\n  printf 'payload\\n' >> \"$kit/link.log\"\n  /bin/cat \"$payload\" > \"$kit/observed-payload\"\n  /bin/cat \"$payload\" > \"$output\"\nelse\n  printf 'bare\\n' >> \"$kit/link.log\"\n  /bin/cp \"$kit/runtime-template\" \"$output\"\n  /bin/chmod 755 \"$output\"\nfi\n";
        write_executable_fixture(&path.join("bin/rust-lld"), linker);
    }

    #[cfg(target_os = "macos")]
    fn write_executable_fixture(path: &Path, contents: &str) {
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        fs::write(path, contents).expect("write executable fixture");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make fixture executable");
    }

    fn all_capability_names() -> Vec<&'static str> {
        thinpack_caps::MODULES
            .iter()
            .map(|module| module.name)
            .collect()
    }

    fn write_cached_capabilities(directory: &Path, capabilities: &[&str]) {
        fs::write(
            directory.join("capabilities"),
            capabilities.join("\n") + "\n",
        )
        .expect("write cached capabilities");
    }

    fn run_pack(cli: &Path, directory: &Path, entry: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", directory.join("cache"))
            .args(["pack"])
            .arg(entry)
            .args(args);
        run_with_timeout(&mut command)
    }

    fn run_cli(cli: &Path, directory: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command.current_dir(directory).args(args);
        run_with_timeout(&mut command)
    }

    fn run_entry(cli: &Path, directory: &Path, entry: &Path) -> Output {
        let mut command = Command::new(cli);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", directory.join("cache"))
            .arg("run")
            .arg(entry);
        run_with_timeout(&mut command)
    }

    fn run_warm(cli: &Path, directory: &Path, cache: &Path, log: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(cli);
        command
            .current_dir(directory)
            .env("THINPACK_CACHE", cache)
            .env("THINPACK_TEST_WARM_LOG", log)
            .arg("warm-cache")
            .args(args);
        run_with_timeout(&mut command)
    }

    fn copy_cli(directory: &TempDir) -> PathBuf {
        let source = Path::new(env!("CARGO_BIN_EXE_thinpack"));
        let destination = directory.path().join("thinpack");
        let _guard = EXECUTABLE_FIXTURES
            .lock()
            .expect("lock executable fixtures");
        fs::copy(source, &destination).expect("copy thinpack CLI into isolated directory");
        fs::set_permissions(
            &destination,
            fs::metadata(source).expect("CLI metadata").permissions(),
        )
        .expect("preserve CLI executable permissions");
        destination
    }

    fn run_with_timeout(command: &mut Command) -> Output {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = {
            let _guard = EXECUTABLE_FIXTURES
                .lock()
                .expect("lock executable fixtures");
            command.spawn().expect("spawn thinpack CLI")
        };
        let stdout = child.stdout.take().expect("capture CLI stdout");
        let stderr = child.stderr.take().expect("capture CLI stderr");
        let stdout = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut stdout = stdout;
            stdout.read_to_end(&mut bytes).expect("read CLI stdout");
            bytes
        });
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut stderr = stderr;
            stderr.read_to_end(&mut bytes).expect("read CLI stderr");
            bytes
        });

        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for thinpack CLI") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = join_output(stdout, "stdout");
                let stderr = join_output(stderr, "stderr");
                panic!(
                    "thinpack CLI timed out after {} ms\nstdout: {}\nstderr: {}",
                    COMMAND_TIMEOUT.as_millis(),
                    String::from_utf8_lossy(&stdout),
                    String::from_utf8_lossy(&stderr),
                );
            }
            thread::sleep(Duration::from_millis(10));
        };

        Output {
            status,
            stdout: join_output(stdout, "stdout"),
            stderr: join_output(stderr, "stderr"),
        }
    }

    fn join_output(reader: thread::JoinHandle<Vec<u8>>, stream: &str) -> Vec<u8> {
        reader
            .join()
            .unwrap_or_else(|_| panic!("{stream} reader panicked"))
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "thinpack-cli-{name}-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create temporary test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
