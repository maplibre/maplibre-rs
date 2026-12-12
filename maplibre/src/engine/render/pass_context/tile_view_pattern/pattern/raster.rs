use rustc_hash::{FxHashMap, FxHashSet};

use super::cover::{selected_shapes, source_shapes, CoverTiles};
#[cfg(feature = "raster")]
use crate::render::tile_view_pattern::TileShape;
use crate::{
    coords::{WorldTileCoords, Zoom},
    io::tile_sources::{RasterSourceId, TileKind},
    render::tile_view_pattern::{HasTile, SourceShapes, ViewTileSources},
    tcs::world::World,
};

pub(super) fn generate_raster_shapes(
    raster_indices: &[(&RasterSourceId, super::cover::CoveringIndex)],
    sources: &ViewTileSources,
    coords: WorldTileCoords,
    (wrap, zoom): (i32, Zoom),
    world: &World,
    raster_parents: &mut FxHashMap<(RasterSourceId, i32), FxHashSet<WorldTileCoords>>,
    covered_scratch: &mut Vec<WorldTileCoords>,
) -> Vec<(RasterSourceId, SourceShapes)> {
    if raster_indices.is_empty() {
        return Vec::new();
    }
    raster_indices
        .iter()
        .map(|(source, index)| {
            let availability = super::super::SourceTiles {
                source,
                availability: sources.of_kind(TileKind::Raster),
            };
            index.shapes_for_into(coords, covered_scratch);
            let max_wanted_z = covered_scratch
                .iter()
                .map(|tile| u8::from(tile.z))
                .max()
                .unwrap_or_else(|| u8::from(coords.z));
            let stand_in_depth = usize::from(
                max_wanted_z
                    .saturating_sub(1)
                    .saturating_sub(u8::from(coords.z))
                    .min(4),
            );
            let covered: Vec<WorldTileCoords> = covered_scratch
                .iter()
                .copied()
                .filter(|tile| availability.has_tile(*tile, world))
                .collect();
            let mut shapes = raster_shapes(
                &availability,
                coords,
                covered,
                stand_in_depth,
                zoom,
                world,
                raster_parents.entry(((*source).clone(), wrap)).or_default(),
            );
            if let Some(faded) = with_departing((&availability, source, &shapes), zoom, world) {
                shapes = faded;
            }
            shapes.for_each_mut(&mut |shape| shape.wrapped(wrap, zoom));
            ((*source).clone(), shapes)
        })
        .collect()
}

/// The shown tiles with the loaded descendants their source is fading out drawn over each of
/// them, as GL JS draws departing tiles over the tile that replaces them until the fade ends;
/// `None` when nothing under these shapes is departing.
#[cfg(feature = "raster")]
fn with_departing<T: HasTile>(
    (availability, source, shapes): (&T, &RasterSourceId, &SourceShapes),
    zoom: Zoom,
    world: &World,
) -> Option<SourceShapes> {
    let for_each_departing = world
        .resources
        .get::<super::PatternDomainHooks>()?
        .for_each_raster_departing?;
    let shown: Vec<WorldTileCoords> = match shapes {
        SourceShapes::SourceEqTarget(shape) => vec![shape.coords()],
        SourceShapes::Children(shapes) => shapes.iter().map(TileShape::coords).collect(),
        SourceShapes::Parent(_) | SourceShapes::None => return None,
    };
    let mut departing = Vec::new();
    for_each_departing(world, source.name(), &mut |tile| departing.push(tile));
    if departing.is_empty() {
        return None;
    }
    let mut tiles = Vec::new();
    let mut any = false;
    for tile in shown {
        tiles.push(TileShape::new(tile, zoom));
        let mut under: Vec<_> = departing
            .iter()
            .copied()
            .filter(|departed| {
                departed.z > tile.z
                    && super::cover::ancestor_at(*departed, tile.z) == Some(tile)
                    && availability.has_tile(*departed, world)
            })
            .collect();
        under.sort_by_key(|departed| (departed.z, departed.x, departed.y));
        any |= !under.is_empty();
        tiles.extend(
            under
                .into_iter()
                .map(|departed| TileShape::new(departed, zoom).within(tile)),
        );
    }
    any.then_some(SourceShapes::Children(tiles))
}

#[cfg(not(feature = "raster"))]
fn with_departing<T: HasTile>(
    _args: (&T, &RasterSourceId, &SourceShapes),
    _zoom: Zoom,
    _world: &World,
) -> Option<SourceShapes> {
    None
}

fn raster_shapes<T: HasTile>(
    sources: &T,
    coords: WorldTileCoords,
    covered: Vec<WorldTileCoords>,
    stand_in_depth: usize,
    zoom: Zoom,
    world: &World,
    used_parents: &mut FxHashSet<WorldTileCoords>,
) -> SourceShapes {
    let covered = super::super::coverage::disjoint_tiles(coords, covered);
    let complete = super::super::coverage::covers_target(coords, &covered).then(|| covered.clone());
    if let Some(tiles) = complete {
        selected_shapes(coords, CoverTiles::Many(tiles), zoom, used_parents)
    } else if covered.is_empty() {
        match super::super::coverage::finest_loaded_cover(sources, coords, stand_in_depth, world) {
            Some(tiles) => selected_shapes(coords, CoverTiles::Many(tiles), zoom, used_parents),
            None => source_shapes(sources, coords, zoom, world, used_parents),
        }
    } else {
        // What the view needs of this tile is loaded in part: the finest loaded stand-in under or
        // above it stays underneath, and the part's own tiles are drawn over it.
        let mut tiles =
            super::super::coverage::finest_loaded_cover(sources, coords, stand_in_depth, world)
                .unwrap_or_default();
        tiles.retain(|tile| !covered.contains(tile));
        tiles.extend(covered);
        tiles.sort_by_key(|tile| tile.z);
        selected_shapes(coords, CoverTiles::Many(tiles), zoom, used_parents)
    }
}
