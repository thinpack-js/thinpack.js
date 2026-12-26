//! Compile-time minification, `QuickJS-NG` bytecode precompilation, and Brotli
//! compression for embedded JavaScript.
//!
//! [`js!`] embeds precompiled `CommonJS` module factories for built-in modules and
//! permits top-level identifier mangling; [`js_script!`] embeds precompiled
//! global startup scripts, whose top-level bindings remain observable. Both fall
//! back to Brotli-compressed source text when bytecode compilation is skipped or
//! unsupported, and emit an `include_bytes!` anchor so Cargo tracks source edits.

use std::borrow::Cow;
use std::cell::RefCell;
use std::env;
use std::ffi::{CString, c_char, c_int};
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
use rquickjs::qjs;

const RELEASE_QUALITY: u32 = 11;
const DEV_QUALITY: u32 = 4;
const WINDOW: u32 = 22;

const PRECOMPILED_MAGIC: &[u8; 8] = b"\0TPQBC01";
const PRECOMPILED_HEADER_LEN: usize = 16;
const FLAG_COMPRESSED: u8 = 0x01;
const FLAG_CJS_WRAPPER: u8 = 0x02;
const SENTINEL_FILENAME: &str = "\x1f__thinpack_bc_filename__\x1f";
const JS_ATOM_TYPE_STRING: u8 = 1;

struct Precompiler {
    // Declare `context` before `_runtime` so the QuickJS context drops first.
    context: rquickjs::Context,
    _runtime: rquickjs::Runtime,
}

impl Precompiler {
    fn new() -> Option<Self> {
        let runtime = rquickjs::Runtime::new().ok()?;
        let context = rquickjs::Context::full(&runtime).ok()?;
        Some(Self {
            context,
            _runtime: runtime,
        })
    }

    fn compile(&self, source: &str) -> Option<Vec<u8>> {
        let c_filename = CString::new(SENTINEL_FILENAME).ok()?;
        let eval_flags =
            c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY).ok()?;
        let write_flags =
            c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE | qjs::JS_WRITE_OBJ_STRIP_SOURCE).ok()?;
        let source_len = source.len().try_into().ok()?;
        let mut nul_source = Vec::with_capacity(source.len() + 1);
        nul_source.extend_from_slice(source.as_bytes());
        nul_source.push(0);

        self.context.with(|ctx| {
            let ctx_ptr = ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context owned by `self.context`,
            // `nul_source` is NUL-terminated with `source_len` payload bytes,
            // and `c_filename` is NUL-terminated for the call.
            let compiled = unsafe {
                qjs::JS_Eval(
                    ctx_ptr,
                    nul_source.as_ptr().cast::<c_char>(),
                    source_len,
                    c_filename.as_ptr(),
                    eval_flags,
                )
            };
            // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `compiled`.
            let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) };
            if tag == qjs::JS_TAG_EXCEPTION {
                // SAFETY: `ctx_ptr` is live; clear the compile exception so
                // subsequent scripts compiled on this context start cleanly.
                unsafe {
                    let exc = qjs::JS_GetException(ctx_ptr);
                    qjs::JS_FreeValue(ctx_ptr, exc);
                }
                return None;
            }
            if tag != qjs::JS_TAG_FUNCTION_BYTECODE {
                // SAFETY: `compiled` is an owned non-exception value in `ctx_ptr`.
                unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
                return None;
            }
            let mut size = 0_u64;
            // SAFETY: `ctx_ptr` is live and `compiled` is a valid compiled script;
            // `JS_WriteObject` returns a `js_malloc` buffer copied and freed below.
            let data =
                unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, write_flags) };
            // SAFETY: `compiled` is uniquely owned here and released once.
            unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
            if data.is_null() {
                // SAFETY: `ctx_ptr` is live; clear any serialization exception.
                unsafe {
                    if qjs::JS_HasException(ctx_ptr) {
                        let exc = qjs::JS_GetException(ctx_ptr);
                        qjs::JS_FreeValue(ctx_ptr, exc);
                    }
                }
                return None;
            }
            let bytes = usize::try_from(size)
                .ok()
                // SAFETY: `data` points to `size` initialized bytes written by
                // `JS_WriteObject` until `js_free` runs below.
                .map(|len| unsafe { std::slice::from_raw_parts(data, len) }.to_vec());
            // SAFETY: `data` was allocated by `JS_WriteObject` on `ctx_ptr`.
            unsafe { qjs::js_free(ctx_ptr, data.cast()) };
            bytes.filter(|buf| buf.len() >= 6 && buf[1..5] != [0xff, 0xff, 0xff, 0xff])
        })
    }
}

thread_local! {
    static PRECOMPILER: RefCell<Option<Precompiler>> = const { RefCell::new(None) };
}

fn compile_bytecode(source: &str) -> Option<Vec<u8>> {
    PRECOMPILER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Precompiler::new();
        }
        slot.as_ref()?.compile(source)
    })
}

fn read_leb128(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result = 0_u32;
    let mut shift = 0_u32;
    for _ in 0..5 {
        let byte = *bytes.get(*pos)?;
        *pos += 1;
        result |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

/// Walks the `QuickJS-NG` atom table at the start of serialized bytecode to
/// locate the unique [`SENTINEL_FILENAME`] string atom (`JS_WriteString` span).
fn find_sentinel_filename_span(bytecode: &[u8]) -> Option<(u32, u16)> {
    if bytecode.len() < 6 {
        return None;
    }
    let mut pos = 5_usize;
    let atom_count = read_leb128(bytecode, &mut pos)?;
    let mut found: Option<(u32, u16)> = None;
    for _ in 0..atom_count {
        let type_byte = *bytecode.get(pos)?;
        pos += 1;
        if type_byte & 0x80 != 0 {
            if type_byte & 0x40 != 0 {
                let _ = read_leb128(bytecode, &mut pos)?;
            }
            continue;
        }
        let str_start = pos;
        let len_and_wide = read_leb128(bytecode, &mut pos)?;
        let char_len = usize::try_from(len_and_wide >> 1).ok()?;
        let is_wide = (len_and_wide & 1) != 0;
        let byte_len = if is_wide {
            char_len.checked_mul(2)?
        } else {
            char_len
        };
        let data_end = pos.checked_add(byte_len)?;
        let data = bytecode.get(pos..data_end)?;
        if type_byte == JS_ATOM_TYPE_STRING && !is_wide && data == SENTINEL_FILENAME.as_bytes() {
            if found.is_some() {
                return None;
            }
            found = Some((
                u32::try_from(str_start).ok()?,
                u16::try_from(data_end - str_start).ok()?,
            ));
        }
        pos = data_end;
    }
    found
}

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
    // `rquickjs/mod.rs` still loads `BOOTSTRAP` via `ExtensionFileSource::load()`;
    // keep it as Brotli JS source until that callsite switches to `core::eval_extension_file`.
    let allow_bytecode = !is_module && path != "rquickjs/bootstrap.js";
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
        Literal::byte_string(&encode(source, mangle_top_level, is_module, allow_bytecode)).into(),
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

fn brotli_compress(bytes: &[u8]) -> Vec<u8> {
    let quality = if cfg!(debug_assertions) {
        DEV_QUALITY
    } else {
        RELEASE_QUALITY
    };
    let mut compressed = Vec::with_capacity(bytes.len() / 4);
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, quality, WINDOW);
        writer
            .write_all(bytes)
            .expect("writing to an in-memory buffer cannot fail");
    }
    compressed
}

fn try_precompile(source: &[u8], is_cjs_wrapper: bool) -> Option<Vec<u8>> {
    if !cfg!(target_endian = "little") {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    let compiled_input = if is_cjs_wrapper {
        Cow::Owned(format!(
            "(function (exports, require, module, __filename, __dirname) {{{text}\n}})"
        ))
    } else {
        Cow::Borrowed(text)
    };
    let bytecode = compile_bytecode(&compiled_input)?;
    let (fn_offset, fn_len) = find_sentinel_filename_span(&bytecode)?;
    let compressed = brotli_compress(&bytecode);
    let (payload, mut flags) = if compressed.len() < bytecode.len() {
        (compressed.as_slice(), FLAG_COMPRESSED)
    } else {
        (bytecode.as_slice(), 0_u8)
    };
    if is_cjs_wrapper {
        flags |= FLAG_CJS_WRAPPER;
    }
    let mut out = Vec::with_capacity(PRECOMPILED_HEADER_LEN + payload.len());
    out.extend_from_slice(PRECOMPILED_MAGIC);
    out.push(flags);
    out.push(bytecode[0]);
    out.extend_from_slice(&fn_offset.to_le_bytes());
    out.extend_from_slice(&fn_len.to_le_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// The workspace release build override disables debug assertions for proc
/// macros, selecting release Brotli quality in release builds.
fn encode(source: &str, mangle_top_level: bool, is_module: bool, allow_bytecode: bool) -> Vec<u8> {
    let minified = minify(source, mangle_top_level, is_module);
    let bytes = minified.as_deref().unwrap_or(source.as_bytes());
    if allow_bytecode
        && !is_module
        && let Some(precompiled) = try_precompile(bytes, mangle_top_level)
    {
        return precompiled;
    }
    let compressed = brotli_compress(bytes);
    debug_assert!(!compressed.starts_with(PRECOMPILED_MAGIC));
    compressed
}

#[cfg(test)]
fn compress(source: &str, mangle_top_level: bool, is_module: bool) -> Vec<u8> {
    encode(source, mangle_top_level, is_module, true)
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

    #[test]
    fn precompiles_global_scripts_and_cjs_modules_with_sentinel_span() {
        use super::{FLAG_CJS_WRAPPER, PRECOMPILED_HEADER_LEN, PRECOMPILED_MAGIC, encode};

        let script = encode("globalThis.answer = 40 + 2;", false, false, true);
        assert!(script.starts_with(PRECOMPILED_MAGIC));
        assert!(script.len() > PRECOMPILED_HEADER_LEN);
        assert_eq!(script[8] & FLAG_CJS_WRAPPER, 0);
        let script_fn_len = u16::from_le_bytes([script[14], script[15]]);
        assert!(script_fn_len > 0);

        let cjs = encode("const x = 21; module.exports = x * 2;", true, false, true);
        assert!(cjs.starts_with(PRECOMPILED_MAGIC));
        assert_ne!(cjs[8] & FLAG_CJS_WRAPPER, 0);
        let cjs_fn_len = u16::from_le_bytes([cjs[14], cjs[15]]);
        assert!(cjs_fn_len > 0);

        let source_only = encode("globalThis.answer = 42;", false, false, false);
        assert!(!source_only.starts_with(PRECOMPILED_MAGIC));
        let mut decoded = Vec::new();
        brotli::Decompressor::new(source_only.as_slice(), 4096)
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, b"globalThis.answer=42;");
    }
}
