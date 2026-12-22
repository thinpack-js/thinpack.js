//! Node's TypeScript strip-only pass (the engine behind `amaro`).
//!
//! Packing uses this pass so `.ts` sources become JavaScript before they enter
//! the payload, and `node:module`'s `stripTypeScriptTypes` uses it at run time.
//! The pass erases type syntax in place instead of regenerating the source, so
//! line breaks and `Function#toString` output keep their shape.

use std::fmt;
use std::sync::{Arc, Mutex};

use swc_common::Span;
use swc_common::errors::{DiagnosticBuilder, Emitter, HANDLER, Handler};
use swc_common::source_map::SourceMap;
use swc_common::sync::Lrc;
use swc_ecma_parser::TsSyntax;
use swc_ts_fast_strip::{ErrorCode, Mode, Options, operate};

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

/// Strips TypeScript types in place with Node's strip-only rules.
///
/// `filename` is used only for diagnostics. Only erasable syntax is accepted:
/// enums, namespaces, parameter properties and other transform-only constructs
/// fail with [`ErrorKind::UnsupportedSyntax`].
///
/// # Errors
///
/// Returns a [`Error`] when the source contains transform-only TypeScript
/// syntax or cannot be parsed.
pub fn strip(source: String, filename: Option<&str>) -> Result<String, Error> {
    let source_map = Lrc::new(SourceMap::default());
    let diagnostics = Diagnostics::default();
    let seen = diagnostics.clone();
    let handler = Handler::with_emitter(true, false, Box::new(diagnostics));
    let options = Options {
        filename: filename.map(str::to_owned),
        // Node's `amaro` passes the same parser defaults: legacy decorators are
        // valid TypeScript, and `.tsx` stays off.
        parser: TsSyntax {
            decorators: true,
            ..TsSyntax::default()
        },
        mode: Mode::StripOnly,
        ..Options::default()
    };
    let result = HANDLER.set(&handler, || operate(&source_map, &handler, source, options));
    match result {
        Ok(output) => Ok(output.code),
        Err(error) => {
            let diagnostics = seen
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let message = if diagnostics.is_empty() {
                error.to_string()
            } else {
                diagnostics
                    .iter()
                    .map(|diagnostic| diagnostic.render(&source_map))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            Err(Error {
                kind: if matches!(error.code, ErrorCode::UnsupportedSyntax) {
                    ErrorKind::UnsupportedSyntax
                } else {
                    ErrorKind::Parse
                },
                message,
            })
        }
    }
}

#[derive(Clone, Debug)]
struct Diagnostic {
    span: Option<Span>,
    message: String,
}

impl Diagnostic {
    fn render(&self, source_map: &SourceMap) -> String {
        let Some(span) = self.span else {
            return self.message.clone();
        };
        let location = source_map.lookup_char_pos(span.lo());
        format!(
            "{}:{}: {}",
            location.line,
            location.col_display + 1,
            self.message
        )
    }
}

/// SWC emits through a sink; keep the messages so callers can report the
/// position of the construct they refuse.
#[derive(Clone, Default)]
struct Diagnostics(Arc<Mutex<Vec<Diagnostic>>>);

impl Emitter for Diagnostics {
    fn emit(&mut self, builder: &mut DiagnosticBuilder<'_>) {
        let message = builder
            .message
            .iter()
            .map(|message| message.0.as_str())
            .collect::<String>();
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Diagnostic {
                span: builder.span.primary_span(),
                message,
            });
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorKind, strip};

    #[test]
    fn erases_type_syntax_in_place() {
        let output = strip("let value: number = 1;".to_owned(), Some("value.ts")).unwrap();
        assert_eq!(output, "let value         = 1;");
    }

    #[test]
    fn rejects_transform_only_syntax() {
        let error = strip("enum Choice { A }".to_owned(), None).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnsupportedSyntax);
        assert!(error.message().contains("enum"), "{}", error.message());
    }

    #[test]
    fn reports_parse_errors() {
        let error = strip("const value: number = ;".to_owned(), None).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Parse);
    }
}
