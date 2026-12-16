//! Runtime source rewrites for JavaScript constructs that exceed `QuickJS`'s
//! 16-bit lexical-scope operand.
//!
//! `QuickJS` assigns every lexical scope in a function a monotonically increasing
//! id stored in a `uint16_t` operand. A generated function with more than
//! 65,535 `if` statements and blocks wraps that id and starts resolving
//! variables in the wrong scope. Source that large can instead put each safe
//! `if`/`else` block behind an arrow IIFE: the block keeps its lexical scope and
//! the enclosing function keeps its own scope counter well below the limit.
//!
//! Wrapping is limited to blocks whose semantics survive the extra function
//! boundary. Blocks containing `var`, `return`, `break`, `continue`, `await`,
//! `yield`, `with`, direct `eval`, `function` or `class` stay untouched, since
//! those either escape the block or change scope when moved into an arrow.
//! Every other block is a plain lexical region, and an arrow preserves lexical
//! `this`, `arguments`, `super` and `new.target`.

use std::borrow::Cow;

const MIN_SOURCE_BYTES: usize = 64 * 1024;
// QuickJS stores lexical-scope operands in 16 bits (65,535 scopes). Keep a
// small margin below that limit for the scanner's conservative count.
const SCOPE_LIMIT: u32 = 64_800;

/// Rewrites runtime source for `QuickJS` limits.
///
/// 1. Unicode `/v` regex literals cannot contain literal `-`, `/`, or doubled
///    punctuators outside a character class in QuickJS-NG 0.18. Escape those
///    characters so the engine accepts the pattern with identical matching
///    semantics.
/// 2. Large generated functions near `QuickJS`'s 16-bit lexical-scope limit have
///    safe `if`/`else` blocks wrapped in arrow IIFEs.
pub(crate) fn transform_source(source: &str) -> Cow<'_, str> {
    let regex = rewrite_source(source);
    if let Some(scoped) = transform_large_scopes(&regex) {
        return Cow::Owned(scoped);
    }
    regex
}

/// Like [`transform_source`], reusing the caller's `String` allocation when no
/// rewrite is needed.
pub(crate) fn transform_source_owned(source: String) -> String {
    match transform_source(&source) {
        Cow::Borrowed(_) => source,
        Cow::Owned(transformed) => transformed,
    }
}

/// Applies only the Unicode `/v` regex rewrite. `CommonJS` execution wraps the
/// result through [`transform_large_scopes`] separately, so callers on that
/// path avoid scanning scopes twice.
pub(crate) fn rewrite_source(source: &str) -> Cow<'_, str> {
    rewrite_unicode_sets_regexes(source).map_or(Cow::Borrowed(source), Cow::Owned)
}

/// Like [`rewrite_source`], reusing the caller's `String` allocation when no
/// rewrite is needed.
pub(crate) fn rewrite_source_owned(source: String) -> String {
    match rewrite_source(&source) {
        Cow::Borrowed(_) => source,
        Cow::Owned(rewritten) => rewritten,
    }
}

/// Rewrites `source` when one of its functions approaches `QuickJS`'s lexical
/// scope limit. Returns `None` when the source is small or no safe rewrite
/// applies.
pub(crate) fn transform_large_scopes(source: &str) -> Option<String> {
    if source.len() <= MIN_SOURCE_BYTES {
        return None;
    }
    transform_with_limit(source, SCOPE_LIMIT)
}

fn rewrite_unicode_sets_regexes(source: &str) -> Option<String> {
    if !may_have_unicode_set_regex(source) {
        return None;
    }
    let mut lexer = Lexer::new(source);
    let mut edits = Vec::new();
    while let Some(token) = lexer.next_token() {
        if token.kind != TokenKind::Regex {
            continue;
        }
        let literal = &source[token.start..token.end];
        let Some(slash) = literal.rfind('/') else {
            continue;
        };
        if slash == 0 {
            continue;
        }
        let flags = &literal[slash + 1..];
        if !flags.contains('v') {
            continue;
        }
        let pattern = &literal[1..slash];
        let Some(rewritten) = rewrite_unicode_sets_pattern(pattern) else {
            continue;
        };
        edits.push((token.start + 1, token.start + slash, rewritten));
    }
    if edits.is_empty() {
        return None;
    }
    let mut output = String::with_capacity(source.len() + edits.len() * 6);
    let mut cursor = 0;
    for (start, end, replacement) in edits {
        output.push_str(&source[cursor..start]);
        output.push_str(&replacement);
        cursor = end;
    }
    output.push_str(&source[cursor..]);
    Some(output)
}

fn may_have_unicode_set_regex(source: &str) -> bool {
    let bytes = source.as_bytes();
    if !bytes.contains(&b'v') {
        return false;
    }
    let mut search_from = 0;
    while let Some(offset) = memchr::memchr(b'/', &bytes[search_from..]) {
        let slash = search_from + offset;
        let mut index = slash + 1;
        let mut saw_v = false;
        while index < bytes.len() && is_regex_flag(bytes[index]) {
            saw_v |= bytes[index] == b'v';
            index += 1;
        }
        if saw_v && (index == bytes.len() || !is_identifier_continue(bytes[index])) {
            return true;
        }
        search_from = slash + 1;
    }
    false
}

const fn is_regex_flag(byte: u8) -> bool {
    matches!(byte, b'd' | b'g' | b'i' | b'm' | b's' | b'u' | b'v' | b'y')
}

const fn is_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

fn rewrite_unicode_sets_pattern(pattern: &str) -> Option<String> {
    let bytes = pattern.as_bytes();
    let mut output = Vec::with_capacity(bytes.len() + 8);
    let mut index = 0;
    let mut class_depth = 0usize;
    let mut changed = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            output.push(byte);
            index += 1;
            if index >= bytes.len() {
                break;
            }
            let next = bytes[index];
            output.push(next);
            index += 1;
            if matches!(next, b'p' | b'P' | b'q' | b'u') && bytes.get(index) == Some(&b'{') {
                copy_delimited(bytes, &mut index, &mut output, b'{', b'}');
            } else if next == b'k' && bytes.get(index) == Some(&b'<') {
                copy_delimited(bytes, &mut index, &mut output, b'<', b'>');
            }
            continue;
        }
        if byte == b'[' {
            class_depth += 1;
            output.push(byte);
            index += 1;
            continue;
        }
        if byte == b']' && class_depth > 0 {
            class_depth -= 1;
            output.push(byte);
            index += 1;
            continue;
        }
        if class_depth > 0 {
            output.push(byte);
            index += 1;
            continue;
        }
        if byte == b'-' {
            output.extend_from_slice(b"\\x2d");
            changed = true;
            index += 1;
            continue;
        }
        if byte == b'/' {
            output.extend_from_slice(b"\\/");
            changed = true;
            index += 1;
            continue;
        }
        if is_doubled_literal_punctuation(byte) && bytes.get(index + 1) == Some(&byte) {
            output.extend_from_slice(b"\\x");
            output.push(hex_digit(byte >> 4));
            output.push(hex_digit(byte & 0xf));
            changed = true;
            index += 1;
            continue;
        }
        output.push(byte);
        index += 1;
    }
    changed.then(|| String::from_utf8(output).expect("rewritten pattern remains UTF-8"))
}

const fn is_doubled_literal_punctuation(byte: u8) -> bool {
    matches!(
        byte,
        b'&' | b'!' | b'#' | b'%' | b',' | b':' | b';' | b'<' | b'=' | b'>' | b'@' | b'`' | b'~'
    )
}

const fn hex_digit(value: u8) -> u8 {
    if value < 10 {
        b'0' + value
    } else {
        b'a' + (value - 10)
    }
}

fn copy_delimited(bytes: &[u8], index: &mut usize, output: &mut Vec<u8>, open: u8, close: u8) {
    let mut depth = 0usize;
    while *index < bytes.len() {
        let byte = bytes[*index];
        output.push(byte);
        *index += 1;
        if byte == b'\\' {
            if *index < bytes.len() {
                output.push(bytes[*index]);
                *index += 1;
            }
            continue;
        }
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
    }
}

fn transform_with_limit(source: &str, scope_limit: u32) -> Option<String> {
    if !may_exceed_scope_limit(source, scope_limit) {
        return None;
    }
    let mut lexer = Lexer::new(source);
    let mut scanner = Scanner::new(scope_limit);
    while let Some(token) = lexer.next_token() {
        scanner.process(&source[token.start..token.end], token.kind, token.start);
    }
    scanner.finish(source)
}

fn may_exceed_scope_limit(source: &str, scope_limit: u32) -> bool {
    let bytes = source.as_bytes();
    // Every lexical scope `Scanner` creates comes from a `{` block or one of
    // four keywords (`if`, `for`, `switch`, `catch`). Counting raw braces and
    // word-boundary matches overestimates tokens inside strings and comments,
    // so it stays an upper bound while skipping the full lexer for ordinary
    // large modules.
    let mut upper_bound = 2u32;
    let mut braces = 0u32;
    for _ in memchr::memchr_iter(b'{', bytes) {
        braces = braces.saturating_add(1);
    }
    if braces == 0 {
        return false;
    }
    upper_bound = upper_bound.saturating_add(braces);
    if upper_bound > scope_limit {
        return true;
    }
    for keyword in [&b"if"[..], b"for", b"switch", b"catch"] {
        for position in memchr::memmem::find_iter(bytes, keyword) {
            if position > 0 && is_word_byte(bytes[position - 1]) {
                continue;
            }
            if bytes
                .get(position + keyword.len())
                .is_some_and(|&byte| is_word_byte(byte))
            {
                continue;
            }
            upper_bound = upper_bound.saturating_add(1);
            if upper_bound > scope_limit {
                return true;
            }
        }
    }
    false
}

const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenKind {
    Word,
    Number,
    String,
    Regex,
    Template,
    Punct,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    start: usize,
    end: usize,
    kind: TokenKind,
}

struct Lexer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    regex_allowed: bool,
    pending_control_paren: bool,
    control_parens: Vec<bool>,
    prev_was_dot: bool,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str) -> Self {
        let mut lexer = Self::nested(source);
        if lexer.bytes.starts_with(b"#!") {
            lexer.skip_line();
        }
        lexer
    }

    const fn nested(source: &'a str) -> Self {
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

    fn next_token(&mut self) -> Option<Token> {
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

fn keyword_allows_regex(word: &str) -> bool {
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

#[derive(Clone, Copy)]
struct FuncCtx {
    unsafe_seq: u64,
    scopes: u32,
    edits_start: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParenKind {
    IfCondition,
    FunctionParams,
    Other,
}

struct FunctionHeader {
    saw_open: bool,
    ready: bool,
}

enum BraceKind {
    Candidate {
        open: usize,
        start_seq: u64,
        func_depth: usize,
    },
    FunctionBody,
    Other,
}

struct Edit {
    pos: usize,
    len: usize,
    text: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    None,
    IfCondition,
    Statement,
    ArrowBody,
}

struct Scanner {
    scope_limit: u32,
    funcs: Vec<FuncCtx>,
    braces: Vec<BraceKind>,
    parens: Vec<ParenKind>,
    function_headers: Vec<FunctionHeader>,
    pending: Pending,
    prev_was_dot: bool,
    pending_edits: Vec<Edit>,
    committed_edits: Vec<Edit>,
}

impl Scanner {
    fn new(scope_limit: u32) -> Self {
        Self {
            scope_limit,
            funcs: vec![FuncCtx {
                unsafe_seq: 0,
                scopes: 2,
                edits_start: 0,
            }],
            braces: Vec::new(),
            parens: Vec::new(),
            function_headers: Vec::new(),
            pending: Pending::None,
            prev_was_dot: false,
            pending_edits: Vec::new(),
            committed_edits: Vec::new(),
        }
    }

    fn current(&mut self) -> &mut FuncCtx {
        self.funcs.last_mut().expect("scanner has a root function")
    }

    fn mark_unsafe(&mut self) {
        self.current().unsafe_seq += 1;
    }

    fn bump_scope(&mut self, amount: u32) {
        self.current().scopes = self.current().scopes.saturating_add(amount);
    }

    fn push_function(&mut self) {
        self.funcs.push(FuncCtx {
            unsafe_seq: 0,
            scopes: 2,
            edits_start: self.pending_edits.len(),
        });
    }

    fn commit_function(&mut self, ctx: FuncCtx) {
        if ctx.scopes > self.scope_limit {
            self.committed_edits
                .extend(self.pending_edits.drain(ctx.edits_start..));
        } else {
            self.pending_edits.truncate(ctx.edits_start);
        }
    }

    fn process(&mut self, text: &str, kind: TokenKind, start: usize) {
        let was_dot = self.prev_was_dot;
        self.prev_was_dot = false;
        match kind {
            TokenKind::Word => self.process_word(text, was_dot),
            TokenKind::Punct => self.process_punct(text, start),
            TokenKind::Number | TokenKind::String | TokenKind::Regex | TokenKind::Template => {
                self.pending = Pending::None;
            }
        }
    }

    fn process_word(&mut self, text: &str, was_dot: bool) {
        self.pending = Pending::None;
        if was_dot {
            return;
        }
        match text {
            "if" => {
                self.bump_scope(1);
                self.pending = Pending::IfCondition;
            }
            "else" => self.pending = Pending::Statement,
            "function" => {
                self.mark_unsafe();
                self.function_headers.push(FunctionHeader {
                    saw_open: false,
                    ready: false,
                });
            }
            "class" | "var" | "return" | "break" | "continue" | "await" | "yield" | "with"
            | "eval" | "using" => self.mark_unsafe(),
            "for" | "switch" | "catch" => self.bump_scope(1),
            _ => {}
        }
    }

    fn process_punct(&mut self, text: &str, start: usize) {
        match text {
            "{" => self.open_brace(start),
            "}" => self.close_brace(start),
            "(" => self.open_paren(),
            ")" => self.close_paren(),
            "=>" => self.pending = Pending::ArrowBody,
            "." | "?." => {
                self.pending = Pending::None;
                self.prev_was_dot = true;
            }
            _ => self.pending = Pending::None,
        }
    }

    fn open_brace(&mut self, start: usize) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        if self
            .function_headers
            .last()
            .is_some_and(|header| header.ready)
        {
            self.function_headers.pop();
            self.braces.push(BraceKind::FunctionBody);
            self.push_function();
        } else if pending == Pending::ArrowBody {
            self.braces.push(BraceKind::FunctionBody);
            self.push_function();
        } else if pending == Pending::Statement {
            let start_seq = self.current().unsafe_seq;
            self.braces.push(BraceKind::Candidate {
                open: start,
                start_seq,
                func_depth: self.funcs.len(),
            });
            self.bump_scope(1);
        } else {
            self.braces.push(BraceKind::Other);
            self.bump_scope(1);
        }
    }

    fn close_brace(&mut self, start: usize) {
        self.pending = Pending::None;
        match self.braces.pop() {
            Some(BraceKind::FunctionBody) => {
                if self.funcs.len() > 1
                    && let Some(ctx) = self.funcs.pop()
                {
                    self.commit_function(ctx);
                }
            }
            Some(BraceKind::Candidate {
                open,
                start_seq,
                func_depth,
            }) => {
                if self.funcs.len() == func_depth
                    && self
                        .funcs
                        .last()
                        .is_some_and(|ctx| ctx.unsafe_seq == start_seq)
                {
                    self.pending_edits.push(Edit {
                        pos: open,
                        len: 1,
                        text: "(()=>{",
                    });
                    self.pending_edits.push(Edit {
                        pos: start,
                        len: 1,
                        text: "})();",
                    });
                }
            }
            Some(BraceKind::Other) | None => {}
        }
    }

    fn open_paren(&mut self) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        let kind = if pending == Pending::IfCondition {
            ParenKind::IfCondition
        } else if let Some(header) = self
            .function_headers
            .iter_mut()
            .rev()
            .find(|header| !header.saw_open && !header.ready)
        {
            header.saw_open = true;
            ParenKind::FunctionParams
        } else {
            ParenKind::Other
        };
        self.parens.push(kind);
    }

    fn close_paren(&mut self) {
        self.pending = Pending::None;
        match self.parens.pop() {
            Some(ParenKind::IfCondition) => self.pending = Pending::Statement,
            Some(ParenKind::FunctionParams) => {
                if let Some(header) = self
                    .function_headers
                    .iter_mut()
                    .rev()
                    .find(|header| header.saw_open && !header.ready)
                {
                    header.ready = true;
                }
            }
            Some(ParenKind::Other) | None => {}
        }
    }

    fn finish(mut self, source: &str) -> Option<String> {
        while let Some(ctx) = self.funcs.pop() {
            self.commit_function(ctx);
        }
        if self.committed_edits.is_empty() {
            return None;
        }
        self.committed_edits.sort_by_key(|edit| edit.pos);
        let mut output = String::with_capacity(source.len() + self.committed_edits.len() * 5);
        let mut cursor = 0usize;
        for edit in &self.committed_edits {
            if edit.pos < cursor || edit.pos + edit.len > source.len() {
                return None;
            }
            output.push_str(&source[cursor..edit.pos]);
            output.push_str(edit.text);
            cursor = edit.pos + edit.len;
        }
        output.push_str(&source[cursor..]);
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(source: &str, limit: u32) -> Option<String> {
        transform_with_limit(source, limit)
    }

    #[test]
    fn wraps_plain_if_and_else_blocks() {
        let source = "if (a) { let x = 1; } else { let y = 2; }";
        let transformed = wrap(source, 2).expect("wraps safe blocks");
        assert_eq!(
            transformed,
            "if (a) (()=>{ let x = 1; })(); else (()=>{ let y = 2; })();"
        );
    }

    #[test]
    fn skips_blocks_whose_semantics_escape_the_block() {
        for source in [
            "if (a) { var x = 1; }",
            "if (a) { break; }",
            "if (a) { continue; }",
            "if (a) { return x; }",
            "if (a) { await x; }",
            "if (a) { yield x; }",
            "if (a) { function f() {} }",
            "if (a) { class C {} }",
            "if (a) { eval('x'); }",
            "if (a) { with (x) { y; } }",
        ] {
            assert_eq!(wrap(source, 0), None, "must not wrap: {source}");
        }
    }

    #[test]
    fn ignores_braces_and_keywords_in_strings_comments_templates_and_regexes() {
        let source = r#"if (a) { const s = "{ if (x) { var y; } }"; // if (b) { var z; }
/* { return; } */ const r = /[}]\/{/g; const t = `x ${1 + { a: 2 }.a} {`; }
if (b) { let ok = 1; }"#;
        let transformed = wrap(source, 1).expect("wraps safe block");
        assert!(transformed.contains("if (a) (()=>{"));
        assert!(transformed.contains("if (b) (()=>{"));
        assert_eq!(transformed.matches("(()=>{").count(), 2);
    }

    #[test]
    fn nested_function_bodies_keep_their_own_safety_scope() {
        let source =
            "function outer() { if (a) { const f = () => { var x = 1; return x; }; f(); } }";
        let transformed = wrap(source, 2).expect("outer block is safe");
        assert_eq!(
            transformed,
            "function outer() { if (a) (()=>{ const f = () => { var x = 1; return x; }; f(); })(); }"
        );
    }

    #[test]
    fn function_declarations_make_the_containing_block_unsafe() {
        let source = "if (a) { function inner() {} }";
        assert_eq!(wrap(source, 0), None);
    }

    #[test]
    fn arrow_function_body_resets_scope_budget() {
        let source = "const f = () => { if (a) { let x = 1; } };";
        let transformed = wrap(source, 2).expect("encounters arrow context");
        assert!(transformed.contains("if (a) (()=>{ let x = 1; })();"));
    }

    #[test]
    fn rewrites_unicode_sets_regex_literals_without_touching_classes_or_division() {
        let source = r"const a = /-256(?:color)?$/iv;
const b = /a&&b/v;
const c = /[a&&b]/v;
const d = /a\/b/v;
const e = a / v / 2;
const f = /\p{ASCII_Hex_Digit}-/v;";
        let transformed = transform_source(source);
        assert!(
            transformed.contains(r"/\x2d256(?:color)?$/iv"),
            "{transformed}"
        );
        assert!(transformed.contains(r"/a\x26&b/v"), "{transformed}");
        assert!(transformed.contains(r"/[a&&b]/v"), "{transformed}");
        assert!(transformed.contains(r"/a\/b/v"), "{transformed}");
        assert!(
            transformed.contains("const e = a / v / 2;"),
            "{transformed}"
        );
        assert!(
            transformed.contains(r"/\p{ASCII_Hex_Digit}\x2d/v"),
            "{transformed}"
        );
    }

    #[test]
    fn skips_regex_lexer_without_a_unicode_set_flag_candidate() {
        assert!(!may_have_unicode_set_regex("const v = a / b;"));
        assert!(!may_have_unicode_set_regex(
            "const u = 'https://example.com/v3';"
        ));
        assert!(!may_have_unicode_set_regex("const r = /[a-z]+/gi;"));
        assert!(may_have_unicode_set_regex("const r = /[a-z]/v;"));
        assert!(may_have_unicode_set_regex("const r = /-/iv;"));
        assert!(may_have_unicode_set_regex("const r = /x/gv;"));
    }

    #[test]
    fn scope_prefilter_ignores_words_inside_identifiers() {
        let source = "function f() { const ifOnly = 1; const format = 2; }";
        assert!(!may_exceed_scope_limit(source, 3));
        assert!(may_exceed_scope_limit(source, 2));
    }

    #[test]
    fn skips_large_source_below_byte_threshold() {
        let mut source = String::from("if (a) {");
        source.push_str(&" ".repeat(100));
        source.push('}');
        assert_eq!(transform_large_scopes(&source), None);
    }

    #[test]
    fn wraps_a_generated_large_function() {
        let mut source = String::from("function validate(data) {\n");
        for index in 0..33_000 {
            use std::fmt::Write as _;
            writeln!(
                source,
                "if (data.p{index} !== undefined) {{ let v{index} = data.p{index}; }}"
            )
            .expect("write to string");
        }
        source.push_str("return true;\n}\n");
        let transformed = transform_large_scopes(&source).expect("transform huge function");
        assert!(transformed.len() > source.len());
        assert_eq!(transformed.matches("(()=>{").count(), 33_000);
        assert_eq!(transformed.matches("})();").count(), 33_000);
    }

    #[test]
    fn handles_multibyte_utf8_escapes_without_panicking() {
        let source = "if (a) { const s = \"\\é\\中\\😀\"; const t = `\\é\\中\\😀 ${\"\\😀\"}`; const r = /\\é\\中\\😀/; }";
        let transformed = wrap(source, 2).expect("wraps block containing multibyte escapes");
        assert_eq!(
            transformed,
            "if (a) (()=>{ const s = \"\\é\\中\\😀\"; const t = `\\é\\中\\😀 ${\"\\😀\"}`; const r = /\\é\\中\\😀/; })();"
        );

        // Unterminated literals ending right after a backslash + multibyte char must never panic.
        for unterminated in [
            "if (a) { let x = 1; } const s = \"\\é",
            "if (a) { let x = 1; } const s = \"\\😀",
            "if (a) { let x = 1; } const t = `\\中",
            "if (a) { let x = 1; } const r = /\\😀",
        ] {
            let transformed = wrap(unterminated, 2).expect("unterminated tail still wraps safe if");
            assert!(transformed.starts_with("if (a) (()=>{ let x = 1; })();"));
        }
    }

    #[test]
    fn handles_regex_literals_inside_template_expressions() {
        let source = r"if (a) { const t = `${/[}]/.test(s) ? s.replace(/}/g, '{') : a / b / c}`; const n = `${`inner ${/}/}`}`; }";
        let transformed = wrap(source, 2).expect("regex braces in template do not break block");
        assert_eq!(
            transformed,
            r"if (a) (()=>{ const t = `${/[}]/.test(s) ? s.replace(/}/g, '{') : a / b / c}`; const n = `${`inner ${/}/}`}`; })();"
        );
    }

    #[test]
    fn only_rewrites_functions_that_exceed_the_scope_limit() {
        let source = concat!(
            "function small() { if (a) { let x = 1; } }\n",
            "function large() {\n",
            "  function nestedSmall() { if (b) { let y = 2; } }\n",
            "  if (c) { let z = 3; }\n",
            "  if (d) { let w = 4; }\n",
            "}\n",
        );
        // `small` and `nestedSmall` each have 4 scopes (2 + `if` + `{`), while
        // `large` has 6 scopes (2 + 2 * (`if` + `{`)).
        let transformed = wrap(source, 4).expect("rewrites only the large function");
        assert!(transformed.contains("function small() { if (a) { let x = 1; } }"));
        assert!(transformed.contains("function nestedSmall() { if (b) { let y = 2; } }"));
        assert!(transformed.contains("if (c) (()=>{ let z = 3; })();"));
        assert!(transformed.contains("if (d) (()=>{ let w = 4; })();"));
        assert_eq!(transformed.matches("(()=>{").count(), 2);
    }

    #[test]
    fn prefilter_handles_optional_catch_and_single_statement_ifs() {
        assert!(!may_exceed_scope_limit("if (a) x; if (b) y;", 0));
        assert!(!may_exceed_scope_limit("if (a) { let x = 1; }", 10));

        // Optional catch binding `try {} catch {}` has 2 `{` and 0 `(` for 3 scopes.
        let optional_catch = "try {} catch {} try {} catch {} if (a) { let x = 1; }";
        let transformed = wrap(optional_catch, 9).expect("optional catch passes prefilter");
        assert!(transformed.ends_with("if (a) (()=>{ let x = 1; })();"));

        // Single-statement `if`s add scopes via `(` with only one `{` at the end.
        let many_ifs = "if (a) x; if (b) y; if (c) z; if (d) { let w = 1; }";
        let transformed = wrap(many_ifs, 6).expect("single-statement ifs pass prefilter");
        assert!(transformed.ends_with("if (d) (()=>{ let w = 1; })();"));
    }
}
