//! In-place edit plan for TypeScript strip-only type erasure.
//!
//! Blanking replaces non-whitespace source characters with ASCII spaces while
//! preserving ECMAScript whitespace, line terminators, and UTF-16 code unit
//! positions. Fixed single-character substitutions (`;`, `(`, `)`) take
//! precedence over overlapping blank ranges.

use std::borrow::Cow;

use oxc_span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixedSubstitution {
    Semicolon,
    LeftParenthesis,
    RightParenthesis,
}

impl FixedSubstitution {
    const fn as_char(self) -> char {
        match self {
            Self::Semicolon => ';',
            Self::LeftParenthesis => '(',
            Self::RightParenthesis => ')',
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct EditOperation {
    span: Span,
    kind: EditKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Blank,
    Substitute(FixedSubstitution),
}

impl EditOperation {
    const fn priority(self) -> u8 {
        match self.kind {
            EditKind::Substitute(_) => 0,
            EditKind::Blank => 1,
        }
    }
}

#[derive(Default)]
pub(crate) struct EditPlan {
    operations: Vec<EditOperation>,
}

impl EditPlan {
    pub(crate) fn blank(&mut self, span: Span) {
        if span.start < span.end {
            self.operations.push(EditOperation {
                span,
                kind: EditKind::Blank,
            });
        }
    }

    pub(crate) fn substitute(&mut self, span: Span, replacement: FixedSubstitution) {
        if span.start < span.end {
            self.operations.push(EditOperation {
                span,
                kind: EditKind::Substitute(replacement),
            });
        }
    }

    pub(crate) fn render(mut self, source: &str) -> Cow<'_, str> {
        if self.operations.is_empty() {
            return Cow::Borrowed(source);
        }
        let normalized = normalize(&mut self.operations);
        let mut output = String::with_capacity(source.len());
        let mut cursor = 0usize;

        for operation in normalized {
            let start = operation.span.start as usize;
            let end = operation.span.end as usize;
            debug_assert!(start >= cursor && end <= source.len());
            if start > cursor {
                output.push_str(&source[cursor..start]);
            }
            match operation.kind {
                EditKind::Blank => push_blanked(&mut output, &source[start..end]),
                EditKind::Substitute(replacement) => {
                    let utf16_len = source[start..end]
                        .chars()
                        .map(char::len_utf16)
                        .sum::<usize>();
                    output.push(replacement.as_char());
                    for _ in 1..utf16_len {
                        output.push(' ');
                    }
                }
            }
            cursor = end;
        }

        if cursor < source.len() {
            output.push_str(&source[cursor..]);
        }
        Cow::Owned(output)
    }
}

/// Resolves overlaps so substitutions win over blanks and disjoint ranges are
/// ordered left-to-right.
fn normalize(operations: &mut [EditOperation]) -> Vec<EditOperation> {
    operations.sort_unstable_by_key(|op| (op.span.start, op.priority(), op.span.end));

    let mut substitutions: Vec<EditOperation> = Vec::new();
    let mut blanks: Vec<EditOperation> = Vec::new();

    for &op in operations.iter() {
        match op.kind {
            EditKind::Substitute(_) => {
                if substitutions
                    .last()
                    .is_some_and(|prev: &EditOperation| prev.span.end > op.span.start)
                {
                    continue;
                }
                substitutions.push(op);
            }
            EditKind::Blank => {
                if let Some(prev) = blanks.last_mut()
                    && prev.span.end >= op.span.start
                {
                    prev.span.end = prev.span.end.max(op.span.end);
                    continue;
                }
                blanks.push(op);
            }
        }
    }

    if substitutions.is_empty() {
        return blanks;
    }

    let mut result = Vec::with_capacity(blanks.len() + substitutions.len());
    let mut sub_index = 0usize;

    for blank in blanks {
        let mut pos = blank.span.start;
        while sub_index < substitutions.len() && substitutions[sub_index].span.end <= pos {
            result.push(substitutions[sub_index]);
            sub_index += 1;
        }
        while sub_index < substitutions.len()
            && substitutions[sub_index].span.start < blank.span.end
        {
            let sub = substitutions[sub_index];
            if sub.span.start > pos {
                result.push(EditOperation {
                    span: Span::new(pos, sub.span.start),
                    kind: EditKind::Blank,
                });
            }
            result.push(sub);
            pos = sub.span.end.max(pos);
            sub_index += 1;
        }
        if pos < blank.span.end {
            result.push(EditOperation {
                span: Span::new(pos, blank.span.end),
                kind: EditKind::Blank,
            });
        }
    }

    result.extend_from_slice(&substitutions[sub_index..]);
    result
}

fn push_blanked(output: &mut String, slice: &str) {
    if slice.is_ascii() {
        let bytes = slice.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let run_start = index;
            while index < bytes.len() && is_ascii_preserved_whitespace(bytes[index]) {
                index += 1;
            }
            if index > run_start {
                output.push_str(&slice[run_start..index]);
            }
            let blank_start = index;
            while index < bytes.len() && !is_ascii_preserved_whitespace(bytes[index]) {
                index += 1;
            }
            if index > blank_start {
                push_spaces(output, index - blank_start);
            }
        }
        return;
    }

    for character in slice.chars() {
        if is_ecmascript_whitespace_or_line_terminator(character) {
            output.push(character);
        } else {
            push_spaces(output, character.len_utf16());
        }
    }
}

const fn is_ascii_preserved_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ')
}

const fn is_ecmascript_whitespace_or_line_terminator(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn push_spaces(output: &mut String, count: usize) {
    const SPACES: &str = "                                                                ";
    let mut remaining = count;
    while remaining >= SPACES.len() {
        output.push_str(SPACES);
        remaining -= SPACES.len();
    }
    if remaining > 0 {
        output.push_str(&SPACES[..remaining]);
    }
}
