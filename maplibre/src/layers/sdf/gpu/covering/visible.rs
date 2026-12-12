use std::hash::{Hash, Hasher};

use super::SymbolCovering;
use crate::{style::Style, tcs::world::World};

pub(super) fn visible_symbols_band(
    style: &Style,
    zoom: f64,
    pitch_rad: f64,
) -> (u64, Vec<crate::style::StyleLayerId>, f64, f64) {
    let indices = style.cached_symbol_layer_indices();
    let mut hasher = rustc_hash::FxHasher::default();
    let pitched = pitch_rad > 0.175;
    pitched.hash(&mut hasher);
    let mut ids = Vec::with_capacity(indices.len());
    let mut band_lo = f64::NEG_INFINITY;
    let mut band_hi = f64::INFINITY;
    for &idx in indices.iter() {
        let Some(layer) = style.layers.get(idx) else {
            continue;
        };
        if layer.is_hidden() {
            continue;
        }
        if let Some(minzoom) = layer.minzoom
            && minzoom > 0.0
        {
            let eff_min = if pitched && layer.is_perspective_density() {
                minzoom - 1.6
            } else {
                minzoom
            };
            if zoom >= eff_min {
                band_lo = band_lo.max(eff_min);
            } else {
                band_hi = band_hi.min(eff_min);
            }
        }
        if let Some(maxzoom) = layer.maxzoom {
            let eff_max = if pitched && layer.is_perspective_density() {
                maxzoom + 3.0
            } else {
                maxzoom
            };
            if zoom < eff_max {
                band_hi = band_hi.min(eff_max);
            } else {
                band_lo = band_lo.max(eff_max);
            }
        }
        if layer.symbol_visible_at(zoom, pitch_rad) {
            idx.hash(&mut hasher);
            ids.push(layer.layer_id());
        }
    }
    (hasher.finish(), ids, band_lo, band_hi)
}

pub(super) fn compute_visible_symbols(
    style: &Style,
    zoom: f64,
    pitch_rad: f64,
) -> (u64, Vec<crate::style::StyleLayerId>) {
    let (hash, ids, _, _) = visible_symbols_band(style, zoom, pitch_rad);
    (hash, ids)
}

#[inline]
pub(super) fn visible_key_matches(
    key: Option<(u64, bool, f64, f64)>,
    style_rev: u64,
    pitched: bool,
    zoom: f64,
) -> bool {
    matches!(
        key,
        Some((rev, key_pitched, lo, hi))
            if rev == style_rev && key_pitched == pitched && zoom >= lo && zoom < hi
    )
}

pub(super) fn sync_visible_symbols(
    world: &mut World,
    style: &Style,
    zoom: f64,
    pitch_rad: f64,
) -> u64 {
    let style_rev = style.revision();
    let pitched = pitch_rad > 0.175;
    if let Some(covering) = world.resources.get::<SymbolCovering>()
        && visible_key_matches(covering.visible_key, style_rev, pitched, zoom)
    {
        return covering.visible_hash;
    }
    let (hash, ids, band_lo, band_hi) = visible_symbols_band(style, zoom, pitch_rad);
    if let Some(covering) = world.resources.get_mut::<SymbolCovering>() {
        covering.visible_key = Some((style_rev, pitched, band_lo, band_hi));
        covering.visible_hash = hash;
        covering.visible_ids = ids;
    }
    hash
}
