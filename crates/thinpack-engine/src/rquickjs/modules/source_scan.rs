use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use rquickjs::{Ctx, Exception};

use super::{ModuleEvalStep, ModuleLinkInfo, ModuleStore};
use crate::js_lexer::{Lexer, Token, TokenKind};
use crate::loader::ModuleFormat;
use crate::module::ModuleStatus;

fn may_contain_nul_escape(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0 => return true,
            b'\\' => match bytes.get(index + 1) {
                Some(b'0') => return true,
                Some(b'x') => {
                    if bytes[index + 2..].starts_with(b"00") {
                        return true;
                    }
                }
                Some(b'u') => {
                    let rest = &bytes[index + 2..];
                    if rest.starts_with(b"0000")
                        || rest.strip_prefix(b"{").is_some_and(|inner| {
                            let zeros = inner.iter().take_while(|&&byte| byte == b'0').count();
                            zeros > 0 && inner.get(zeros) == Some(&b'}')
                        })
                    {
                        return true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    false
}

/// Compiles a module source in `ctx` and registers it in `QuickJS`'s loaded module list.
pub(super) fn invalid_import_specifier_line(source: &str) -> Option<usize> {
    // Most sources contain none of the null-byte spellings; avoid lexing them.
    if !may_contain_nul_escape(source.as_bytes()) {
        return None;
    }
    let mut lexer = Lexer::new(source);
    let mut previous_word = None;
    while let Some(token) = lexer.next_token() {
        match token.kind {
            TokenKind::Word => previous_word = Some(&source[token.start..token.end]),
            TokenKind::String => {
                let literal = &source[token.start..token.end];
                if matches!(previous_word, Some("import" | "from"))
                    && string_literal_contains_nul(literal)
                {
                    let line = source[..token.start]
                        .bytes()
                        .filter(|&byte| byte == b'\n')
                        .count()
                        + 1;
                    return Some(line);
                }
                previous_word = None;
            }
            TokenKind::Punct | TokenKind::Number | TokenKind::Regex | TokenKind::Template => {
                previous_word = None;
            }
        }
    }
    None
}

/// Decodes enough of a string literal to detect a NUL code point, including
/// raw NUL bytes and the `\0`, `\x00`, `\u0000`, and `\u{0}` escapes.
fn string_literal_contains_nul(literal: &str) -> bool {
    let bytes = literal.as_bytes();
    let Some(&quote) = bytes.first() else {
        return false;
    };
    let mut index = 1;
    while index + 1 < bytes.len() {
        let byte = bytes[index];
        if byte == quote {
            return false;
        }
        if byte != b'\\' {
            if byte == 0 {
                return true;
            }
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escaped) = bytes.get(index) else {
            return false;
        };
        match escaped {
            b'0' => {
                if bytes.get(index + 1).is_none_or(|b| !b.is_ascii_digit()) {
                    return true;
                }
                index += 1;
            }
            b'x' => {
                if let Some(value) = two_hex_digits(bytes.get(index + 1), bytes.get(index + 2)) {
                    if value == 0 {
                        return true;
                    }
                    index += 3;
                } else {
                    index += 1;
                }
            }
            b'u' if bytes.get(index + 1) == Some(&b'{') => {
                let mut cursor = index + 2;
                let mut value = 0u32;
                let mut digits = 0usize;
                while let Some(&digit) = bytes.get(cursor) {
                    if digit == b'}' {
                        break;
                    }
                    let Some(hex) = hex_value(digit) else {
                        break;
                    };
                    value = value.saturating_mul(16).saturating_add(hex);
                    digits += 1;
                    cursor += 1;
                }
                if digits > 0 && bytes.get(cursor) == Some(&b'}') {
                    if value == 0 {
                        return true;
                    }
                    index = cursor + 1;
                } else {
                    index += 1;
                }
            }
            b'u' => {
                let value = four_hex_digits(bytes, index + 1);
                if let Some((value, next)) = value {
                    if value == 0 {
                        return true;
                    }
                    index = next;
                } else {
                    index += 1;
                }
            }
            b'\r' => {
                index += 1;
                if bytes.get(index) == Some(&b'\n') {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    false
}

fn two_hex_digits(first: Option<&u8>, second: Option<&u8>) -> Option<u8> {
    let high = hex_value(*first?)?;
    let low = hex_value(*second?)?;
    u8::try_from(high * 16 + low).ok()
}

fn four_hex_digits(bytes: &[u8], start: usize) -> Option<(u32, usize)> {
    let mut value = 0u32;
    for offset in 0..4 {
        value = value * 16 + hex_value(*bytes.get(start + offset)?)?;
    }
    Some((value, start + 4))
}

const fn hex_value(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

fn lex_tokens(source: &str) -> Vec<Token> {
    let mut lexer = Lexer::new(source);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next_token() {
        tokens.push(token);
    }
    tokens
}

fn analyze_module_source(source: &str) -> (bool, ModuleLinkInfo) {
    let tokens = lex_tokens(source);
    let has_tla = source.contains("await") && tokens_have_top_level_await(source, &tokens);
    let link_info = parse_module_link_info_from_tokens(source, &tokens);
    (has_tla, link_info)
}

fn template_has_top_level_await(template: &str) -> bool {
    if !template.contains("${") || !template.contains("await") {
        return false;
    }
    let bytes = template.as_bytes();
    let mut pos = 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                pos += 1;
                if let Some(ch) = template[pos..].chars().next() {
                    pos += ch.len_utf8();
                }
            }
            b'`' => return false,
            b'$' if bytes.get(pos + 1) == Some(&b'{') => {
                pos += 2;
                let mut inner = Lexer::nested(&template[pos..]);
                let mut tokens = Vec::new();
                let mut depth = 1usize;
                while depth > 0 {
                    let Some(token) = inner.next_token() else {
                        break;
                    };
                    if token.kind == TokenKind::Punct {
                        match &inner.source()[token.start..token.end] {
                            "{" => depth += 1,
                            "}" => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    tokens.push(token);
                }
                if tokens_have_top_level_await(inner.source(), &tokens) {
                    return true;
                }
                pos += inner.pos();
            }
            _ => pos += 1,
        }
    }
    false
}

#[cfg(test)]
pub(super) fn source_has_top_level_await(source: &str) -> bool {
    source.contains("await") && tokens_have_top_level_await(source, &lex_tokens(source))
}

#[expect(
    clippy::too_many_lines,
    reason = "single-pass lexical context tracking keeps top-level await detection consistent"
)]
fn tokens_have_top_level_await(source: &str, tokens: &[Token]) -> bool {
    let mut brace_stack = Vec::<bool>::new();
    let mut paren_stack = Vec::<bool>::new();
    let mut concise_arrows = Vec::<i32>::new();
    let mut nesting = 0_i32;
    let mut expect_function_body = false;
    let mut previous_end = 0usize;
    let mut previous_was_arrow = false;
    let mut previous_token = None;
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let text = &source[token.start..token.end];
        if !concise_arrows.is_empty() {
            let depth = concise_arrows.last().copied().unwrap_or(0);
            let boundary = nesting == depth
                && token.kind == TokenKind::Punct
                && matches!(text, "," | ";" | ")" | "]" | "}");
            let newline_statement = nesting == depth
                && previous_end < token.start
                && source[previous_end..token.start].contains('\n')
                && !previous_was_arrow
                && token.kind == TokenKind::Word
                && matches!(
                    text,
                    "export"
                        | "import"
                        | "const"
                        | "let"
                        | "var"
                        | "function"
                        | "class"
                        | "if"
                        | "for"
                        | "while"
                        | "do"
                        | "switch"
                        | "try"
                        | "throw"
                        | "return"
                        | "break"
                        | "continue"
                        | "debugger"
                        | "with"
                        | "await"
                );
            if boundary || newline_statement {
                while concise_arrows.last().is_some_and(|&d| d >= depth) {
                    concise_arrows.pop();
                }
            }
            while concise_arrows.last().is_some_and(|&d| d > nesting) {
                concise_arrows.pop();
            }
        }
        if expect_function_body && !(token.kind == TokenKind::Punct && text == "{") {
            expect_function_body = false;
        }
        match token.kind {
            TokenKind::Word => {
                if text == "await"
                    && concise_arrows.is_empty()
                    && !brace_stack.iter().any(|&is_function| is_function)
                {
                    return true;
                }
            }
            TokenKind::Punct => match text {
                "=>" => {
                    if tokens.get(index + 1).is_some_and(|next| {
                        next.kind == TokenKind::Punct && &source[next.start..next.end] == "{"
                    }) {
                        expect_function_body = true;
                    } else {
                        concise_arrows.push(nesting);
                    }
                }
                "(" => {
                    let function_params = previous_token.is_some_and(|previous: Token| {
                        previous.kind == TokenKind::Word
                            && !matches!(
                                &source[previous.start..previous.end],
                                "if" | "for"
                                    | "while"
                                    | "switch"
                                    | "catch"
                                    | "with"
                                    | "return"
                                    | "throw"
                                    | "typeof"
                                    | "void"
                                    | "delete"
                                    | "new"
                                    | "in"
                                    | "instanceof"
                                    | "case"
                                    | "await"
                                    | "yield"
                            )
                    });
                    paren_stack.push(function_params);
                    nesting += 1;
                }
                ")" => {
                    let function_params = paren_stack.pop().unwrap_or(false);
                    if function_params
                        && tokens.get(index + 1).is_some_and(|next| {
                            next.kind == TokenKind::Punct && &source[next.start..next.end] == "{"
                        })
                    {
                        expect_function_body = true;
                    }
                    nesting = (nesting - 1).max(0);
                }
                "{" => {
                    brace_stack.push(expect_function_body);
                    expect_function_body = false;
                    nesting += 1;
                }
                "}" => {
                    brace_stack.pop();
                    nesting = (nesting - 1).max(0);
                }
                "[" => nesting += 1,
                "]" => nesting = (nesting - 1).max(0),
                _ => {}
            },
            TokenKind::Template => {
                if concise_arrows.is_empty()
                    && !brace_stack.iter().any(|&is_function| is_function)
                    && template_has_top_level_await(text)
                {
                    return true;
                }
            }
            TokenKind::String | TokenKind::Number | TokenKind::Regex => {}
        }
        previous_was_arrow = token.kind == TokenKind::Punct && text == "=>";
        previous_end = token.end;
        previous_token = Some(token);
        index += 1;
    }
    false
}

pub(super) fn module_has_top_level_await(
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
) -> bool {
    let (has_link_info, source) = {
        let store = modules.borrow();
        if let Some(&value) = store.top_level_await.get(specifier) {
            return value;
        }
        (
            store.link_info.contains_key(specifier),
            store.sources.get(specifier).cloned(),
        )
    };
    let (value, link_info) = match source {
        Some(source) if matches!(source.format, ModuleFormat::JavaScript) => {
            if !source.code.contains("await") {
                (false, None)
            } else if has_link_info {
                (
                    tokens_have_top_level_await(&source.code, &lex_tokens(&source.code)),
                    None,
                )
            } else {
                let (has_tla, info) = analyze_module_source(&source.code);
                (has_tla, Some(Rc::new(info)))
            }
        }
        Some(_) => (false, None),
        None => (true, None),
    };
    let mut store = modules.borrow_mut();
    store.top_level_await.insert(specifier.to_owned(), value);
    if let Some(info) = link_info {
        store.link_info.insert(specifier.to_owned(), info);
    }
    value
}

fn simple_string_value(literal: &str) -> Option<String> {
    let bytes = literal.as_bytes();
    if bytes.len() < 2 || !matches!(bytes[0], b'\'' | b'"') {
        return None;
    }
    let inner = &literal[1..literal.len() - 1];
    if inner.contains('\\') {
        return None;
    }
    Some(inner.to_owned())
}

fn link_token_name(tokens: &[Token], source: &str, index: usize) -> Option<String> {
    let token = *tokens.get(index)?;
    let text = &source[token.start..token.end];
    match token.kind {
        TokenKind::Word => Some(text.to_owned()),
        TokenKind::String => simple_string_value(text),
        _ => None,
    }
}

fn token_text<'a>(tokens: &[Token], source: &'a str, index: usize) -> Option<&'a str> {
    tokens
        .get(index)
        .map(|token| &source[token.start..token.end])
}

fn skip_export_statement(tokens: &[Token], source: &str, start: usize) -> usize {
    let mut index = start;
    let mut depth = 0_i32;
    let mut seen = false;
    while index < tokens.len() {
        let token = tokens[index];
        let text = &source[token.start..token.end];
        if token.kind == TokenKind::Punct {
            match text {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                ";" if depth == 0 => return index + 1,
                _ => {}
            }
        } else if depth == 0
            && token.kind == TokenKind::Word
            && seen
            && matches!(text, "export" | "import")
        {
            return index;
        }
        seen = true;
        index += 1;
    }
    index
}

fn parse_simple_var_decl(
    tokens: &[Token],
    source: &str,
    mut index: usize,
) -> Option<(Vec<String>, usize)> {
    let mut names = Vec::new();
    loop {
        let token = *tokens.get(index)?;
        if token.kind != TokenKind::Word {
            return None;
        }
        names.push(source[token.start..token.end].to_owned());
        index += 1;
        let separator = token_text(tokens, source, index)?;
        match separator {
            "=" => {
                index += 1;
                let mut depth = 0_i32;
                let mut consumed = false;
                let mut previous_end = tokens.get(index.wrapping_sub(1))?.end;
                loop {
                    let Some(token) = tokens.get(index).copied() else {
                        return Some((names, index));
                    };
                    let text = &source[token.start..token.end];
                    if depth == 0
                        && token.kind == TokenKind::Word
                        && consumed
                        && matches!(
                            text,
                            "export"
                                | "import"
                                | "const"
                                | "let"
                                | "var"
                                | "function"
                                | "class"
                                | "if"
                                | "for"
                                | "while"
                                | "do"
                                | "switch"
                                | "try"
                                | "throw"
                                | "return"
                                | "break"
                                | "continue"
                                | "debugger"
                                | "with"
                        )
                        && (text == "export" || source[previous_end..token.start].contains('\n'))
                    {
                        return Some((names, index));
                    }
                    if token.kind == TokenKind::Punct {
                        match text {
                            "{" | "(" | "[" => depth += 1,
                            "}" | ")" | "]" => {
                                if depth > 0 {
                                    depth -= 1;
                                }
                            }
                            "," if depth == 0 => {
                                index += 1;
                                break;
                            }
                            ";" if depth == 0 => {
                                index += 1;
                                return Some((names, index));
                            }
                            _ => {}
                        }
                    }
                    consumed = true;
                    previous_end = token.end;
                    index += 1;
                }
            }
            "," => index += 1,
            ";" => return Some((names, index + 1)),
            _ => return None,
        }
    }
}

fn parse_import_statement(
    tokens: &[Token],
    source: &str,
    start: usize,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let mut index = start + 1;
    let Some(first) = tokens.get(index).copied() else {
        return start + 1;
    };
    let first_text = &source[first.start..first.end];
    if first.kind == TokenKind::Punct && matches!(first_text, "(" | ".") {
        return index;
    }
    if first.kind == TokenKind::String {
        return index + 1;
    }
    let mut required = Vec::new();
    if tokens
        .get(index)
        .is_some_and(|token| token.kind == TokenKind::Word)
        && token_text(tokens, source, index) != Some("from")
    {
        let Some(word) = token_text(tokens, source, index) else {
            return start + 1;
        };
        if matches!(word, "defer" | "source") {
            return index;
        }
        required.push("default".to_owned());
        index += 1;
        if token_text(tokens, source, index) == Some(",") {
            index += 1;
        }
    }
    match tokens.get(index).copied() {
        Some(token) if token.kind == TokenKind::Punct && &source[token.start..token.end] == "{" => {
            index += 1;
            while index < tokens.len() {
                let token = tokens[index];
                let text = &source[token.start..token.end];
                if token.kind == TokenKind::Punct && text == "}" {
                    index += 1;
                    break;
                }
                if token.kind == TokenKind::Punct && text == "," {
                    index += 1;
                    continue;
                }
                let Some(name) = link_token_name(tokens, source, index) else {
                    let mut depth = 1_i32;
                    index += 1;
                    while index < tokens.len() && depth > 0 {
                        let token = tokens[index];
                        if token.kind == TokenKind::Punct {
                            match &source[token.start..token.end] {
                                "{" => depth += 1,
                                "}" => depth -= 1,
                                _ => {}
                            }
                        }
                        index += 1;
                    }
                    return index;
                };
                required.push(name);
                index += 1;
                if token_text(tokens, source, index) == Some("as") {
                    index += 2;
                }
            }
        }
        Some(token) if token.kind == TokenKind::Punct && &source[token.start..token.end] == "*" => {
            index += 1;
            if token_text(tokens, source, index) == Some("as") {
                index += 2;
            }
        }
        _ => {}
    }
    if token_text(tokens, source, index) == Some("from") {
        index += 1;
        if let Some(token) = tokens.get(index).copied()
            && token.kind == TokenKind::String
        {
            if let Some(specifier) = simple_string_value(&source[token.start..token.end]) {
                for name in required {
                    requirements.push((specifier.clone(), name));
                }
            }
            index += 1;
        }
    }
    index.max(start + 1)
}

fn parse_export_statement(
    tokens: &[Token],
    source: &str,
    start: usize,
    exports: &mut BTreeSet<String>,
    complete: &mut bool,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let after_export = start + 1;
    let Some(next) = tokens.get(after_export).copied() else {
        *complete = false;
        return start + 1;
    };
    let next_text = &source[next.start..next.end];
    if next.kind == TokenKind::Word {
        match next_text {
            "default" => {
                exports.insert("default".to_owned());
                return after_export + 1;
            }
            "const" | "let" | "var" => {
                if let Some((names, end)) = parse_simple_var_decl(tokens, source, after_export + 1)
                {
                    exports.extend(names);
                    return end;
                }
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
            "function" => {
                if let Some((name, end)) = parse_export_function(tokens, source, after_export + 1) {
                    exports.insert(name);
                    return end;
                }
                *complete = false;
                return after_export + 1;
            }
            "async" => {
                if token_text(tokens, source, after_export + 1) == Some("function")
                    && let Some((name, end)) =
                        parse_export_function(tokens, source, after_export + 2)
                {
                    exports.insert(name);
                    return end;
                }
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
            "class" => {
                let index = after_export + 1;
                if let Some(token) = tokens.get(index)
                    && token.kind == TokenKind::Word
                    && token_text(tokens, source, index) != Some("extends")
                {
                    exports.insert(source[token.start..token.end].to_owned());
                    return index + 1;
                }
                *complete = false;
                return index;
            }
            _ => {
                *complete = false;
                return skip_export_statement(tokens, source, after_export + 1);
            }
        }
    }
    if next.kind == TokenKind::Punct && next_text == "{" {
        return parse_named_export_list(
            tokens,
            source,
            after_export,
            exports,
            complete,
            requirements,
        );
    }
    if next.kind == TokenKind::Punct && next_text == "*" {
        let mut index = after_export + 2;
        if token_text(tokens, source, index) == Some("as") {
            index += 1;
            if let Some(name) = link_token_name(tokens, source, index) {
                exports.insert(name);
                index += 1;
            } else {
                *complete = false;
            }
        } else {
            *complete = false;
        }
        if token_text(tokens, source, index) == Some("from") {
            index += 1;
            if let Some(token) = tokens.get(index)
                && token.kind == TokenKind::String
            {
                index += 1;
            } else {
                *complete = false;
            }
        }
        return index;
    }
    *complete = false;
    skip_export_statement(tokens, source, after_export + 1)
}

fn parse_export_function(tokens: &[Token], source: &str, start: usize) -> Option<(String, usize)> {
    let mut index = start;
    if token_text(tokens, source, index) == Some("*") {
        index += 1;
    }
    let name = link_token_name(tokens, source, index)?;
    Some((name, index + 1))
}

fn parse_named_export_list(
    tokens: &[Token],
    source: &str,
    start: usize,
    exports: &mut BTreeSet<String>,
    complete: &mut bool,
    requirements: &mut Vec<(String, String)>,
) -> usize {
    let mut index = start + 1;
    let mut entries = Vec::<(String, String)>::new();
    let mut ok = true;
    loop {
        let Some(token) = tokens.get(index).copied() else {
            ok = false;
            break;
        };
        let text = &source[token.start..token.end];
        if token.kind == TokenKind::Punct && text == "}" {
            index += 1;
            break;
        }
        if token.kind == TokenKind::Punct && text == "," {
            index += 1;
            continue;
        }
        let Some(source_name) = link_token_name(tokens, source, index) else {
            ok = false;
            break;
        };
        index += 1;
        let mut exported = source_name.clone();
        if token_text(tokens, source, index) == Some("as") {
            index += 1;
            let Some(alias) = link_token_name(tokens, source, index) else {
                ok = false;
                break;
            };
            exported = alias;
            index += 1;
        }
        entries.push((source_name, exported));
    }
    if !ok {
        *complete = false;
        while index < tokens.len() {
            let token = tokens[index];
            index += 1;
            if token.kind == TokenKind::Punct && &source[token.start..token.end] == "}" {
                break;
            }
        }
        return index;
    }
    if token_text(tokens, source, index) == Some("from") {
        index += 1;
        if let Some(token) = tokens.get(index).copied()
            && token.kind == TokenKind::String
        {
            let specifier = simple_string_value(&source[token.start..token.end]);
            index += 1;
            for (source_name, exported) in entries {
                exports.insert(exported);
                if let Some(specifier) = &specifier {
                    requirements.push((specifier.clone(), source_name));
                }
            }
        } else {
            *complete = false;
        }
    } else {
        for (_, exported) in entries {
            exports.insert(exported);
        }
    }
    index
}

fn parse_module_link_info_from_tokens(source: &str, tokens: &[Token]) -> ModuleLinkInfo {
    let mut exports = BTreeSet::new();
    let mut complete = true;
    let mut requirements = Vec::new();
    let mut index = 0;
    let mut depth = 0_i32;
    while index < tokens.len() {
        let token = tokens[index];
        if token.kind == TokenKind::Punct {
            match &source[token.start..token.end] {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" if depth > 0 => depth -= 1,
                _ => {}
            }
            index += 1;
            continue;
        }
        if depth == 0 && token.kind == TokenKind::Word {
            match &source[token.start..token.end] {
                "import" => {
                    index = parse_import_statement(tokens, source, index, &mut requirements);
                }
                "export" => {
                    let next = parse_export_statement(
                        tokens,
                        source,
                        index,
                        &mut exports,
                        &mut complete,
                        &mut requirements,
                    );
                    index = next.max(index + 1);
                }
                _ => index += 1,
            }
        } else {
            index += 1;
        }
    }
    ModuleLinkInfo {
        requirements,
        exports: complete.then_some(exports),
    }
}

fn module_link_info(modules: &Rc<RefCell<ModuleStore>>, specifier: &str) -> Rc<ModuleLinkInfo> {
    let (has_tla, source) = {
        let store = modules.borrow();
        if let Some(info) = store.link_info.get(specifier).cloned() {
            return info;
        }
        (
            store.top_level_await.contains_key(specifier),
            store.sources.get(specifier).cloned(),
        )
    };
    let (info, tla) = match source {
        Some(source) if matches!(source.format, ModuleFormat::Json) => {
            let mut exports = BTreeSet::new();
            exports.insert("default".to_owned());
            (
                ModuleLinkInfo {
                    requirements: Vec::new(),
                    exports: Some(exports),
                },
                Some(false),
            )
        }
        Some(source) => {
            if has_tla {
                (
                    parse_module_link_info_from_tokens(&source.code, &lex_tokens(&source.code)),
                    None,
                )
            } else {
                let (has_tla, info) = analyze_module_source(&source.code);
                (info, Some(has_tla))
            }
        }
        None => (ModuleLinkInfo::default(), None),
    };
    let info = Rc::new(info);
    let mut store = modules.borrow_mut();
    store
        .link_info
        .insert(specifier.to_owned(), Rc::clone(&info));
    if let Some(value) = tla {
        store.top_level_await.insert(specifier.to_owned(), value);
    }
    info
}

pub(super) fn validate_module_links(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    steps: &[ModuleEvalStep],
) -> rquickjs::Result<()> {
    for step in steps {
        for specifier in &step.specifiers {
            if matches!(modules.borrow().status(specifier), ModuleStatus::Evaluated) {
                continue;
            }
            let info = module_link_info(modules, specifier);
            for (from, export_name) in &info.requirements {
                let target = {
                    let store = modules.borrow();
                    store.dependencies.get(specifier).and_then(|dependencies| {
                        dependencies
                            .iter()
                            .find(|dependency| dependency.specifier == *from)
                            .map(|dependency| dependency.resolved.clone())
                    })
                };
                let Some(target) = target else {
                    continue;
                };
                let target_info = module_link_info(modules, &target);
                if let Some(exports) = &target_info.exports
                    && !exports.contains(export_name)
                {
                    let message = format!(
                        "The requested module '{from}' does not provide an export named '{export_name}'"
                    );
                    let line = modules.borrow().specifier_line(specifier, from);
                    let stack = format!("SyntaxError: {message}\n    at {specifier}:{line}:1");
                    let _ = Exception::throw_syntax(ctx, &message);
                    let exception = ctx.catch();
                    if let Some(object) = exception.as_object() {
                        let _ = object.set("stack", stack);
                    }
                    return Err(ctx.throw(exception));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn contains_identifier(text: &str, identifier: &str) -> bool {
    if identifier.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let is_ident_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80;
    let mut offset = 0;
    while let Some(index) = text[offset..].find(identifier) {
        let start = offset + index;
        let end = start + identifier.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}
