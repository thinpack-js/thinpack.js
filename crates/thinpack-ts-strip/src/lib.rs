//! Node's TypeScript strip-only pass (matching `amaro` semantics on OXC).
//!
//! Packing uses this pass so `.ts` sources become JavaScript before they enter
//! the payload, and `node:module`'s `stripTypeScriptTypes` uses it at run time.
//! The pass erases type syntax in place instead of regenerating the source, so
//! line breaks and `Function#toString` output keep their shape.

mod edit;
mod erase;
mod token_cursor;

use std::borrow::Cow;
use std::fmt;

use oxc_allocator::Allocator;
use oxc_parser::config::TokensParserConfig;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;

/// How the strip pass classified a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The source uses transform-only TypeScript syntax that strip mode refuses.
    UnsupportedSyntax,
    /// The source is not valid TypeScript.
    Parse,
}

/// A diagnostic from the TypeScript strip pass.
#[derive(Clone, Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    /// The failure category.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The rendered diagnostic, including source positions when available.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Options controlling optional pack-time TypeScript erasure refinements.
#[derive(Default)]
pub struct StripOptions<'a> {
    /// Optional predicate returning `true` for module specifiers known to be
    /// side-effect-free (e.g. Node built-in modules) when an `import { type ... }`
    /// or `export { type ... }` statement contains exclusively type specifiers.
    pub erase_type_only_imports_from: Option<&'a dyn Fn(&str) -> bool>,
}

impl fmt::Debug for StripOptions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripOptions")
            .field(
                "erase_type_only_imports_from",
                &self.erase_type_only_imports_from.as_ref().map(|_| "<fn>"),
            )
            .finish()
    }
}

/// Strips TypeScript types in place with Node's strip-only rules.
///
/// `filename` is used only for diagnostics. Only erasable syntax is accepted:
/// enums, namespaces, parameter properties and other transform-only constructs
/// fail with [`ErrorKind::UnsupportedSyntax`].
///
/// # Errors
///
/// Returns an [`Error`] when the source contains transform-only TypeScript
/// syntax or cannot be parsed.
pub fn strip(source: String, filename: Option<&str>) -> Result<String, Error> {
    strip_with_options(source, filename, &StripOptions::default())
}

/// Strips TypeScript types in place with optional pack-time erasure refinements.
///
/// Behaves identically to [`strip`] when called with [`StripOptions::default()`].
///
/// # Errors
///
/// Returns an [`Error`] when the source contains transform-only TypeScript
/// syntax or cannot be parsed.
pub fn strip_with_options(
    source: String,
    _filename: Option<&str>,
    options: &StripOptions<'_>,
) -> Result<String, Error> {
    let allocator = Allocator::default();
    let parse_options = ParseOptions {
        preserve_parens: true,
        enable_ident_hashes: false,
        ..ParseOptions::default()
    };
    let parsed = Parser::new(&allocator, &source, SourceType::ts())
        .with_options(parse_options)
        .with_config(TokensParserConfig)
        .parse();

    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        let message = parsed
            .diagnostics
            .errors()
            .map(|diagnostic| {
                let offset = diagnostic
                    .labels
                    .first()
                    .map(|label| label.offset() as usize);
                render_diagnostic(&source, offset, &diagnostic.message)
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Error {
            kind: ErrorKind::Parse,
            message: if message.is_empty() {
                "Syntax error".to_owned()
            } else {
                message
            },
        });
    }

    match erase::erase(&parsed.program, &source, &parsed.tokens, options) {
        Ok(Cow::Borrowed(_)) => Ok(source),
        Ok(Cow::Owned(stripped)) => Ok(stripped),
        Err(diagnostics) => {
            let message = diagnostics
                .into_iter()
                .map(|diagnostic| {
                    render_diagnostic(
                        &source,
                        Some(diagnostic.span.start as usize),
                        diagnostic.kind.message(),
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Err(Error {
                kind: ErrorKind::UnsupportedSyntax,
                message,
            })
        }
    }
}

fn render_diagnostic(source: &str, offset: Option<usize>, message: &str) -> String {
    let Some(offset) = offset else {
        return message.to_owned();
    };
    let clamped = offset.min(source.len());
    let prefix = &source[..clamped];
    let mut line = 1usize;
    let mut line_start = 0usize;
    let bytes = prefix.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                line += 1;
                index += 1;
                line_start = index;
            }
            b'\r' => {
                line += 1;
                index += 1;
                if bytes.get(index) == Some(&b'\n') {
                    index += 1;
                }
                line_start = index;
            }
            _ => index += 1,
        }
    }
    let column = prefix[line_start..].chars().count() + 1;
    format!("{line}:{column}: {message}")
}

#[cfg(test)]
mod tests {
    use super::{ErrorKind, StripOptions, strip, strip_with_options};

    #[test]
    fn erases_type_syntax_in_place() {
        let output = strip("let value: number = 1;".to_owned(), Some("value.ts")).unwrap();
        assert_eq!(output, "let value         = 1;");
    }

    #[test]
    fn returns_plain_javascript_unchanged() {
        let source = "const answer = 42;\nexport default answer;\n".to_owned();
        let output = strip(source.clone(), None).unwrap();
        assert_eq!(output, source);
    }

    #[test]
    fn rejects_transform_only_syntax() {
        let cases = [
            ("enum Choice { A }", "enum"),
            ("const enum Choice { A }", "enum"),
            ("export enum Choice { A }", "enum"),
            ("namespace Foo { export const x = 1; }", "namespace"),
            ("import foo = require('./foo');", "import equals"),
            ("export = 42;", "export assignment"),
            (
                "class C { constructor(public x: number) {} }",
                "parameter property",
            ),
            ("const x = <number>value;", "angle-bracket"),
            ("const x = <const>value;", "angle-bracket"),
        ];
        for (source, expected) in cases {
            let error = strip(source.to_owned(), None).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::UnsupportedSyntax, "{source}");
            assert!(
                error.message().contains(expected),
                "{source}: {}",
                error.message()
            );
        }
    }

    #[test]
    fn allows_erasable_declarations_and_parenthesized_exponentiation() {
        let cases = [
            (
                "declare enum Choice { A }\nconst x = 1;",
                ";                        \nconst x = 1;",
            ),
            (
                "namespace Types { export interface Foo { a: number } }\nconst x = 1;",
                ";                                                     \nconst x = 1;",
            ),
            (
                "import type foo = require('./foo');\nconst x = 1;",
                ";                                  \nconst x = 1;",
            ),
            ("const x = (-1 as any) ** 2;", "const x = (-1       ) ** 2;"),
            ("const x = value as const;", "const x = value         ;"),
        ];
        for (source, expected) in cases {
            let output = strip(source.to_owned(), None).unwrap();
            assert_eq!(output, expected, "{source}");
        }
    }

    #[test]
    fn preserves_asi_and_directive_boundaries() {
        assert_eq!(
            strip("type T = number;\n'use strict';".to_owned(), None).unwrap(),
            ";               \n'use strict';"
        );
        assert_eq!(
            strip("if (ok) function f(): void;".to_owned(), None).unwrap(),
            "if (ok) ;                  "
        );
        assert_eq!(
            strip("const x = a as number\n(1)".to_owned(), None).unwrap(),
            "const x = a;         \n(1)"
        );
        assert_eq!(
            strip("const x = a satisfies T\n[0]".to_owned(), None).unwrap(),
            "const x = a;           \n[0]"
        );
        assert_eq!(
            strip(
                "class C {\n  a = 1\n  public [b]: number = 2\n}".to_owned(),
                None
            )
            .unwrap(),
            "class C {\n  a = 1\n  ;      [b]         = 2\n}"
        );
        assert_eq!(
            strip(
                "class C {\n  static: number\n  foo() {}\n}".to_owned(),
                None
            )
            .unwrap(),
            "class C {\n  static;       \n  foo() {}\n}"
        );
    }

    #[test]
    fn erases_imports_exports_classes_functions_and_multiline_arrows() {
        assert_eq!(
            strip("import { type A, B, type C } from './m';".to_owned(), None).unwrap(),
            "import {         B,        } from './m';"
        );
        assert_eq!(
            strip("export { type A, B } from './m';".to_owned(), None).unwrap(),
            "export {         B } from './m';"
        );
        assert_eq!(
            strip(
                "export type * from './m';\nexport const x = 1;".to_owned(),
                None
            )
            .unwrap(),
            ";                        \nexport const x = 1;"
        );
        assert_eq!(
            strip(
                "function f<T>(this: Foo, x?: T, ...rest: T[]): T { return x!; }".to_owned(),
                None
            )
            .unwrap(),
            "function f   (           x    , ...rest     )    { return x ; }"
        );
        assert_eq!(
            strip("let x!: number;".to_owned(), None).unwrap(),
            "let x         ;"
        );
        assert_eq!(
            strip(
                "abstract class C<T> extends Base<T> implements I<T> {\n  public readonly x?: number;\n  abstract m(): void;\n  override n?(): void {}\n}".to_owned(),
                None,
            ).unwrap(),
            "         class C    extends Base                    {\n                  x         ;\n                     \n           n ()       {}\n}"
        );
        assert_eq!(
            strip(
                "const f = async <T>\n(x: T): {\n  a: T;\n} => ({ a: x });".to_owned(),
                None
            )
            .unwrap(),
            "const f = async (  \n x       \n       \n) => ({ a: x });"
        );
    }

    #[test]
    fn preserves_utf16_columns_across_non_ascii_types() {
        // Astral character U+1F600 occupies 2 UTF-16 code units.
        let output = strip("let x: '😀' = 1;".to_owned(), None).unwrap();
        assert_eq!(output, "let x       = 1;");
    }

    #[test]
    fn reports_parse_errors() {
        let error = strip("const value: number = ;".to_owned(), None).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Parse);
    }

    #[test]
    fn erases_type_only_side_effect_free_imports_and_exports_when_enabled() {
        let is_builtin = |specifier: &str| matches!(specifier, "node:fs" | "http");
        let options = StripOptions {
            erase_type_only_imports_from: Some(&is_builtin),
        };

        // Default `strip` stays 100% Node `amaro`-compatible and preserves empty import/export forms.
        assert_eq!(
            strip(
                "import { type Stats } from 'node:fs';\nconsole.log(1);".to_owned(),
                None
            )
            .unwrap(),
            "import {            } from 'node:fs';\nconsole.log(1);"
        );
        assert_eq!(
            strip(
                "export { type Server } from 'http';\nexport const x = 1;".to_owned(),
                None
            )
            .unwrap(),
            "export {             } from 'http';\nexport const x = 1;"
        );

        // All-type-specifier imports/exports from matching specifiers are erased as statements.
        assert_eq!(
            strip_with_options(
                "import { type Stats } from 'node:fs';\nconsole.log(1);".to_owned(),
                None,
                &options
            )
            .unwrap(),
            ";                                    \nconsole.log(1);"
        );
        assert_eq!(
            strip_with_options(
                "import { type Stats, type Dirent } from 'node:fs';\nconsole.log(1);".to_owned(),
                None,
                &options
            )
            .unwrap(),
            ";                                                 \nconsole.log(1);"
        );
        assert_eq!(
            strip_with_options(
                "export { type Server } from 'http';\nexport const x = 1;".to_owned(),
                None,
                &options
            )
            .unwrap(),
            ";                                  \nexport const x = 1;"
        );
        assert_eq!(
            strip_with_options(
                "export { type Server, type IncomingMessage } from 'http';".to_owned(),
                None,
                &options
            )
            .unwrap(),
            ";                                                        "
        );
        // Line breaks and directive boundaries are preserved on multiline erasure.
        assert_eq!(
            strip_with_options(
                "import {\n  type Stats,\n} from 'node:fs';\n'use strict';".to_owned(),
                None,
                &options
            )
            .unwrap(),
            ";       \n             \n                 \n'use strict';"
        );

        // Bare side-effect imports, empty specifier lists, mixed value/type imports,
        // and non-matching specifiers remain intact.
        for (source, expected) in [
            ("import 'node:fs';", "import 'node:fs';"),
            ("import {} from 'node:fs';", "import {} from 'node:fs';"),
            ("export {} from 'http';", "export {} from 'http';"),
            (
                "import { type Stats, readFileSync } from 'node:fs';",
                "import {             readFileSync } from 'node:fs';",
            ),
            (
                "import fs, { type Stats } from 'node:fs';",
                "import fs, {            } from 'node:fs';",
            ),
            (
                "export { type Server, createServer } from 'http';",
                "export {              createServer } from 'http';",
            ),
            (
                "import { type Foo } from './side-effect.mjs';",
                "import {          } from './side-effect.mjs';",
            ),
            (
                "export { type Foo } from './side-effect.mjs';",
                "export {          } from './side-effect.mjs';",
            ),
        ] {
            let output = strip_with_options(source.to_owned(), None, &options).unwrap();
            assert_eq!(output, expected, "{source}");
        }
    }
}
