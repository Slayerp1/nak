//! In-memory LRU cache of verified `.nak` images keyed by host, port, and app slug, so repeat loads send the cached
//! SHA-256 and reuse the image bytes on `NakUpToDate`.

use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::address::Host;

pub(crate) const MAX_IMAGES: usize = 16;
pub(crate) const MAX_TOTAL_BYTES: usize = 32 << 20;

#[rustfmt::skip]
#[derive(Debug)]
pub(crate) struct CachedImage {
    pub(crate) host    : Host,
    pub(crate) port    : u16,
    pub(crate) slug    : String,
    /// Publisher genesis key that signed the image, matched against pinned loads.
    pub(crate) genesis : [u8; 32],
    /// SHA-256 of the whole `.nak` file (header, payload, and trailing records), compared by `nakd`.
    pub(crate) sha256  : [u8; 32],
    pub(crate) image   : Arc<[u8]>,
}

/// Least recently used entry first.
#[derive(Default)]
pub(crate) struct ImageCache {
    entries: Vec<Arc<CachedImage>>,
}

impl ImageCache {
    /// Looks up the first segment of `route`, falling back to the root app (matching `nakd` routing), provided its
    /// publisher genesis key matches all present `genesis_keys`. Moves a hit to the most recently used position.
    pub(crate) fn find(
        &mut self,
        host: &Host,
        port: u16,
        route: &str,
        genesis_keys: &[Option<[u8; 32]>],
    ) -> Option<Arc<CachedImage>> {
        let segment = read_first_segment(route);
        let find_slug = |slug: &str| {
            (self.entries.iter()).position(|entry| entry.host == *host && entry.port == port && entry.slug == slug)
        };
        let index = (!segment.is_empty())
            .then(|| find_slug(segment))
            .flatten()
            .or_else(|| find_slug(""))?;
        let cached = self.entries.get(index)?;
        if !(genesis_keys.iter().flatten()).all(|genesis| *genesis == cached.genesis) {
            return None;
        }
        let entry = self.entries.remove(index);
        self.entries.push(Arc::clone(&entry));
        Some(entry)
    }

    /// Stores the image for `(host, port, slug)` and also drops any stale entry matching the first segment of `route`.
    pub(crate) fn insert(&mut self, host: &Host, port: u16, route: &str, slug: &str, genesis: [u8; 32], image: &[u8]) {
        let segment = read_first_segment(route);
        (self.entries).retain(|entry| {
            let is_replaced = entry.slug == slug || (!segment.is_empty() && entry.slug == segment);
            !(entry.host == *host && entry.port == port && is_replaced)
        });
        if image.len() > MAX_TOTAL_BYTES {
            return;
        }
        let mut total = image.len() + self.entries.iter().map(|entry| entry.image.len()).sum::<usize>();
        while self.entries.len() >= MAX_IMAGES || total > MAX_TOTAL_BYTES {
            total -= self.entries.remove(0).image.len();
        }
        self.entries.push(Arc::new(CachedImage {
            host: host.clone(),
            port,
            slug: slug.to_owned(),
            genesis,
            sha256: Sha256::digest(image).into(),
            image: image.into(),
        }));
    }
}

fn read_first_segment(route: &str) -> &str {
    let path = route.split_once('?').map_or(route, |(path, _)| path);
    (path.strip_prefix('/'))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
