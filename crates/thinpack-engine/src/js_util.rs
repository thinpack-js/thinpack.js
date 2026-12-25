use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use url::Url;

/// Quotes `value` as a double-quoted JavaScript string literal.
#[must_use]
pub fn js_string_literal(value: &str) -> String {
    let mut literal = String::with_capacity(value.len() + 2);
    literal.push('"');
    for character in value.chars() {
        match character {
            '"' => literal.push_str("\\\""),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                let _ = write!(literal, "\\u{:04x}", other as u32);
            }
            other => literal.push(other),
        }
    }
    literal.push('"');
    literal
}

/// Converts a host path or a drive-less virtual payload path to a `file:` URL.
#[must_use]
pub fn file_url_from_path(path: &Path) -> Option<Url> {
    Url::from_file_path(path)
        .ok()
        .or_else(|| virtual_file_url(path))
}

#[cfg(windows)]
fn virtual_file_url(path: &Path) -> Option<Url> {
    if !matches!(
        path.components().next(),
        Some(std::path::Component::RootDir)
    ) {
        return None;
    }
    // Use a drive to encode the path for Windows and then restore the portable URL.
    let mut prefixed = std::ffi::OsString::from("C:");
    prefixed.push(path.as_os_str());
    let url = Url::from_file_path(Path::new(&prefixed)).ok()?;
    let encoded_path = url.path().strip_prefix("/C:")?;
    Url::parse(&format!("file://{encoded_path}")).ok()
}

#[cfg(not(windows))]
const fn virtual_file_url(_path: &Path) -> Option<Url> {
    None
}

/// Inverse of [`file_url_from_path`]: the host or virtual path a `file:` URL names.
///
/// `Url::to_file_path` is the primary mapping; the fallback decodes the path of a
/// drive-less virtual `/app/...` URL, which it rejects on Windows.
#[must_use]
pub fn path_from_file_url(url: &Url) -> Option<PathBuf> {
    if let Ok(path) = url.to_file_path() {
        return Some(path);
    }
    (url.scheme() == "file").then(|| {
        let decoded = percent_decode_str(url.path()).decode_utf8_lossy();
        PathBuf::from(decoded.as_ref())
    })
}

/// Parses a `file:` URL string into its host or virtual path.
#[must_use]
pub fn path_from_file_url_str(url: &str) -> Option<PathBuf> {
    let parsed = Url::parse(url).ok()?;
    path_from_file_url(&parsed)
}
