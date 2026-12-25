use std::borrow::Cow;
use std::sync::Arc;

use thinpack_pack::{Error, Pack};

#[derive(Clone, Debug)]
pub struct Assets(Option<Arc<PackedAssets>>);

#[derive(Debug)]
struct PackedAssets {
    pack: Arc<Pack>,
    /// Indices into `pack.manifest.assets` for user-facing assets, sorted and
    /// deduplicated (first-wins) by key without duplicating key strings.
    sorted_indices: Box<[usize]>,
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
        let mut indices = Vec::with_capacity(pack.manifest.assets.len());
        for (index, record) in pack.manifest.assets.iter().enumerate() {
            if record.key.starts_with(thinpack_pack::INTERNAL_ASSET_PREFIX) {
                continue;
            }
            let valid = usize::try_from(record.offset)
                .ok()
                .zip(usize::try_from(record.length).ok())
                .and_then(|(start, length)| start.checked_add(length))
                .is_some_and(|end| end <= pack.blob_len());
            if !valid {
                return Err(Error::Invalid(format!(
                    "{}: missing from the payload blob",
                    record.key
                )));
            }
            indices.push(index);
        }

        let assets = &pack.manifest.assets;
        let is_strictly_sorted = indices
            .windows(2)
            .all(|pair| assets[pair[0]].key < assets[pair[1]].key);
        if !is_strictly_sorted {
            indices.sort_unstable_by(|&a, &b| assets[a].key.cmp(&assets[b].key).then(a.cmp(&b)));
            indices.dedup_by(|later, earlier| assets[*later].key == assets[*earlier].key);
        }

        Ok(Self(Some(Arc::new(PackedAssets {
            pack,
            sorted_indices: indices.into_boxed_slice(),
        }))))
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
            .is_some_and(|assets| !assets.sorted_indices.is_empty())
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<Cow<'_, [u8]>> {
        let assets = self.0.as_ref()?;
        let position = assets
            .sorted_indices
            .binary_search_by_key(&key, |&index| {
                assets.pack.manifest.assets[index].key.as_str()
            })
            .ok()?;
        let record = &assets.pack.manifest.assets[assets.sorted_indices[position]];
        let start = usize::try_from(record.offset).ok()?;
        let end = start.checked_add(usize::try_from(record.length).ok()?)?;
        assets.pack.read_range(start..end)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().flat_map(|assets| {
            assets
                .sorted_indices
                .iter()
                .map(|&index| assets.pack.manifest.assets[index].key.as_str())
        })
    }
}
