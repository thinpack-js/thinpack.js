/// Returns `true` when `source` contains ECMAScript module syntax.
///
/// Delegates to `thinpack_engine::is_esm_syntax` so valid `CommonJS` wrapper
/// syntax stays `CommonJS` and syntax that only parses as a module runs as ESM.
pub(crate) fn is_esm_source(source: &str) -> bool {
    thinpack_engine::is_esm_syntax(source)
}

#[cfg(test)]
mod tests {
    use super::is_esm_source;

    #[test]
    fn delegates_esm_detection_to_engine() {
        assert!(!is_esm_source("const x = require('node:path');"));
        assert!(is_esm_source("export const answer = 42;"));
    }
}
