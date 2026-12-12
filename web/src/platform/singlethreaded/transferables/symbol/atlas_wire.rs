//! Wire serialization, deduplication, and cache management for [`SymbolAtlas`] payloads.

use super::super::WorldTileCoords;

pub(super) const ATLAS_WIRE_MAGIC: u32 = u32::MAX;
const ATLAS_WIRE_FULL: u32 = 1;
const ATLAS_WIRE_REF: u32 = 2;
const ATLAS_WIRE_FULL_ALPHA: u32 = 3;
const RECENT_ATLAS_RING_CAP: usize = 1;

pub(super) type AtlasCacheKey = (WorldTileCoords, u32, u32, u64);

struct MainAtlasCache {
    weak: rustc_hash::FxHashMap<AtlasCacheKey, std::sync::Weak<maplibre::sdf::assets::SymbolAtlas>>,
    recent: std::collections::VecDeque<(
        AtlasCacheKey,
        std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>,
    )>,
}

thread_local! {
    static ATLAS_CACHE: std::cell::RefCell<MainAtlasCache> =
        std::cell::RefCell::new(MainAtlasCache {
            weak: rustc_hash::FxHashMap::default(),
            recent: std::collections::VecDeque::with_capacity(RECENT_ATLAS_RING_CAP),
        });
}

pub(super) fn parse_atlas_wire_header24(hdr: &[u8; 24]) -> Option<(u32, u32, u32, u64)> {
    let kind = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let width = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let height = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    let ptr_id = u64::from_le_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    Some((kind, width, height, ptr_id))
}

pub(super) fn atlas_wire_bpp(kind: u32) -> Option<(usize, bool)> {
    match kind {
        ATLAS_WIRE_FULL => Some((4, false)),
        ATLAS_WIRE_FULL_ALPHA => Some((1, true)),
        _ => None,
    }
}

pub(super) fn check_atlas_cache(
    key: &AtlasCacheKey,
) -> Option<std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>> {
    ATLAS_CACHE.with(|cache| {
        let cache = cache.borrow();
        if let Some((_, arc)) = cache.recent.iter().find(|(k, _)| k == key) {
            return Some(std::sync::Arc::clone(arc));
        }
        cache.weak.get(key).and_then(std::sync::Weak::upgrade)
    })
}

pub(super) fn insert_atlas_cache(
    key: AtlasCacheKey,
    size: [u32; 2],
    pixels: Vec<u8>,
    alpha_only: bool,
) -> std::sync::Arc<maplibre::sdf::assets::SymbolAtlas> {
    ATLAS_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.weak.retain(|_, weak| weak.strong_count() > 0);
        let arc = std::sync::Arc::new(
            maplibre::sdf::assets::SymbolAtlas::with_wasm_staging_format(size, pixels, alpha_only),
        );
        cache.weak.insert(key, std::sync::Arc::downgrade(&arc));
        if cache.recent.len() >= RECENT_ATLAS_RING_CAP {
            cache.recent.pop_front();
        }
        cache.recent.push_back((key, std::sync::Arc::clone(&arc)));
        arc
    })
}

#[cfg(any(test, feature = "renderer"))]
pub(crate) fn clear_atlas_cache() {
    ATLAS_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.recent.clear();
        cache.weak.retain(|_, weak| weak.strong_count() > 0);
    });
}

#[cfg(any(test, feature = "renderer"))]
pub(super) fn decode_symbol_atlas_slice(
    coords: WorldTileCoords,
    bytes: &[u8],
) -> Option<std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>> {
    let first_word = u32::from_le_bytes(*bytes.first_chunk::<4>()?);
    if first_word == ATLAS_WIRE_MAGIC {
        let (kind, width, height, ptr_id) = parse_atlas_wire_header24(bytes.first_chunk::<24>()?)?;
        let key = (coords, width, height, ptr_id);
        if let Some(hit) = check_atlas_cache(&key) {
            return Some(hit);
        }
        let (bpp, alpha_only) = atlas_wire_bpp(kind)?;
        let pixels = bytes.get(24..)?;
        let expected_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(bpp);
        if pixels.len() != expected_len {
            return None;
        }
        return Some(insert_atlas_cache(
            key,
            [width, height],
            pixels.to_vec(),
            alpha_only,
        ));
    }
    atlas_from_wire_bytes(coords, bytes)
}

#[cfg(any(test, feature = "renderer"))]
pub(super) fn atlas_from_wire_bytes(
    coords: WorldTileCoords,
    bytes: &[u8],
) -> Option<std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>> {
    let (hdr, pixels) = bytes.split_first_chunk::<8>()?;
    let first_word = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if first_word == ATLAS_WIRE_MAGIC {
        return None;
    }
    let width = first_word;
    let height = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if pixels.len()
        != (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4)
    {
        return None;
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    coords.hash(&mut hasher);
    width.hash(&mut hasher);
    height.hash(&mut hasher);
    pixels.hash(&mut hasher);
    let key = (coords, width, height, hasher.finish());
    if let Some(existing) = check_atlas_cache(&key) {
        return Some(existing);
    }
    Some(insert_atlas_cache(
        key,
        [width, height],
        pixels.to_vec(),
        false,
    ))
}

pub(super) fn prepare_symbol_atlas_wire(
    coords: WorldTileCoords,
    atlas: &std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>,
) -> (bool, u64, [u32; 2], usize) {
    type SentKey = (WorldTileCoords, usize);
    type SentMap =
        rustc_hash::FxHashMap<SentKey, std::sync::Weak<maplibre::sdf::assets::SymbolAtlas>>;
    thread_local! {
        static SENT_ATLASES: std::cell::RefCell<SentMap> =
            std::cell::RefCell::new(rustc_hash::FxHashMap::default());
    }
    let ptr_usize = std::sync::Arc::as_ptr(atlas) as usize;
    let ptr_id = ptr_usize as u64;
    let already_sent = SENT_ATLASES.with(|sent| {
        let mut sent = sent.borrow_mut();
        if sent
            .get(&(coords, ptr_usize))
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|existing| std::sync::Arc::ptr_eq(&existing, atlas))
        {
            return true;
        }
        if sent.len() >= 64 {
            sent.retain(|_, weak| weak.strong_count() > 0);
        }
        sent.insert((coords, ptr_usize), std::sync::Arc::downgrade(atlas));
        false
    });
    let dims = [atlas.dimensions().0, atlas.dimensions().1];
    let byte_len = if already_sent {
        24
    } else {
        24 + atlas.with_pixels(<[u8]>::len)
    };
    (already_sent, ptr_id, dims, byte_len)
}

pub(super) fn append_symbol_atlas_wire(
    out: &mut Vec<u8>,
    atlas: &std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>,
    already_sent: bool,
    ptr_id: u64,
    [atlas_w, atlas_h]: [u32; 2],
) {
    let kind = if already_sent {
        ATLAS_WIRE_REF
    } else if atlas.alpha_only {
        ATLAS_WIRE_FULL_ALPHA
    } else {
        ATLAS_WIRE_FULL
    };
    out.extend_from_slice(&ATLAS_WIRE_MAGIC.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&atlas_w.to_le_bytes());
    out.extend_from_slice(&atlas_h.to_le_bytes());
    out.extend_from_slice(&ptr_id.to_le_bytes());
    if !already_sent {
        atlas.with_pixels(|pixels| out.extend_from_slice(pixels));
    }
}

pub(super) fn decode_symbol_atlas_owned(
    coords: WorldTileCoords,
    mut owned_data: Vec<u8>,
    offset: usize,
    len: usize,
) -> Option<std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>> {
    let end = offset.checked_add(len)?;
    let bytes = owned_data.get(offset..end)?;
    let (hdr8, pixels) = bytes.split_first_chunk::<8>()?;
    let first_word = u32::from_le_bytes([hdr8[0], hdr8[1], hdr8[2], hdr8[3]]);
    if first_word == ATLAS_WIRE_MAGIC {
        let (kind, width, height, ptr_id) = parse_atlas_wire_header24(bytes.first_chunk::<24>()?)?;
        let key = (coords, width, height, ptr_id);
        if let Some(hit) = check_atlas_cache(&key) {
            return Some(hit);
        }
        let (bpp, alpha_only) = atlas_wire_bpp(kind)?;
        let expected_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(bpp);
        if len.saturating_sub(24) != expected_len {
            return None;
        }
        owned_data.truncate(end);
        owned_data.drain(..offset + 24);
        owned_data.shrink_to_fit();
        return Some(insert_atlas_cache(
            key,
            [width, height],
            owned_data,
            alpha_only,
        ));
    }
    let width = first_word;
    let height = u32::from_le_bytes([hdr8[4], hdr8[5], hdr8[6], hdr8[7]]);
    if pixels.len()
        != (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4)
    {
        return None;
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    coords.hash(&mut hasher);
    width.hash(&mut hasher);
    height.hash(&mut hasher);
    pixels.hash(&mut hasher);
    let key = (coords, width, height, hasher.finish());
    if let Some(existing) = check_atlas_cache(&key) {
        return Some(existing);
    }
    owned_data.truncate(end);
    owned_data.drain(..offset + 8);
    owned_data.shrink_to_fit();
    Some(insert_atlas_cache(key, [width, height], owned_data, false))
}
