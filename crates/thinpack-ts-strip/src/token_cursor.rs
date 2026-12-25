//! Bounded token lookups over the parser's collected token stream.

use oxc_parser::{Kind, Token};
use oxc_span::Span;

#[derive(Clone, Copy)]
pub(crate) struct TokenCursor<'a> {
    source: &'a str,
    tokens: &'a [Token],
}

impl<'a> TokenCursor<'a> {
    pub(crate) fn new(source: &'a str, mut tokens: &'a [Token]) -> Self {
        while tokens.last().is_some_and(|token| token.kind().is_eof()) {
            tokens = &tokens[..tokens.len() - 1];
        }
        Self { source, tokens }
    }

    pub(crate) fn first_in_range(self, start: u32, end: u32) -> Option<Token> {
        self.tokens[self.index_containing_or_after(start)..]
            .iter()
            .copied()
            .take_while(|token| token.start() < end)
            .find(|token| token.start() >= start && token.end() <= end)
    }

    pub(crate) fn last_in_range(self, start: u32, end: u32) -> Option<Token> {
        let end_index = self.tokens.partition_point(|token| token.start() < end);
        self.tokens[..end_index]
            .iter()
            .copied()
            .rev()
            .take_while(|token| token.end() > start)
            .find(|token| token.start() >= start && token.end() <= end)
    }

    pub(crate) fn previous_before(self, position: u32) -> Option<Token> {
        self.index_containing_or_after(position)
            .checked_sub(1)
            .map(|index| self.tokens[index])
    }

    pub(crate) fn at_or_after(self, position: u32) -> Option<Token> {
        self.tokens
            .get(self.index_containing_or_after(position))
            .copied()
    }

    pub(crate) fn find_forward(self, start: u32, end: u32, kind: Kind) -> Option<Token> {
        self.tokens[self.index_containing_or_after(start)..]
            .iter()
            .copied()
            .take_while(|token| token.start() < end)
            .find(|token| token.start() >= start && token.end() <= end && token.kind() == kind)
    }

    pub(crate) fn find_backward(self, start: u32, end: u32, kind: Kind) -> Option<Token> {
        let end_index = self.tokens.partition_point(|token| token.start() < end);
        self.tokens[..end_index]
            .iter()
            .copied()
            .rev()
            .take_while(|token| token.end() > start)
            .find(|token| token.start() >= start && token.end() <= end && token.kind() == kind)
    }

    pub(crate) fn has_line_terminator(self, start: u32, end: u32) -> bool {
        self.source
            .get(start as usize..end as usize)
            .is_some_and(|slice| slice.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
    }

    pub(crate) fn leading_character_span(self, start: u32) -> Option<Span> {
        let character = self.source.get(start as usize..)?.chars().next()?;
        let len = u32::try_from(character.len_utf8()).ok()?;
        Some(Span::new(start, start + len))
    }

    pub(crate) fn trailing_character_span(self, end: u32) -> Option<Span> {
        let character = self.source.get(..end as usize)?.chars().next_back()?;
        let len = u32::try_from(character.len_utf8()).ok()?;
        Some(Span::new(end - len, end))
    }

    fn index_containing_or_after(self, position: u32) -> usize {
        self.tokens.partition_point(|token| token.end() <= position)
    }
}
