use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use rustc_hash::{FxBuildHasher, FxHashMap};
use thinpack_pack::{Error, Pack};

#[derive(Clone, Debug)]
pub struct Assets(Option<Arc<PackedAssets>>);

#[derive(Debug)]
struct PackedAssets {
    pack: Arc<Pack>,
    entries: FxHashMap<String, Range<usize>>,
}

impl Assets {
    #[must_use]
    pub const fn host() -> Self {
        Self(None)
    }

    /// # Errors
    ///
    /// Returns an error when an asset record points outside the payload blob.
    pub fn from_pack(pack: Arc<Pack>) -> Result<Self, Error> {
        let mut entries =
            FxHashMap::with_capacity_and_hasher(pack.manifest.assets.len(), FxBuildHasher);
        for record in &pack.manifest.assets {
            if record.key.starts_with(thinpack_pack::INTERNAL_ASSET_PREFIX) {
                continue;
            }
            let range = usize::try_from(record.offset)
                .ok()
                .zip(usize::try_from(record.length).ok())
                .and_then(|(start, length)| {
                    let end = start.checked_add(length)?;
                    (end <= pack.blob_len()).then_some(start..end)
                });
            let range = range.ok_or_else(|| {
                Error::Invalid(format!("{}: missing from the payload blob", record.key))
            })?;
            entries.entry(record.key.clone()).or_insert(range);
        }
        Ok(Self(Some(Arc::new(PackedAssets { pack, entries }))))
    }

    #[must_use]
    pub const fn is_packed(&self) -> bool {
        self.0.is_some()
    }

    /// Whether the pack carries at least one user-facing asset.
    #[must_use]
    pub fn has_assets(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|assets| !assets.entries.is_empty())
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<Cow<'_, [u8]>> {
        let assets = self.0.as_ref()?;
        let range = assets.entries.get(key)?;
        assets.pack.read_range(range.clone())
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        let mut keys: Vec<_> = self
            .0
            .iter()
            .flat_map(|assets| assets.entries.keys().map(String::as_str))
            .collect();
        keys.sort_unstable();
        keys.into_iter()
    }
}
