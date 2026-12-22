//! Compile-time minification and Brotli compression for embedded JavaScript.
//!
//! [`js!`] embeds compressed module/builtin sources in the runtime binary and
//! permits top-level identifier mangling; [`js_script!`] embeds global startup
//! scripts, whose top-level bindings are observable. The runtime decompresses
//! each source the first time it loads it.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions};
use oxc_minifier::{
    CompressOptions, CompressOptionsKeepNames, MangleOptions, MangleOptionsKeepNames, Minifier,
    MinifierOptions, TreeShakeOptions,
};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;
use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

const RELEASE_QUALITY: u32 = 11;
const DEV_QUALITY: u32 = 4;
const WINDOW: u32 = 22;

/// Expands to the Brotli-compressed bytes of a module/builtin `src/$file`.
///
/// Paths are relative to the crate's `src/` directory, including in nested modules.
/// The expansion uses `include_bytes!` to track changes to the JavaScript source.
///
/// # Panics
///
/// Panics if the file cannot be read, contains invalid UTF-8, or the argument
/// is anything other than a single plain string literal path.
#[proc_macro]
pub fn js(input: TokenStream) -> TokenStream {
    js_expanded(input, true)
}

/// Expands to the Brotli-compressed bytes of a global startup script `src/$file`.
///
/// Top-level declarations in a global script are observable by later scripts,
/// so unlike [`js!`] this leaves them un-mangled.
///
/// # Panics
///
/// Panics if the file cannot be read, contains invalid UTF-8, or the argument
/// is anything other than a single plain string literal path.
#[proc_macro]
pub fn js_script(input: TokenStream) -> TokenStream {
    js_expanded(input, false)
}

fn js_expanded(input: TokenStream, mangle_top_level: bool) -> TokenStream {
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
    let tracking = macro_call("include_bytes", absolute_path);
    let span = Span::call_site();
    let is_module = Path::new(&path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mjs"));
    let body = [
        Ident::new("const", span).into(),
        Ident::new("_", span).into(),
        Punct::new(':', Spacing::Alone).into(),
        Punct::new('&', Spacing::Alone).into(),
        Group::new(
            Delimiter::Bracket,
            TokenTree::from(Ident::new("u8", span)).into(),
        )
        .into(),
        Punct::new('=', Spacing::Alone).into(),
    ]
    .into_iter()
    .chain(tracking)
    .chain([
        Punct::new(';', Spacing::Alone).into(),
        Literal::byte_string(&compress(source, mangle_top_level, is_module)).into(),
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

fn try_minify(
    allocator: &Allocator,
    source: &str,
    source_type: SourceType,
    mangle_top_level: bool,
) -> Option<Vec<u8>> {
    let parsed = Parser::new(allocator, source, source_type)
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            preserve_parens: false,
            ..ParseOptions::default()
        })
        .parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return None;
    }
    let mut program = parsed.program;

    // Preserve function/class names (observable via `.name`, stack traces, and
    // `util.inspect`), mangle top-level bindings only for module/builtin sources,
    // and drop no calls based on comment annotations.
    let minifier = Minifier::new(MinifierOptions {
        compress: Some(CompressOptions {
            keep_names: CompressOptionsKeepNames::all_true(),
            treeshake: TreeShakeOptions {
                annotations: false,
                ..TreeShakeOptions::default()
            },
            ..CompressOptions::safest()
        }),
        mangle: Some(MangleOptions {
            top_level: Some(mangle_top_level),
            keep_names: MangleOptionsKeepNames::all_true(),
            ..MangleOptions::default()
        }),
        mangle_properties: None,
    });
    let result = minifier.minify(allocator, &mut program);
    let code = Codegen::new()
        .with_options(CodegenOptions {
            ascii_only: false,
            ..CodegenOptions::minify()
        })
        .with_scoping(result.scoping)
        .with_private_member_mappings(result.class_private_mappings)
        .build(&program)
        .code;
    Some(code.into_bytes())
}

fn minify(source: &str, mangle_top_level: bool, is_module: bool) -> Option<Vec<u8>> {
    let mut allocator = Allocator::default();
    if is_module {
        return try_minify(&allocator, source, SourceType::mjs(), mangle_top_level);
    }
    // Parse as a script first so CommonJS/builtin sources keep `'use strict'`
    // directives and sloppy-mode syntax (`with`, top-level `return`); reset the
    // arena before falling back to an ES module parse.
    if let Some(code) = try_minify(&allocator, source, SourceType::script(), mangle_top_level) {
        return Some(code);
    }
    allocator.reset();
    try_minify(&allocator, source, SourceType::mjs(), mangle_top_level)
}

/// The workspace release build override disables debug assertions for proc
/// macros, selecting release Brotli quality in release builds.
fn compress(source: &str, mangle_top_level: bool, is_module: bool) -> Vec<u8> {
    let quality = if cfg!(debug_assertions) {
        DEV_QUALITY
    } else {
        RELEASE_QUALITY
    };
    let minified = minify(source, mangle_top_level, is_module);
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
        let expected =
            r"export function format(e,t=`é`){return/a b/.test(e)?`${e} ${t}`:String.raw`a\nb`}";
        assert_eq!(
            minify(source, true, true).as_deref(),
            Some(expected.as_bytes())
        );
    }

    #[test]
    fn minifies_scripts_with_sloppy_mode_syntax() {
        let source = r"
            /* A with statement is only valid in sloppy mode. */
            with (scope) { return result; }
        ";
        assert_eq!(
            minify(source, true, false).as_deref(),
            Some(&b"with(scope)return result;"[..])
        );
    }

    #[test]
    fn preserves_script_top_level_bindings() {
        let source = "var globalValue = 1; function helper() { return globalValue; }";
        let output = String::from_utf8(minify(source, false, false).unwrap()).unwrap();
        assert!(output.contains("globalValue"), "{output}");
        assert!(output.contains("helper"), "{output}");
    }

    #[test]
    fn preserves_function_and_class_names() {
        let source = r"
            function outer() {
                function innerHelper() {}
                class InnerClass {}
                const anonFunction = function () {};
                const anonClass = class {};
                return [innerHelper.name, InnerClass.name, anonFunction.name, anonClass.name];
            }
            export { outer };
        ";
        let output = String::from_utf8(minify(source, true, true).unwrap()).unwrap();
        for name in [
            "outer",
            "innerHelper",
            "InnerClass",
            "anonFunction",
            "anonClass",
        ] {
            assert!(output.contains(name), "{name} missing from {output}");
        }
    }

    #[test]
    fn ignores_pure_annotations() {
        let source = r"
            /* @__PURE__ */ globalThis.sideEffect();
        ";
        let output = String::from_utf8(minify(source, true, false).unwrap()).unwrap();
        assert!(
            output.contains("sideEffect()"),
            "call dropped from {output}"
        );
    }

    #[test]
    fn preserves_strict_mode_directives() {
        let source = "/* directive */ 'use strict';\n\n run();";
        assert_eq!(
            minify(source, true, false).as_deref(),
            Some(&b"\"use strict\";run();"[..])
        );
    }

    #[test]
    fn compresses_original_source_if_parsing_fails() {
        for source in ["// incomplete\nconst x =", "// recovered error\nconst x;"] {
            assert!(minify(source, true, false).is_none());

            let compressed = compress(source, true, false);
            let mut decoded = Vec::new();
            brotli::Decompressor::new(compressed.as_slice(), 4096)
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, source.as_bytes());
        }
    }
}
