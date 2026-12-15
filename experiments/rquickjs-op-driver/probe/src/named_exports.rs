use std::fmt::Write as _;

pub(crate) fn append_named_exports(source: &mut String, names: &std::collections::BTreeSet<String>) {
    for name in names {
        if !is_export_name(name) {
            continue;
        }
        let _ = writeln!(source, "export const {name} = __exports__.{name};");
    }
    source.push_str("export default __exports__;\n");
}

/// Whether `name` can be declared by the facade source.
///
/// The lexer and `Object.keys` return every detected key, including `default`, keys that
/// are not identifiers, and reserved words. `default` is the facade's own default export,
/// `__exports__` is its binding, and the rest cannot be declared with `export const`.
fn is_export_name(name: &str) -> bool {
    if matches!(name, "default" | "__exports__") || is_reserved(name) {
        return false;
    }
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if is_identifier_start(first) => {}
        _ => return false,
    }
    bytes.all(is_identifier_part)
}

const fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

const fn is_identifier_part(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

/// Words that cannot appear as a binding name in a module (strict mode).
const RESERVED: &str = "arguments await break case catch class const continue debugger delete do \
else enum eval export extends false finally for function if implements import in instanceof \
interface let new null package private protected public return static super switch this throw \
true try typeof var void while with yield";

fn is_reserved(name: &str) -> bool {
    RESERVED.split_whitespace().any(|reserved| reserved == name)
}

