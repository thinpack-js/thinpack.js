use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use deno_core::{Extension, ExtensionFileSource, ExtensionFileSourceCode, FastString};

use crate::Error;

#[derive(Clone)]
pub struct BuiltinSources(Arc<BTreeMap<String, BuiltinEntry>>);

type SharedSource = Arc<OnceLock<FastString>>;

enum BuiltinEntry {
    Static(&'static str),
    Computed(Arc<str>),
    Compressed(ExtensionFileSource, SharedSource),
}

fn shared_source(bytes: &'static [u8]) -> SharedSource {
    type Sources = HashMap<(usize, usize), SharedSource>;
    static SOURCES: OnceLock<Mutex<Sources>> = OnceLock::new();
    SOURCES
        .get_or_init(Mutex::default)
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
                .get_or_init(|| {
                    file.load().unwrap_or_else(|error| {
                        panic!(
                            "{}: invalid embedded builtin source: {error}",
                            file.specifier
                        )
                    })
                })
                .as_str(),
        })
    }

    #[must_use]
    pub fn contains(&self, specifier: &str) -> bool {
        self.0.contains_key(specifier)
    }

    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.0
            .keys()
            .filter(|name| name.starts_with("node:"))
            .map(String::as_str)
            .collect()
    }

    /// Collects every builtin module source declared by the extensions.
    ///
    /// Compressed entries are decoded on first use and shared across isolates.
    ///
    /// # Errors
    ///
    /// Returns an error when an extension declares a builtin that is loaded from
    /// disk instead of being embedded in the binary.
    pub fn collect(extensions: &mut [Extension]) -> Result<Self, Error> {
        let mut sources = BTreeMap::new();

        for extension in extensions {
            let mut engine_scripts = Vec::new();
            for file in extension.lazy_loaded_js_files.iter() {
                #[allow(deprecated, reason = "read sources declared by deno_core extensions")]
                let entry = match &file.code {
                    ExtensionFileSourceCode::Compressed(bytes) => {
                        BuiltinEntry::Compressed(file.clone(), shared_source(bytes))
                    }
                    ExtensionFileSourceCode::IncludedInBinary(code)
                    | ExtensionFileSourceCode::LoadedFromMemoryDuringSnapshot(code) => {
                        BuiltinEntry::Static(code.as_str())
                    }
                    ExtensionFileSourceCode::Computed(source) => {
                        BuiltinEntry::Computed(Arc::clone(source))
                    }
                    ExtensionFileSourceCode::LoadedFromFsDuringSnapshot(_) => {
                        return Err(Error::new(format!(
                            "{}: builtin module source must be embedded (thinpack_js::js!), \
                             not loaded from disk",
                            file.specifier
                        )));
                    }
                };
                if file.specifier.starts_with("ext:") {
                    // Deno extensions address these scripts through core.loadExtScript.
                    engine_scripts.push(file.clone());
                    continue;
                }
                sources.insert(file.specifier.to_owned(), entry);
            }
            extension.lazy_loaded_js_files = if engine_scripts.is_empty() {
                Cow::Borrowed(&[])
            } else {
                Cow::Owned(engine_scripts)
            };
        }

        Ok(Self(Arc::new(sources)))
    }
}

#[cfg(test)]
mod tests {
    use super::{BuiltinEntry, BuiltinSources};
    use std::borrow::Cow;

    use deno_core::{Extension, ExtensionFileSource};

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
            let builtins = BuiltinSources::collect(&mut extensions).expect("embedded source");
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
