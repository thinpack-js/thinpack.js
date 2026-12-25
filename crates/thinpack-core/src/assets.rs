use std::borrow::Cow;
use std::sync::Arc;

use thinpack_pack::{AssetRecord, Error, Pack};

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
            sort_and_dedup_asset_indices(&mut indices, assets);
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

/// In-place shellsort (Knuth gaps) by `(key, index)` followed by first-wins
/// deduplication. Avoids monomorphizing `core::slice::sort::unstable::quicksort`
/// for this rare unsorted-manifest fallback.
fn sort_and_dedup_asset_indices(indices: &mut Vec<usize>, assets: &[AssetRecord]) {
    let mut gap = 1;
    while gap < indices.len() / 3 {
        gap = gap * 3 + 1;
    }
    while gap > 0 {
        for i in gap..indices.len() {
            let item = indices[i];
            let mut j = i;
            while j >= gap {
                let prev = indices[j - gap];
                if (assets[item].key.as_str(), item) < (assets[prev].key.as_str(), prev) {
                    indices[j] = prev;
                    j -= gap;
                } else {
                    break;
                }
            }
            indices[j] = item;
        }
        gap /= 3;
    }
    indices.dedup_by(|later, earlier| assets[*later].key == assets[*earlier].key);
}

#[cfg(test)]
mod tests {
    use thinpack_pack::AssetRecord;

    use super::sort_and_dedup_asset_indices;

    fn record(key: &str) -> AssetRecord {
        AssetRecord {
            key: key.to_owned(),
            offset: 0,
            length: 0,
        }
    }

    #[test]
    fn sort_and_dedup_preserves_first_wins_order() {
        let assets = vec![
            record("z.txt"),
            record("b.txt"),
            record("a.txt"),
            record("b.txt"),
            record("m.txt"),
            record("a.txt"),
            record("c.txt"),
        ];
        let mut indices: Vec<usize> = (0..assets.len()).collect();
        sort_and_dedup_asset_indices(&mut indices, &assets);
        assert_eq!(indices, [2, 1, 6, 4, 0]);
        let keys: Vec<_> = indices.iter().map(|&i| assets[i].key.as_str()).collect();
        assert_eq!(keys, ["a.txt", "b.txt", "c.txt", "m.txt", "z.txt"]);
    }
}
