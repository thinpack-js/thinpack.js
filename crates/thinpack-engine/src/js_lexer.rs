//! Lightweight hand-rolled JavaScript lexer shared by runtime source transforms
//! and the `rquickjs` module scanner.

/// Kind of lexical token emitted by [`Lexer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// Identifier or keyword token.
    Word,
    /// Numeric literal token.
    Number,
    /// Single- or double-quoted string literal token.
    String,
    /// Regular expression literal token.
    Regex,
    /// Template literal token, including nested `${...}` expressions.
    Template,
    /// Punctuator token (with `=>`, `++`, `--`, and `?.` grouped as two bytes).
    Punct,
}

/// Byte span and kind of a token inside the lexer's source string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    /// Starting byte offset in the source string.
    pub start: usize,
    /// Exclusive ending byte offset in the source string.
    pub end: usize,
    /// Token classification.
    pub kind: TokenKind,
}

/// Context-sensitive JavaScript tokenizer that tracks enough state to distinguish
/// regular expression literals from division operators.
#[derive(Debug)]
pub struct Lexer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    regex_allowed: bool,
    pending_control_paren: bool,
    control_parens: Vec<bool>,
    prev_was_dot: bool,
}

impl<'a> Lexer<'a> {
    /// Creates a top-level lexer, skipping a leading `#!` hashbang line if present.
    #[must_use]
    pub fn new(source: &'a str) -> Self {
        let mut lexer = Self::nested(source);
        if lexer.bytes.starts_with(b"#!") {
            lexer.skip_line();
        }
        lexer
    }

    /// Creates a lexer for a nested slice (such as a template `${...}` expression)
    /// without hashbang handling.
    #[must_use]
    pub const fn nested(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            regex_allowed: true,
            pending_control_paren: false,
            control_parens: Vec::new(),
            prev_was_dot: false,
        }
    }

    /// Returns the source slice backing this lexer.
    #[must_use]
    pub const fn source(&self) -> &'a str {
        self.source
    }

    /// Returns the current byte cursor inside [`Self::source`].
    #[must_use]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// Advances past trivia and returns the next token, or `None` at EOF.
    pub fn next_token(&mut self) -> Option<Token> {
        self.skip_trivia();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let start = self.pos;
        let byte = self.bytes[self.pos];
        let (end, kind) = match byte {
            b'\'' | b'"' => {
                self.scan_string(byte);
                (self.pos, TokenKind::String)
            }
            b'`' => {
                self.pos += 1;
                self.scan_template();
                (self.pos, TokenKind::Template)
            }
            b'0'..=b'9' => {
                self.scan_number();
                (self.pos, TokenKind::Number)
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' | 0x80..=0xff => {
                self.scan_word();
                (self.pos, TokenKind::Word)
            }
            b'/' if self.regex_allowed && self.scan_regex() => (self.pos, TokenKind::Regex),
            _ => self.scan_punct(start),
        };
        self.finish_token(kind, start, end);
        Some(Token { start, end, kind })
    }

    fn skip_trivia(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c) {
                self.pos += 1;
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"//") {
                self.skip_line();
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"/*") {
                self.skip_block_comment();
                continue;
            }
            break;
        }
    }

    fn skip_line(&mut self) {
        match memchr::memchr(b'\n', &self.bytes[self.pos..]) {
            Some(offset) => self.pos += offset,
            None => self.pos = self.bytes.len(),
        }
    }

    fn skip_block_comment(&mut self) {
        self.pos += 2;
        while let Some(offset) = memchr::memchr(b'*', &self.bytes[self.pos..]) {
            self.pos += offset + 1;
            if self.bytes.get(self.pos) == Some(&b'/') {
                self.pos += 1;
                return;
            }
        }
        self.pos = self.bytes.len();
    }

    fn skip_char(&mut self) {
        if let Some(ch) = self.source[self.pos..].chars().next() {
            self.pos += ch.len_utf8();
        }
    }

    fn scan_string(&mut self, quote: u8) {
        self.pos += 1;
        while let Some(offset) = memchr::memchr2(quote, b'\\', &self.bytes[self.pos..]) {
            let byte = self.bytes[self.pos + offset];
            self.pos += offset + 1;
            if byte == b'\\' {
                self.skip_char();
            } else {
                return;
            }
        }
        self.pos = self.bytes.len();
    }

    fn scan_template(&mut self) {
        while let Some(offset) = memchr::memchr3(b'`', b'\\', b'$', &self.bytes[self.pos..]) {
            let byte = self.bytes[self.pos + offset];
            self.pos += offset + 1;
            match byte {
                b'\\' => self.skip_char(),
                b'`' => return,
                b'$' if self.bytes.get(self.pos) == Some(&b'{') => {
                    self.pos += 1;
                    self.skip_template_expression();
                }
                _ => {}
            }
        }
        self.pos = self.bytes.len();
    }

    fn skip_template_expression(&mut self) {
        let mut inner = Self::nested(&self.source[self.pos..]);
        let mut depth = 1usize;
        while depth > 0 {
            let Some(token) = inner.next_token() else {
                self.pos = self.bytes.len();
                return;
            };
            if token.kind == TokenKind::Punct {
                match &inner.source[token.start..token.end] {
                    "{" => depth += 1,
                    "}" => depth -= 1,
                    _ => {}
                }
            }
        }
        self.pos += inner.pos;
    }

    const fn scan_number(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    const fn scan_word(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80 {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn scan_regex(&mut self) -> bool {
        let start = self.pos;
        self.pos += 1;
        let mut in_class = false;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            match byte {
                b'\\' => {
                    self.pos += 1;
                    if matches!(self.bytes.get(self.pos), Some(b'\n' | b'\r') | None) {
                        break;
                    }
                    self.skip_char();
                }
                b'[' => {
                    in_class = true;
                    self.pos += 1;
                }
                b']' => {
                    in_class = false;
                    self.pos += 1;
                }
                b'/' if !in_class => {
                    self.pos += 1;
                    while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic()
                    {
                        self.pos += 1;
                    }
                    return true;
                }
                b'\n' | b'\r' => break,
                _ => self.pos += 1,
            }
        }
        self.pos = start + 1;
        false
    }

    fn scan_punct(&mut self, start: usize) -> (usize, TokenKind) {
        let bytes = self.bytes;
        let byte = bytes[start];
        let next = bytes.get(start + 1).copied();
        if matches!(
            (byte, next),
            (b'=', Some(b'>')) | (b'+', Some(b'+')) | (b'-', Some(b'-')) | (b'?', Some(b'.'))
        ) {
            self.pos = start + 2;
        } else {
            self.pos = start + 1;
        }
        (self.pos, TokenKind::Punct)
    }

    fn finish_token(&mut self, kind: TokenKind, start: usize, end: usize) {
        let text = &self.source[start..end];
        let was_dot = self.prev_was_dot;
        self.prev_was_dot = matches!(text, "." | "?.");
        match kind {
            TokenKind::Word => {
                let control = !was_dot
                    && matches!(text, "if" | "while" | "for" | "with" | "switch" | "catch");
                self.pending_control_paren = control;
                self.regex_allowed = !was_dot && keyword_allows_regex(text);
            }
            TokenKind::Number | TokenKind::String | TokenKind::Regex | TokenKind::Template => {
                self.pending_control_paren = false;
                self.regex_allowed = false;
            }
            TokenKind::Punct => match text {
                "(" => {
                    let pending = self.pending_control_paren;
                    self.control_parens.push(pending);
                    self.pending_control_paren = false;
                    self.regex_allowed = true;
                }
                ")" => {
                    let control = self.control_parens.pop().unwrap_or(false);
                    self.pending_control_paren = false;
                    self.regex_allowed = control;
                }
                "]" | "++" | "--" | "." | "?." => {
                    self.pending_control_paren = false;
                    self.regex_allowed = false;
                }
                _ => {
                    self.pending_control_paren = false;
                    self.regex_allowed = true;
                }
            },
        }
    }
}

/// Returns `true` when a `/` immediately following `word` starts a regex literal
/// rather than a division operator.
#[must_use]
pub fn keyword_allows_regex(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "throw"
            | "case"
            | "delete"
            | "void"
            | "typeof"
            | "new"
            | "in"
            | "instanceof"
            | "of"
            | "yield"
            | "await"
            | "else"
            | "do"
            | "extends"
            | "default"
            | "export"
    )
}
