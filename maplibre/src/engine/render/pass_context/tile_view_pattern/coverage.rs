//! Complete, disjoint source coverage shared by screen and terrain rendering.

use super::HasTile;
use crate::{coords::WorldTileCoords, projection::tile_covering::covers, tcs::world::World};

/// How many zoom levels down a complete set of finer tiles is preferred over a coarser parent.
pub const COMPLETE_CHILDREN_SEARCH_DEPTH: usize = 2;

/// The tile itself, complete descendants, or its nearest loaded ancestor.
pub(crate) fn loaded_cover(
    sources: &impl HasTile,
    coords: WorldTileCoords,
    world: &World,
) -> Option<Vec<WorldTileCoords>> {
    if sources.has_tile(coords, world) {
        Some(vec![coords])
    } else {
        sources
            .get_complete_children(coords, world, COMPLETE_CHILDREN_SEARCH_DEPTH)
            .or_else(|| {
                sources
                    .get_available_parent(coords, world)
                    .map(|parent| vec![parent])
            })
    }
}

/// The finest complete loaded cover under `coords` up to `max_descendant_depth`, or its nearest
/// loaded ancestor. Unlike [`loaded_cover`], a loaded coarse `coords` never shadows an already
/// complete finer child pyramid during zoom-in transitions.
pub(crate) fn finest_loaded_cover(
    sources: &impl HasTile,
    coords: WorldTileCoords,
    max_descendant_depth: usize,
    world: &World,
) -> Option<Vec<WorldTileCoords>> {
    finest_complete_descendants(sources, coords, max_descendant_depth, world)
        .or_else(|| sources.get_complete_children(coords, world, COMPLETE_CHILDREN_SEARCH_DEPTH))
        .or_else(|| {
            sources
                .get_available_parent(coords, world)
                .map(|parent| vec![parent])
        })
}

fn finest_complete_descendants(
    sources: &impl HasTile,
    coords: WorldTileCoords,
    max_depth: usize,
    world: &World,
) -> Option<Vec<WorldTileCoords>> {
    if max_depth > 0
        && usize::from(u8::from(coords.z)) + 1 < crate::coords::MAX_ZOOM
        && sources.has_descendant_candidates(coords, max_depth, world)
    {
        let mut finest = Vec::with_capacity(4);
        let mut all_complete = true;
        for child in coords.get_children() {
            if let Some(sub) = finest_complete_descendants(sources, child, max_depth - 1, world) {
                finest.extend(sub);
            } else {
                all_complete = false;
                break;
            }
        }
        if all_complete && !finest.is_empty() {
            return Some(finest);
        }
    }
    sources.has_tile(coords, world).then(|| vec![coords])
}

/// [`loaded_cover`], or else whichever descendants have loaded: GL JS draws the vector tiles it
/// has over the parts they cover and leaves the rest empty rather than drawing none of them.
pub(crate) fn loaded_or_partial_cover(
    sources: &impl HasTile,
    coords: WorldTileCoords,
    world: &World,
) -> Option<Vec<WorldTileCoords>> {
    loaded_cover(sources, coords, world).or_else(|| {
        let partial = loaded_descendants(sources, coords, world, COMPLETE_CHILDREN_SEARCH_DEPTH);
        (!partial.is_empty()).then_some(partial)
    })
}

/// The loaded tiles under `coords`, the shallowest wherever one is loaded, up to `depth` levels.
fn loaded_descendants(
    sources: &impl HasTile,
    coords: WorldTileCoords,
    world: &World,
    depth: usize,
) -> Vec<WorldTileCoords> {
    if depth == 0
        || usize::from(u8::from(coords.z)) + 1 >= crate::coords::MAX_ZOOM
        || !sources.has_descendant_candidates(coords, depth, world)
    {
        return Vec::new();
    }
    coords
        .get_children()
        .into_iter()
        .flat_map(|child| {
            if sources.has_tile(child, world) {
                vec![child]
            } else {
                loaded_descendants(sources, child, world, depth - 1)
            }
        })
        .collect()
}

/// A disjoint covering, or no replacement while some part of the target is missing.
pub(crate) fn complete_cover(
    target: WorldTileCoords,
    tiles: Vec<WorldTileCoords>,
) -> Option<Vec<WorldTileCoords>> {
    target.build_quad_key()?;
    let disjoint = disjoint_tiles(target, tiles);
    covers_target(target, &disjoint).then_some(disjoint)
}

pub(super) fn disjoint_tiles(
    target: WorldTileCoords,
    mut tiles: Vec<WorldTileCoords>,
) -> Vec<WorldTileCoords> {
    tiles.retain(|tile| {
        tile.build_quad_key().is_some() && (covers(*tile, target) || covers(target, *tile))
    });
    tiles.sort_by_key(|tile| tile.z);
    let mut disjoint = Vec::new();
    for tile in tiles {
        // Drawing both an ancestor and a descendant would blend translucent layers twice.
        if !disjoint.iter().any(|parent| covers(*parent, tile)) {
            disjoint.push(tile);
        }
    }
    disjoint
}

/// Checks the union, so duplicates and unrelated tiles cannot fill a missing quadrant.
pub(crate) fn covers_target(target: WorldTileCoords, tiles: &[WorldTileCoords]) -> bool {
    if target.build_quad_key().is_none() {
        return false;
    }
    let tiles: Vec<_> = tiles
        .iter()
        .copied()
        .filter(|tile| tile.build_quad_key().is_some())
        .collect();
    covers_subtree(target, &tiles)
}

fn covers_subtree(target: WorldTileCoords, tiles: &[WorldTileCoords]) -> bool {
    if tiles.iter().any(|tile| covers(*tile, target)) {
        return true;
    }
    let descendants: Vec<_> = tiles
        .iter()
        .copied()
        .filter(|tile| covers(target, *tile))
        .collect();
    // Recursion stops at the deepest supplied tile, including the maximum supported zoom.
    !descendants.is_empty()
        && target
            .get_children()
            .into_iter()
            .all(|child| covers_subtree(child, &descendants))
}

#[cfg(test)]
mod tests;
