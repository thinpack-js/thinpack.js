//! Compile-time minification and Brotli compression for embedded JavaScript.
//!
//! [`js!`] embeds compressed sources in the runtime binary. `deno_core`
//! decompresses each module the first time it loads it.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};
use swc_common::{FileName, SourceMap, sync::Lrc};
use swc_ecma_ast::{EsVersion, Program};
use swc_ecma_codegen::{Config, Emitter, text_writer::JsWriter};
use swc_ecma_parser::{EsSyntax, Syntax, parse_file_as_module, parse_file_as_script};

const RELEASE_QUALITY: u32 = 11;
const DEV_QUALITY: u32 = 4;
const WINDOW: u32 = 22;

/// Expands to the Brotli-compressed bytes of `src/$file` in the calling crate.
///
/// Paths are relative to the crate's `src/` directory, including in nested modules.
/// The expansion uses `include_str!` to track changes to the JavaScript source.
///
/// # Panics
///
/// Panics if the file cannot be read, contains invalid UTF-8, or the argument
/// is anything other than a single plain string literal path.
#[proc_macro]
pub fn js(input: TokenStream) -> TokenStream {
    let path = string_literal(input);
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let source = fs::read(manifest.join("src").join(&path))
        .unwrap_or_else(|error| panic!("cannot read src/{path}: {error}"));
    let source = std::str::from_utf8(&source)
        .unwrap_or_else(|error| panic!("{path}: embedded JavaScript must be UTF-8: {error}"));

    let manifest_dir = macro_call("env", [Literal::string("CARGO_MANIFEST_DIR").into()]);
    let absolute_path = macro_call(
        "concat",
        manifest_dir.into_iter().chain([
            Punct::new(',', Spacing::Alone).into(),
            Literal::string("/src/").into(),
            Punct::new(',', Spacing::Alone).into(),
            Literal::string(&path).into(),
        ]),
    );
    let tracking = macro_call("include_str", absolute_path);
    let span = Span::call_site();
    let body = [
        Ident::new("const", span).into(),
        Ident::new("_", span).into(),
        Punct::new(':', Spacing::Alone).into(),
        Punct::new('&', Spacing::Alone).into(),
        Ident::new("str", span).into(),
        Punct::new('=', Spacing::Alone).into(),
    ]
    .into_iter()
    .chain(tracking)
    .chain([
        Punct::new(';', Spacing::Alone).into(),
        Literal::byte_string(&compress(source)).into(),
    ])
    .collect();
    TokenTree::from(Group::new(Delimiter::Brace, body)).into()
}

fn macro_call(name: &str, arguments: impl IntoIterator<Item = TokenTree>) -> [TokenTree; 3] {
    [
        Ident::new(name, Span::call_site()).into(),
        Punct::new('!', Spacing::Alone).into(),
        Group::new(Delimiter::Parenthesis, arguments.into_iter().collect()).into(),
    ]
}

fn minify(source: &str) -> Option<Vec<u8>> {
    let map = Lrc::<SourceMap>::default();
    let file = map.new_source_file(FileName::Anon.into(), source.to_owned());
    let syntax = Syntax::Es(EsSyntax {
        import_attributes: true,
        allow_return_outside_function: true,
        ..EsSyntax::default()
    });
    let mut errors = Vec::new();
    let module = parse_file_as_module(&file, syntax, EsVersion::EsNext, None, &mut errors);
    let program = match module {
        Ok(module) if errors.is_empty() => Program::Module(module),
        _ => {
            errors.clear();
            let script =
                parse_file_as_script(&file, syntax, EsVersion::EsNext, None, &mut errors).ok()?;
            if !errors.is_empty() {
                return None;
            }
            Program::Script(script)
        }
    };

    let mut output = Vec::new();
    Emitter {
        cfg: Config::default().with_minify(true).with_ascii_only(false),
        comments: None,
        wr: JsWriter::new(map.clone(), "\n", &mut output, None),
        cm: map,
    }
    .emit_program(&program)
    .ok()?;
    Some(output)
}

/// The release build override disables debug assertions for proc macros, which
/// selects release quality when rustc expands this macro without `PROFILE`.
fn compress(source: &str) -> Vec<u8> {
    let release =
        env::var("PROFILE").map_or(!cfg!(debug_assertions), |profile| profile == "release");
    let quality = if release {
        RELEASE_QUALITY
    } else {
        DEV_QUALITY
    };
    let minified = minify(source);
    let source = minified.as_deref().unwrap_or(source.as_bytes());
    let mut compressed = Vec::with_capacity(source.len() / 4);
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, quality, WINDOW);
        writer
            .write_all(source)
            .expect("writing to an in-memory buffer cannot fail");
    }
    compressed
}

fn string_literal(input: TokenStream) -> String {
    let mut tokens = input.into_iter();
    let Some(TokenTree::Literal(literal)) = tokens.next() else {
        panic!("js! expects a string literal path");
    };
    assert!(
        tokens.next().is_none(),
        "js! takes exactly one string literal"
    );
    let text = literal.to_string();
    let path = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("js! expects a plain relative path, got {text}"));
    assert!(
        !path.contains('\\'),
        "js! expects a plain relative path, got {text}"
    );
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::{compress, minify};

    #[test]
    fn minifies_modules_without_rewriting_functions_or_literals() {
        let source = r#"
            // The function signature and literal contents must survive emission.
            export function format(value, suffix = "é") {
                return /a b/.test(value) ? `${value} ${suffix}` : String.raw`a\nb`;
            }
        "#;
        let expected = r#"export function format(value,suffix="é"){return/a b/.test(value)?`${value} ${suffix}`:String.raw`a\nb`;}"#;
        assert_eq!(minify(source).as_deref(), Some(expected.as_bytes()));
    }

    #[test]
    fn minifies_scripts_with_sloppy_mode_syntax() {
        let source = r"
            /* A with statement is only valid in sloppy mode. */
            with (scope) { return result; }
        ";
        assert_eq!(
            minify(source).as_deref(),
            Some(&b"with(scope){return result;}"[..])
        );
    }

    #[test]
    fn preserves_strict_mode_directives() {
        let source = "/* directive */ 'use strict';\n\n run();";
        assert_eq!(
            minify(source).as_deref(),
            Some(&b"\"use strict\";run();"[..])
        );
    }

    #[test]
    fn compresses_original_source_if_parsing_fails() {
        for source in ["// incomplete\nconst x =", "// recovered error\nconst x;"] {
            assert!(minify(source).is_none());

            let compressed = compress(source);
            let mut decoded = Vec::new();
            brotli::Decompressor::new(compressed.as_slice(), 4096)
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, source.as_bytes());
        }
    }
}
