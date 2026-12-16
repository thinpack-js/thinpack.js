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

const MIN_SOURCE_BYTES: usize = 64 * 1024;
const SCOPE_LIMIT: u32 = 60_000;

/// Rewrites `source` when one of its functions approaches `QuickJS`'s lexical
/// scope limit. Returns `None` when the source is small or no safe rewrite
/// applies.
pub(crate) fn transform_large_scopes(source: &str) -> Option<String> {
    if source.len() <= MIN_SOURCE_BYTES {
        return None;
    }
    transform_with_limit(source, SCOPE_LIMIT)
}

fn transform_with_limit(source: &str, scope_limit: u32) -> Option<String> {
    let mut lexer = Lexer::new(source);
    let mut scanner = Scanner::new(scope_limit);
    while let Some(token) = lexer.next_token() {
        scanner.process(&source[token.start..token.end], token.kind, token.start);
    }
    scanner.finish(source)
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
    const fn new(source: &'a str) -> Self {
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
            if self.pos == 0 && self.bytes.starts_with(b"#!") {
                self.skip_line();
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"//") {
                self.skip_line();
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"/*") {
                self.pos += 2;
                while self.pos < self.bytes.len() && !self.bytes[self.pos..].starts_with(b"*/") {
                    self.pos += 1;
                }
                self.pos = (self.pos + 2).min(self.bytes.len());
                continue;
            }
            break;
        }
    }

    const fn skip_line(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
            self.pos += 1;
        }
    }

    fn scan_string(&mut self, quote: u8) {
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            if byte == b'\\' {
                self.pos = (self.pos + 1).min(self.bytes.len());
            } else if byte == quote {
                break;
            }
        }
    }

    fn scan_template(&mut self) {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            match byte {
                b'\\' => self.pos = (self.pos + 1).min(self.bytes.len()),
                b'`' => break,
                b'$' if self.bytes.get(self.pos) == Some(&b'{') => {
                    self.pos += 1;
                    self.skip_template_expression();
                }
                _ => {}
            }
        }
    }

    fn skip_template_expression(&mut self) {
        let mut depth = 1usize;
        while self.pos < self.bytes.len() && depth > 0 {
            let byte = self.bytes[self.pos];
            match byte {
                b'\'' | b'"' => {
                    self.scan_string(byte);
                }
                b'`' => {
                    self.pos += 1;
                    self.scan_template();
                }
                b'/' if self.bytes[self.pos..].starts_with(b"//") => self.skip_line(),
                b'/' if self.bytes[self.pos..].starts_with(b"/*") => {
                    self.pos += 2;
                    while self.pos < self.bytes.len() && !self.bytes[self.pos..].starts_with(b"*/")
                    {
                        self.pos += 1;
                    }
                    self.pos = (self.pos + 2).min(self.bytes.len());
                }
                b'{' => {
                    depth += 1;
                    self.pos += 1;
                }
                b'}' => {
                    depth -= 1;
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
        }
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

    const fn scan_regex(&mut self) -> bool {
        let start = self.pos;
        self.pos += 1;
        let mut in_class = false;
        let mut escaped = false;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if escaped {
                escaped = false;
                self.pos += 1;
            } else if byte == b'\\' {
                escaped = true;
                self.pos += 1;
            } else if byte == b'[' {
                in_class = true;
                self.pos += 1;
            } else if byte == b']' {
                in_class = false;
                self.pos += 1;
            } else if byte == b'/' && !in_class {
                self.pos += 1;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic() {
                    self.pos += 1;
                }
                return true;
            } else if matches!(byte, b'\n' | b'\r') {
                break;
            } else {
                self.pos += 1;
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

struct FuncCtx {
    unsafe_seq: u64,
    scopes: u32,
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
    max_scopes: u32,
    funcs: Vec<FuncCtx>,
    braces: Vec<BraceKind>,
    parens: Vec<ParenKind>,
    function_headers: Vec<FunctionHeader>,
    pending: Pending,
    prev_was_dot: bool,
    edits: Vec<Edit>,
}

impl Scanner {
    fn new(scope_limit: u32) -> Self {
        Self {
            scope_limit,
            max_scopes: 2,
            funcs: vec![FuncCtx {
                unsafe_seq: 0,
                scopes: 2,
            }],
            braces: Vec::new(),
            parens: Vec::new(),
            function_headers: Vec::new(),
            pending: Pending::None,
            prev_was_dot: false,
            edits: Vec::new(),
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
        self.observe_scopes();
    }

    fn observe_scopes(&mut self) {
        if let Some(ctx) = self.funcs.last() {
            self.max_scopes = self.max_scopes.max(ctx.scopes);
        }
    }

    fn push_function(&mut self) {
        self.funcs.push(FuncCtx {
            unsafe_seq: 0,
            scopes: 2,
        });
        self.observe_scopes();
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
        self.observe_scopes();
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
            self.observe_scopes();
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
                self.observe_scopes();
                if self.funcs.len() > 1 {
                    self.funcs.pop();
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
                    self.edits.push(Edit {
                        pos: open,
                        len: 1,
                        text: "(()=>{",
                    });
                    self.edits.push(Edit {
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
        self.observe_scopes();
        if self.max_scopes <= self.scope_limit || self.edits.is_empty() {
            return None;
        }
        self.edits.sort_by_key(|edit| edit.pos);
        let mut output = String::with_capacity(source.len() + self.edits.len() * 5);
        let mut cursor = 0usize;
        for edit in &self.edits {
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
}
