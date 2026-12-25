use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use rustc_hash::{FxBuildHasher, FxHashMap};
use thinpack_engine::{Extension, ExtensionFileSource, ExtensionFileSourceCode};

#[derive(Clone)]
pub struct BuiltinSources(Arc<FxHashMap<&'static str, BuiltinEntry>>);

type SharedSource = Arc<OnceLock<Arc<str>>>;

enum BuiltinEntry {
    Static(&'static str),
    Computed(Arc<str>),
    Compressed(ExtensionFileSource, SharedSource),
}

fn shared_source(bytes: &[u8]) -> SharedSource {
    type Sources = FxHashMap<(usize, usize), SharedSource>;
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES
        .lock()
        .expect("builtin source cache")
        .entry((bytes.as_ptr() as usize, bytes.len()))
        .or_default()
        .clone()
}

impl fmt::Debug for BuiltinSources {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BuiltinSources")
            .field("len", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl BuiltinSources {
    /// # Panics
    ///
    /// Panics when the embedded compressed source is invalid.
    #[must_use]
    pub fn get(&self, specifier: &str) -> Option<&str> {
        self.0.get(specifier).map(|entry| match entry {
            BuiltinEntry::Static(source) => *source,
            BuiltinEntry::Computed(source) => source.as_ref(),
            BuiltinEntry::Compressed(file, source) => source
                .get_or_init(|| match file.load() {
                    Ok(decoded) => Arc::from(decoded.as_ref()),
                    Err(error) => panic!(
                        "{}: invalid embedded builtin source: {error}",
                        file.specifier
                    ),
                })
                .as_ref(),
        })
    }

    #[must_use]
    pub fn contains(&self, specifier: &str) -> bool {
        self.0.contains_key(specifier)
    }

    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .0
            .keys()
            .copied()
            .filter(|name| name.starts_with("node:"))
            .collect();
        names.sort_unstable();
        names
    }

    /// Collects every builtin module source declared by the extensions.
    ///
    /// Compressed entries are decoded on first use and shared across isolates.
    #[must_use]
    pub fn collect(extensions: &mut [Extension]) -> Self {
        let count: usize = extensions
            .iter()
            .map(|extension| extension.lazy_loaded_js_files.len())
            .sum();
        let mut sources = FxHashMap::with_capacity_and_hasher(count, FxBuildHasher);

        for extension in extensions {
            for file in extension.lazy_loaded_js_files.iter() {
                let entry = match &file.code {
                    ExtensionFileSourceCode::Compressed(bytes) => {
                        BuiltinEntry::Compressed(file.clone(), shared_source(bytes))
                    }
                    ExtensionFileSourceCode::Static(code) => BuiltinEntry::Static(code),
                    ExtensionFileSourceCode::Computed(source) => {
                        BuiltinEntry::Computed(Arc::clone(source))
                    }
                };
                sources.insert(file.specifier, entry);
            }
            extension.lazy_loaded_js_files = Cow::Borrowed(&[]);
        }

        Self(Arc::new(sources))
    }
}

#[cfg(test)]
mod tests {
    use super::{BuiltinEntry, BuiltinSources};
    use std::borrow::Cow;

    use thinpack_engine::{Extension, ExtensionFileSource};

    #[test]
    fn compressed_builtin_stays_lazy_and_shares_its_decoded_source() {
        const SPECIFIER: &str = "node:thinpack/test-lazy-source";
        const SOURCE: &str = "module.exports = 42;";
        const FILES: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
            SPECIFIER,
            &[
                139, 9, 128, 109, 111, 100, 117, 108, 101, 46, 101, 120, 112, 111, 114, 116, 115,
                32, 61, 32, 52, 50, 59, 3,
            ],
        )];
        let collect = || {
            let mut extensions = [Extension {
                lazy_loaded_js_files: Cow::Borrowed(FILES),
                ..Default::default()
            }];
            let builtins = BuiltinSources::collect(&mut extensions);
            assert!(extensions[0].lazy_loaded_js_files.is_empty());
            builtins
        };
        let first = collect();
        let second = collect();
        let Some(BuiltinEntry::Compressed(_, shared)) = first.0.get(SPECIFIER) else {
            panic!("missing compressed entry");
        };
        assert_eq!(first.names(), [SPECIFIER]);
        assert!(first.contains(SPECIFIER));
        assert!(shared.get().is_none());

        let decoded = first.get(SPECIFIER).expect("decode the builtin");
        assert_eq!(decoded, SOURCE);
        assert!(std::ptr::eq(
            decoded,
            second.get(SPECIFIER).expect("reuse the decoded builtin"),
        ));
    }
}
