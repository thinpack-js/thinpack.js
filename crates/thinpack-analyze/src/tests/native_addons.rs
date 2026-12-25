use std::path::{Path, PathBuf};

use object::write::{Object, StandardSection, Symbol, SymbolSection};
use object::{Architecture, BinaryFormat, Endianness, SymbolFlags, SymbolKind, SymbolScope};

use crate::{Error, analyze};

use super::{MemoryFs, analyze_roots};

fn addon_object(
    format: BinaryFormat,
    architecture: Architecture,
    defined: &[&str],
    imported: &[&str],
) -> Vec<u8> {
    let mut object = Object::new(format, architecture, Endianness::Little);
    let text = object.section_id(StandardSection::Text);
    let offset = object.append_section_data(text, &[0xc3], 1);
    for name in defined {
        object.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value: offset,
            size: 1,
            kind: SymbolKind::Text,
            scope: SymbolScope::Dynamic,
            weak: false,
            section: SymbolSection::Section(text),
            flags: SymbolFlags::None,
        });
    }
    for name in imported {
        object.add_symbol(Symbol {
            name: name.as_bytes().to_vec(),
            value: 0,
            size: 0,
            kind: SymbolKind::Text,
            scope: SymbolScope::Unknown,
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
    }
    object.write().expect("write synthetic native addon")
}

fn legacy_elf_addon() -> Vec<u8> {
    addon_object(
        BinaryFormat::Elf,
        Architecture::X86_64,
        &["addon_init"],
        &["node_module_register"],
    )
}

#[test]
fn legacy_v8_nan_addons_are_rejected_on_every_object_format() {
    let cases: &[(&str, BinaryFormat, &str, &str)] = &[
        (
            "elf node_module_register",
            BinaryFormat::Elf,
            "node_module_register",
            "node_module_register",
        ),
        (
            "macho node_module_register",
            BinaryFormat::MachO,
            "node_module_register",
            "node_module_register",
        ),
        (
            "coff node_module_register",
            BinaryFormat::Coff,
            "node_module_register",
            "node_module_register",
        ),
        (
            "elf node_module_init",
            BinaryFormat::Elf,
            "node_register_module_v137",
            "node_register_module_v137",
        ),
        (
            "elf v8 import",
            BinaryFormat::Elf,
            "_ZN2v87Isolate10GetCurrentEv",
            "2v8",
        ),
        (
            "macho v8 import",
            BinaryFormat::MachO,
            "_ZN2v87Isolate10GetCurrentEv",
            "2v8",
        ),
        (
            "coff v8 import",
            BinaryFormat::Coff,
            "?GetCurrent@Isolate@v8@@SAPEAV12@XZ",
            "v8",
        ),
        (
            "elf nan import",
            BinaryFormat::Elf,
            "_ZN3Nan12AsyncProgressEv",
            "3Nan",
        ),
        (
            "elf node c++ import",
            BinaryFormat::Elf,
            "_ZN4node12MakeCallbackEPN2v87IsolateE",
            "4node",
        ),
    ];
    for (name, format, symbol, expected) in cases {
        let mut fs = MemoryFs::new(&[("/app/main.js", "require('./addon.node');\n")]);
        fs.insert_bytes(
            "/app/addon.node",
            &addon_object(*format, Architecture::X86_64, &["addon_init"], &[symbol]),
        );
        let error = analyze(Path::new("/app/main.js"), &fs)
            .expect_err(&format!("{name}: expected a legacy addon error"));
        let message = error.to_string();
        assert!(
            matches!(
                &error,
                Error::Unsupported { path, .. } if path == Path::new("/app/addon.node")
            ),
            "{name}: {error:?}"
        );
        assert!(
            message.replace('\\', "/").contains("/app/addon.node"),
            "{name}: {message}"
        );
        assert!(message.contains("legacy V8/NAN"), "{name}: {message}");
        assert!(message.contains(expected), "{name}: {message}");
        assert!(message.contains("Node.js"), "{name}: {message}");
        assert!(message.contains("node:ffi"), "{name}: {message}");
    }
}

#[test]
fn optional_legacy_addon_warns_and_is_omitted_from_payload() {
    let mut fs = MemoryFs::new(&[(
        "/app/main.js",
        "try { require('./addon.node'); } catch {}\n",
    )]);
    fs.insert_bytes("/app/addon.node", &legacy_elf_addon());
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(!analysis.files.contains(&PathBuf::from("/app/addon.node")));
    assert!(
        !analysis
            .required
            .contains(&PathBuf::from("/app/addon.node"))
    );
    assert!(!analysis.data_files.contains(Path::new("/app/addon.node")));
    let payload = analysis
        .payload_files(Path::new("/app"), &fs, |_| {})
        .expect("payload files");
    assert!(
        !payload
            .iter()
            .any(|file| file.path == "/__thinpack__/addon.node"),
        "{:?}",
        payload.iter().map(|file| &file.path).collect::<Vec<_>>()
    );
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(!warning.strict, "{warning:?}");
    assert!(
        warning
            .message
            .replace('\\', "/")
            .contains("/app/addon.node"),
        "{warning:?}"
    );
    assert!(warning.message.contains("legacy V8/NAN"), "{warning:?}");
    assert!(
        warning.message.contains("node_module_register"),
        "{warning:?}"
    );
    assert!(warning.message.contains("optional"), "{warning:?}");
    assert!(warning.message.contains("guarded"), "{warning:?}");
    assert!(warning.message.contains("omitted"), "{warning:?}");
    assert!(warning.message.contains("catchable"), "{warning:?}");
    assert!(warning.message.contains("node:ffi"), "{warning:?}");
}

#[test]
fn guarded_resolve_only_legacy_addon_is_omitted_from_data_files() {
    let mut fs = MemoryFs::new(&[(
        "/app/main.js",
        "try { require.resolve('./addon.node'); } catch {}\n",
    )]);
    fs.insert_bytes("/app/addon.node", &legacy_elf_addon());
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    assert!(!analysis.data_files.contains(Path::new("/app/addon.node")));
    assert!(!analysis.files.contains(&PathBuf::from("/app/addon.node")));
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(
        warning
            .message
            .replace('\\', "/")
            .contains("/app/addon.node"),
        "{warning:?}"
    );
    assert!(warning.message.contains("omitted"), "{warning:?}");
}

#[test]
fn unguarded_resolve_only_legacy_addon_fails_pack() {
    let mut fs = MemoryFs::new(&[("/app/main.js", "require.resolve('./addon.node');\n")]);
    fs.insert_bytes("/app/addon.node", &legacy_elf_addon());
    let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
    let message = error.to_string();
    assert!(
        message.replace('\\', "/").contains("/app/addon.node"),
        "{message}"
    );
    assert!(message.contains("legacy V8/NAN"), "{message}");
    assert!(message.contains("node_module_register"), "{message}");
}

#[test]
fn optional_dependency_addon_only_warns_and_is_omitted() {
    let mut fs = MemoryFs::new(&[
        (
            "/app/package.json",
            r#"{"name":"app","optionalDependencies":{"native-addon":"1.0.0"}}"#,
        ),
        ("/app/main.js", "require('native-addon');\n"),
        (
            "/app/node_modules/native-addon/package.json",
            r#"{"name":"native-addon","main":"index.js"}"#,
        ),
        (
            "/app/node_modules/native-addon/index.js",
            "module.exports = require('./build/addon.node');\n",
        ),
    ]);
    fs.insert_bytes(
        "/app/node_modules/native-addon/build/addon.node",
        &legacy_elf_addon(),
    );
    let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
    let addon = PathBuf::from("/app/node_modules/native-addon/build/addon.node");
    assert!(!analysis.required.contains(&addon));
    assert!(!analysis.files.contains(&addon));
    assert!(!analysis.data_files.contains(&addon));
    let [warning] = analysis.warnings.as_slice() else {
        panic!("expected one warning, got {:?}", analysis.warnings);
    };
    assert!(!warning.strict, "{warning:?}");
    assert!(
        warning
            .message
            .replace('\\', "/")
            .contains("/app/node_modules/native-addon/build/addon.node"),
        "{warning:?}"
    );
    assert!(warning.message.contains("legacy V8/NAN"), "{warning:?}");
    assert!(warning.message.contains("omitted"), "{warning:?}");
    assert!(warning.message.contains("catchable"), "{warning:?}");
}

#[test]
fn a_required_edge_promotes_a_guarded_legacy_addon_to_an_error() {
    let mut fs = MemoryFs::new(&[
        (
            "/app/main.js",
            "try { require('./addon.node'); } catch {}\nrequire('./other.js');\n",
        ),
        ("/app/other.js", "require('./addon.node');\n"),
    ]);
    fs.insert_bytes("/app/addon.node", &legacy_elf_addon());
    let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Unsupported { path, .. } if path == Path::new("/app/addon.node")
        ),
        "{error:?}"
    );
}

#[test]
fn explicitly_included_legacy_addon_is_rejected() {
    let mut fs = MemoryFs::new(&[("/app/main.js", "console.log('app');\n")]);
    fs.insert_bytes("/app/addon.node", &legacy_elf_addon());
    let error = analyze_roots(
        Path::new("/app/main.js"),
        &[PathBuf::from("/app/addon.node")],
        &fs,
    )
    .unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Unsupported { path, .. } if path == Path::new("/app/addon.node")
        ),
        "{error:?}"
    );
}

#[test]
fn node_api_addons_are_not_rejected() {
    for format in [BinaryFormat::Elf, BinaryFormat::MachO, BinaryFormat::Coff] {
        let mut fs = MemoryFs::new(&[("/app/main.js", "require('./addon.node');\n")]);
        fs.insert_bytes(
            "/app/addon.node",
            &addon_object(
                format,
                Architecture::X86_64,
                &[
                    "napi_register_module_v1",
                    "node_api_module_get_api_version_v1",
                ],
                &[
                    "napi_module_register",
                    "napi_create_object",
                    "napi_get_undefined",
                ],
            ),
        );
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.files.contains(&PathBuf::from("/app/addon.node")),
            "{format:?}: {:?}",
            analysis.files
        );
        assert!(
            analysis.warnings.is_empty(),
            "{format:?}: {:?}",
            analysis.warnings
        );
        assert!(
            analysis.global_modules.contains("napi"),
            "{format:?}: expected retained .node addon to select `napi`, got {:?}",
            analysis.global_modules
        );
    }
}

#[test]
fn napi_capability_auto_selection_covers_addons_dlopen_and_loaders_without_false_positives() {
    // Plain JS selects no `napi`.
    let plain = MemoryFs::new(&[("/app/main.js", "console.log('hello');\n")]);
    assert!(
        !analyze(Path::new("/app/main.js"), &plain)
            .unwrap()
            .global_modules
            .contains("napi")
    );

    // Omitted optional legacy V8/NAN addon must NOT select `napi`.
    let mut legacy_opt = MemoryFs::new(&[(
        "/app/main.js",
        "try { require('./addon.node'); } catch {}\n",
    )]);
    legacy_opt.insert_bytes("/app/addon.node", &legacy_elf_addon());
    assert!(
        !analyze(Path::new("/app/main.js"), &legacy_opt)
            .unwrap()
            .global_modules
            .contains("napi")
    );

    // Retained data-only `.node` file (via `require.resolve`) selects `napi`.
    let mut data_addon = MemoryFs::new(&[("/app/main.js", "require.resolve('./addon.node');\n")]);
    data_addon.insert_bytes(
        "/app/addon.node",
        &addon_object(
            BinaryFormat::Elf,
            Architecture::X86_64,
            &["napi_register_module_v1"],
            &["napi_create_object"],
        ),
    );
    assert!(
        analyze(Path::new("/app/main.js"), &data_addon)
            .unwrap()
            .global_modules
            .contains("napi")
    );

    // `process.dlopen` forms select `napi`.
    for source in [
        "process.dlopen(module, './a.node');\n",
        "globalThis.process.dlopen(module, './a.node');\n",
        "process['dlopen'](module, './a.node');\n",
        "const { dlopen } = process; dlopen(module, './a.node');\n",
        "import { dlopen } from 'node:process'; dlopen(module, './a.node');\n",
        "const proc = require('node:process'); proc.dlopen(module, './a.node');\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.mjs", source)]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("napi"),
            "expected `napi` for {source:?}, got {:?}",
            analysis.global_modules
        );
    }

    // `node:ffi` `dlopen` and shadowed `process` must NOT select `napi`.
    for source in [
        "const { dlopen } = require('node:ffi'); dlopen('libc.so.6', {});\n",
        "const ffi = require('node:ffi'); ffi.dlopen('libc.so.6', {});\n",
        "function demo(process) { process.dlopen({}, './a.node'); }\n",
    ] {
        let fs = MemoryFs::new(&[("/app/main.js", source)]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis.global_modules.contains("napi"),
            "unexpected `napi` for {source:?}: {:?}",
            analysis.global_modules
        );
    }

    // Dynamic addon loader packages select `napi`.
    for pkg in [
        "node-gyp-build",
        "node-pre-gyp",
        "@mapbox/node-pre-gyp",
        "bindings",
        "require-addon",
        "prebuild-install",
    ] {
        let fs = MemoryFs::new(&[
            ("/app/main.js", &format!("require('{pkg}');\n")),
            (
                &format!("/app/node_modules/{pkg}/package.json"),
                &format!(r#"{{"name":"{pkg}","main":"index.js"}}"#),
            ),
            (
                &format!("/app/node_modules/{pkg}/index.js"),
                "module.exports = () => ({});\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.global_modules.contains("napi"),
            "expected `napi` for package `{pkg}`, got {:?}",
            analysis.global_modules
        );
    }
}
