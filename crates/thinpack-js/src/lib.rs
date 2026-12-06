//! Compile-time Brotli compression for the embedded JavaScript sources.
//!
//! [`js!`] embeds compressed sources in the runtime binary. `deno_core`
//! decompresses each module the first time it loads it.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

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
    // The source is JavaScript text, and the engine decodes it as UTF-8 when the module
    // loads. ASCII was enough for Node's `lib/`; undici's bundle carries an author name in a
    // licence header, and rewriting a vendored file to satisfy a build assertion is worse.
    assert!(
        std::str::from_utf8(&source).is_ok(),
        "{path}: embedded JavaScript must be UTF-8"
    );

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
        Literal::byte_string(&compress(&source)).into(),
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

fn compress(source: &[u8]) -> Vec<u8> {
    // Cargo sets PROFILE for build scripts. Rustc normally expands proc macros
    // without it, so fall back to the assertions setting of the macro build.
    let release =
        env::var("PROFILE").map_or(!cfg!(debug_assertions), |profile| profile == "release");
    let quality = if release {
        RELEASE_QUALITY
    } else {
        DEV_QUALITY
    };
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
