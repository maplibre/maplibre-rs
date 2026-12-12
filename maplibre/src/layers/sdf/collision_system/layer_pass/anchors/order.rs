//! The order labels are placed in.

use std::cmp::Reverse;

use rustc_hash::FxHashSet;

use super::super::super::temporal::PlacementHistory;
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    sdf::placement::TileProjector,
    style::StyleLayerId,
};

const MVT_EXTENT: f64 = 4096.0;

/// One feature in placement order: layer position, feature index, the feature, and whether it
/// was visible in the last placement.
pub(in super::super) type OrderedFeature<'a> = (usize, usize, &'a crate::sdf::Feature, bool);

/// Tracks whether a style layer's active tile set mixes coarse ancestor tiles with finer
/// descendant tiles so coarse fallback copies never mask or outrank finer geometry.
enum AncestorMask {
    Uniform,
    Mixed {
        tiles: FxHashSet<WorldTileCoords>,
        ancestors: FxHashSet<WorldTileCoords>,
        zooms: Vec<u8>,
    },
}

impl AncestorMask {
    fn build(layers: &[&crate::sdf::SymbolLayerData], culled: &[bool]) -> Self {
        let mut active_tiles = layers
            .iter()
            .enumerate()
            .filter(|(pos, _)| !culled.get(*pos).copied().unwrap_or(false))
            .map(|(_, layer)| layer.coords);
        let Some(first) = active_tiles.next() else {
            return Self::Uniform;
        };
        let rest: Vec<WorldTileCoords> = active_tiles.collect();
        if rest.is_empty() || rest.iter().all(|coords| coords.z == first.z) {
            return Self::Uniform;
        }
        let mut tiles = FxHashSet::default();
        tiles.insert(first);
        tiles.extend(rest);

        let mut ancestors = FxHashSet::default();
        for &coords in &tiles {
            let mut current = coords;
            while let Some(parent) = current.get_parent() {
                current = parent;
                if tiles.contains(&parent) {
                    ancestors.insert(parent);
                }
            }
        }
        if ancestors.is_empty() {
            return Self::Uniform;
        }
        let mut zooms: Vec<u8> = tiles.iter().map(|coords| u8::from(coords.z)).collect();
        zooms.sort_unstable();
        zooms.dedup();
        Self::Mixed {
            tiles,
            ancestors,
            zooms,
        }
    }

    fn is_ancestor(&self, coords: WorldTileCoords) -> bool {
        match self {
            Self::Uniform => false,
            Self::Mixed { ancestors, .. } => ancestors.contains(&coords),
        }
    }

    fn is_covered_by_finer_tile(
        &self,
        coords: WorldTileCoords,
        anchor_x: f32,
        anchor_y: f32,
    ) -> bool {
        let Self::Mixed {
            tiles,
            ancestors,
            zooms,
        } = self
        else {
            return false;
        };
        if !ancestors.contains(&coords) {
            return false;
        }
        let parent_z = u8::from(coords.z);
        let norm_x = f64::from(coords.x) + f64::from(anchor_x) / MVT_EXTENT;
        let norm_y = f64::from(coords.y) + f64::from(anchor_y) / MVT_EXTENT;
        for &dz in zooms {
            if dz <= parent_z {
                continue;
            }
            let factor = 2.0_f64.powi(i32::from(dz - parent_z));
            let child = WorldTileCoords {
                x: (norm_x * factor).floor() as i32,
                y: (norm_y * factor).floor() as i32,
                z: ZoomLevel::new(dz),
            };
            if tiles.contains(&child) {
                return true;
            }
        }
        false
    }
}

fn unmasked_features<'a, 'b>(
    layers: &'b [&'a crate::sdf::SymbolLayerData],
    culled: &'b [bool],
    mask: &'b AncestorMask,
) -> impl Iterator<
    Item = (
        usize,
        &'a crate::sdf::SymbolLayerData,
        usize,
        &'a crate::sdf::Feature,
    ),
> + 'b {
    layers
        .iter()
        .enumerate()
        .filter(|(position, _)| !culled.get(*position).copied().unwrap_or(false))
        .flat_map(move |(position, layer)| {
            layer
                .features
                .iter()
                .enumerate()
                .filter(move |(_, feature)| {
                    !mask.is_covered_by_finer_tile(
                        layer.coords,
                        feature.text_anchor.x,
                        feature.text_anchor.y,
                    )
                })
                .map(move |(i, feature)| (position, *layer, i, feature))
        })
}

/// Features of unculled `layers` in placement order: ascending `symbol-sort-key` (biased by
/// camera proximity on pitched `perspective-density` layers so foreground symbols place before
/// horizon symbols), equal keys in tile order, and within a tile the labels visible in the last placement first.
pub(in super::super) fn ordered_features<'a>(
    layers: &[&'a crate::sdf::SymbolLayerData],
    layer_id: StyleLayerId,
    culled: &[bool],
    history: &PlacementHistory,
    perspective_ctx: Option<(
        &crate::render::view_state::ViewState,
        &crate::render::projection::ShaderProjectionData,
        &[Option<TileProjector>],
    )>,
) -> Vec<OrderedFeature<'a>> {
    let mask = AncestorMask::build(layers, culled);
    if let Some((view_state, projection, projectors)) = perspective_ctx
        && view_state.camera().get_pitch().0 > 0.175
        && projection.center_clip_w > 0.0
    {
        return perspective_ordered(
            layers,
            layer_id,
            culled,
            history,
            &mask,
            (view_state, projection, projectors),
        );
    }
    plain_ordered(layers, layer_id, culled, history, &mask)
}

/// Pitched `perspective-density` order: the sort key biased by each anchor's clip depth
/// relative to the centre, so foreground symbols place before horizon symbols.
fn perspective_ordered<'a>(
    layers: &[&'a crate::sdf::SymbolLayerData],
    layer_id: StyleLayerId,
    culled: &[bool],
    history: &PlacementHistory,
    mask: &AncestorMask,
    (view_state, projection, projectors): (
        &crate::render::view_state::ViewState,
        &crate::render::projection::ShaderProjectionData,
        &[Option<TileProjector>],
    ),
) -> Vec<OrderedFeature<'a>> {
    let center_w = f64::from(projection.center_clip_w);
    let mut features: Vec<_> = unmasked_features(layers, culled, mask)
        .map(|(position, layer, i, feature)| {
            let projector = projectors.get(position).and_then(Option::as_ref);
            let is_ancestor = mask.is_ancestor(layer.coords);
            let ancestor_z_rank = if is_ancestor {
                Reverse(u8::from(layer.coords.z))
            } else {
                Reverse(0)
            };
            let norm_w = crate::sdf::placement::project_with(
                projector,
                layer.coords,
                [
                    f64::from(feature.text_anchor.x),
                    f64::from(feature.text_anchor.y),
                ],
                0.0,
                view_state,
                projection,
            )
            .filter(|clip| clip.w > 0.0)
            .map_or(10.0, |clip| clip.w / center_w);
            let eff_key = f64::from(feature.data.sort_key) + 15.0 * (norm_w - 1.0).clamp(-1.0, 2.5);
            (
                is_ancestor,
                ancestor_z_rank,
                eff_key,
                position,
                i,
                feature,
                history.was_visible(layer_id, layer.coords, feature),
            )
        })
        .collect();
    features.sort_by(|(aa, za, ka, pa, _, a, _), (ab, zb, kb, pb, _, b, _)| {
        aa.cmp(ab)
            .then_with(|| za.cmp(zb))
            .then_with(|| ka.total_cmp(kb))
            .then_with(|| a.data.sort_key.total_cmp(&b.data.sort_key))
            .then_with(|| pa.cmp(pb))
    });
    features
        .into_iter()
        .map(|(_, _, _, pos, i, feature, was_visible)| (pos, i, feature, was_visible))
        .collect()
}

/// Ascending `symbol-sort-key`, equal keys in tile order.
fn plain_ordered<'a>(
    layers: &[&'a crate::sdf::SymbolLayerData],
    layer_id: StyleLayerId,
    culled: &[bool],
    history: &PlacementHistory,
    mask: &AncestorMask,
) -> Vec<OrderedFeature<'a>> {
    let mut features: Vec<_> = unmasked_features(layers, culled, mask)
        .map(|(position, layer, i, feature)| {
            (
                position,
                i,
                feature,
                history.was_visible(layer_id, layer.coords, feature),
            )
        })
        .collect();
    features.sort_by(|(pa, _, a, _), (pb, _, b, _)| {
        a.data
            .sort_key
            .total_cmp(&b.data.sort_key)
            .then_with(|| pa.cmp(pb))
    });
    features
}
