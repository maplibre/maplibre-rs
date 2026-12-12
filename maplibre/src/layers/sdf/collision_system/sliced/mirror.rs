//! Leader-follower mirroring across grouped symbol style layers with allocation pinning.

use std::collections::VecDeque;

use rustc_hash::FxHashMap as HashMap;

use super::{
    super::{
        layer_pass,
        upload_flush::{resolve_allocation_id, PendingMetadataUpload},
    },
    resolve_layer, resolve_paint_by_idx, MirroredLayerGroup,
};
use crate::{
    coords::WorldTileCoords,
    sdf::{query::PlacedSymbols, SymbolLayerData},
    style::{Style, StyleLayerId},
    tcs::world::World,
};

pub(super) type PinnedOutcome = (
    StyleLayerId,
    Vec<(WorldTileCoords, u64)>,
    layer_pass::family::Outcomes,
);

pub(super) struct MirrorOutputs<'a> {
    pub(super) placed: &'a mut PlacedSymbols,
    pub(super) pending_uploads: &'a mut VecDeque<PendingMetadataUpload>,
    pub(super) saw_background_change: &'a mut bool,
}

pub(super) fn process_mirrored_group(
    world: &World,
    style: &Style,
    zoom: f64,
    outcomes: &HashMap<String, PinnedOutcome>,
    (leader_id, follower_id, layer_id, follower_idx, follower_coords): MirroredLayerGroup,
    out: MirrorOutputs<'_>,
) -> bool {
    let (Some((leader_layer_id, leader_tiles, outcome)), Some(paint)) = (
        outcomes.get(&leader_id),
        resolve_paint_by_idx(style, follower_idx),
    ) else {
        return false;
    };
    let Some((leader_refs, valid_leaders)) = resolve_leader_refs(
        world,
        &leader_id,
        *leader_layer_id,
        leader_tiles,
        out.saw_background_change,
    ) else {
        return false;
    };
    let (live_followers, follower_refs) = resolve_follower_refs(
        world,
        (&follower_id, layer_id),
        &follower_coords,
        &valid_leaders,
        out.saw_background_change,
    );
    if live_followers.is_empty() {
        return false;
    }
    let opacity_overrides = world
        .resources
        .get::<crate::style::paint_transitions::PaintTransitionState>()
        .map_or([None, None], |t| {
            [
                t.get(
                    layer_id,
                    crate::style::paint_transitions::TrackedPaintProp::TextOpacity,
                ),
                t.get(
                    layer_id,
                    crate::style::paint_transitions::TrackedPaintProp::IconOpacity,
                ),
            ]
        });
    let metadata = layer_pass::mirror(
        (&leader_refs, outcome),
        &follower_refs,
        (paint, zoom, opacity_overrides),
        out.placed,
    );
    for ((coords, allocation_id), metadata) in live_followers.into_iter().zip(metadata) {
        out.pending_uploads.push_back(PendingMetadataUpload {
            layer_id,
            coords,
            allocation_id,
            metadata,
        });
    }
    true
}

fn resolve_leader_refs<'a>(
    world: &'a World,
    leader_id: &str,
    leader_layer_id: StyleLayerId,
    leader_tiles: &[(WorldTileCoords, u64)],
    saw_background_change: &mut bool,
) -> Option<(Vec<&'a SymbolLayerData>, Vec<WorldTileCoords>)> {
    let mut leader_refs = Vec::with_capacity(leader_tiles.len());
    let mut valid_leaders = Vec::with_capacity(leader_tiles.len());
    for &(coords, pinned_alloc) in leader_tiles {
        let Some(layer) = resolve_layer(world, coords, leader_id) else {
            *saw_background_change = true;
            return None;
        };
        leader_refs.push(layer);
        if resolve_allocation_id(world, coords, leader_layer_id) == Some(pinned_alloc) {
            valid_leaders.push(coords);
        } else {
            *saw_background_change = true;
        }
    }
    Some((leader_refs, valid_leaders))
}

fn resolve_follower_refs<'a>(
    world: &'a World,
    (follower_id, layer_id): (&str, StyleLayerId),
    follower_coords: &[WorldTileCoords],
    valid_leaders: &[WorldTileCoords],
    saw_background_change: &mut bool,
) -> (Vec<(WorldTileCoords, u64)>, Vec<&'a SymbolLayerData>) {
    let mut live_followers = Vec::with_capacity(follower_coords.len());
    let mut follower_refs = Vec::with_capacity(follower_coords.len());
    for &coords in follower_coords {
        if !valid_leaders.contains(&coords) {
            continue;
        }
        let layer = resolve_layer(world, coords, follower_id);
        let alloc = resolve_allocation_id(world, coords, layer_id);
        match (layer, alloc) {
            (Some(layer), Some(alloc_id)) => {
                live_followers.push((coords, alloc_id));
                follower_refs.push(layer);
            }
            (Some(layer), None) if !layer.buffer.has_symbol_indices() => {}
            (Some(_), None) | (None, Some(_)) => *saw_background_change = true,
            (None, None) => {}
        }
    }
    (live_followers, follower_refs)
}
