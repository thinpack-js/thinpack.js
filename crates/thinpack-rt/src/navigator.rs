//! Host facts for the JavaScript `navigator` global.
//!
//! Node's `internal/navigator` reads process metadata from its internal
//! binding rather than the public `process` object. Mirror that here so
//! replacing process properties does not affect `navigator`.

use std::sync::OnceLock;

use thinpack_ops::{OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[op_navigator_info()];

// Mirrors Node's major version in `crates/node/process/src/process.js`.
const NODE_MAJOR_VERSION: &str = "26";

/// Returns `platform\0arch\0nodeMajor\0hardwareConcurrency\0language`.
#[op2]
#[string]
pub(crate) fn op_navigator_info() -> String {
    format!(
        "{}\0{}\0{NODE_MAJOR_VERSION}\0{}\0{}",
        node_platform(),
        node_arch(),
        hardware_concurrency(),
        default_locale(),
    )
}

fn node_platform() -> &'static str {
    // Node's names differ from `std::env::consts::OS` for two targets.
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn hardware_concurrency() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// Reads the POSIX locale environment the way Node's V8/ICU default locale does.
fn default_locale() -> &'static str {
    static LOCALE: OnceLock<String> = OnceLock::new();
    LOCALE
        .get_or_init(|| {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(std::env::var_os)
                .map_or_else(
                    || "en-US".to_owned(),
                    |value| normalize_locale(&value.to_string_lossy()),
                )
        })
        .as_str()
}

fn normalize_locale(raw: &str) -> String {
    if raw.is_empty() {
        return "und".to_owned();
    }
    let (primary, variant) = raw
        .split_once('@')
        .map_or((raw, None), |(primary, variant)| (primary, Some(variant)));
    let base = primary.split('.').next().unwrap_or(primary);
    if base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        return "en-US".to_owned();
    }

    let mut parts = base.split(['_', '-']).filter(|part| !part.is_empty());
    let Some(language) = parts.next() else {
        return "und".to_owned();
    };
    let mut tag = language.to_ascii_lowercase();
    for part in parts {
        tag.push('-');
        if part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            tag.push_str(&part.to_ascii_uppercase());
        } else if part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            if let Some(first) = chars.next() {
                tag.push(first.to_ascii_uppercase());
                tag.extend(chars.map(|character| character.to_ascii_lowercase()));
            }
        } else {
            tag.push_str(part);
        }
    }
    if let Some(variant) = variant.filter(|variant| !variant.is_empty()) {
        tag.push_str("-x-lvariant-");
        tag.push_str(&variant.to_ascii_lowercase());
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::normalize_locale;

    #[test]
    fn normalizes_posix_locales_like_node() {
        assert_eq!(normalize_locale("en_US.UTF-8"), "en-US");
        assert_eq!(normalize_locale("fr_FR.UTF-8"), "fr-FR");
        assert_eq!(normalize_locale("zh_TW"), "zh-TW");
        assert_eq!(normalize_locale("C"), "en-US");
        assert_eq!(normalize_locale("C.UTF-8"), "en-US");
        assert_eq!(normalize_locale("POSIX"), "en-US");
        assert_eq!(normalize_locale(""), "und");
        assert_eq!(
            normalize_locale("pt_BR.UTF-8@euro"),
            "pt-BR-x-lvariant-euro"
        );
    }
}
