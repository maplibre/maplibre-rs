//! Which source tiles and layers each terrain tile drapes.

use crate::{
    coords::WorldTileCoords,
    io::tile_sources::{missing_tile_fallback, RasterSourceId, TileKind},
    render::tile_view_pattern::{
        coverage, CoveringIndex, HasTile, RasterCoverings, SourceTiles, ViewTileSources,
    },
    tcs::world::World,
};

const DRAPEABLE_LAYER_TYPES: [&str; 5] = ["fill", "line", "raster", "hillshade", "color-relief"];

#[cfg(test)]
mod tests;

/// Whether a style layer renders into drape textures rather than straight to the screen.
pub fn is_drapeable(layer_type: &str) -> bool {
    DRAPEABLE_LAYER_TYPES.contains(&layer_type)
}

/// One vector layer of a source tile drawn into a drape texture.
#[derive(Clone, Debug)]
pub(crate) struct VectorLayerSpec {
    pub(crate) id: crate::style::StyleLayerId,
    pub(crate) index: u32,
    pub(crate) is_line: bool,
    pub(crate) coords: WorldTileCoords,
    pub(crate) content_revision: u64,
}

/// A source tile with the layers it contributes.
#[derive(Clone, Debug)]
pub(crate) struct ShapeSpec {
    pub(crate) source: WorldTileCoords,
    pub(crate) is_vector: bool,
    pub(crate) vector_layers: Vec<VectorLayerSpec>,
    /// Raster and DEM-shaded layers as id, style index and whether the DEM shaders draw it.
    pub(crate) raster_layers: Vec<(String, u32, bool)>,
    /// Raster source whose tile at [`Self::source`] is intentionally empty (HTTP 204 / empty PNG),
    /// carrying no GPU texture yet covering its area cleanly.
    #[cfg_attr(not(feature = "raster"), allow(dead_code))]
    pub(crate) empty_raster_source: Option<RasterSourceId>,
    /// Whether this raster tile stands in for a set that does not fill the terrain tile because
    /// the rest lies outside the view.
    pub(crate) view_complete: bool,
}

/// A terrain tile and the source tiles drawn into its texture.
#[derive(Clone, Debug)]
pub(crate) struct TargetSpec {
    pub(crate) coords: WorldTileCoords,
    pub(crate) shapes: Vec<ShapeSpec>,
    /// Raster sources that have tiles in the view but none over this terrain tile, which their
    /// layers therefore do not wait for.
    #[cfg_attr(not(feature = "raster"), allow(dead_code))]
    pub(crate) absent_sources: Vec<RasterSourceId>,
}

/// One source tile drawn into a terrain tile's texture: vector data of the tile itself, or
/// the raster tiles of one source, which covers the view at its own zoom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShapeSource {
    pub(crate) coords: WorldTileCoords,
    pub(crate) raster_source: Option<RasterSourceId>,
    /// See [`ShapeSpec::view_complete`].
    pub(crate) view_complete: bool,
    /// Marks a raster source with nothing over the terrain tile rather than a tile to draw.
    pub(crate) absent: bool,
}

/// Pairs every view tile with the vector source tiles that hold its data.
pub(crate) fn select_vector_targets(
    coords: impl Iterator<Item = WorldTileCoords>,
    world: &World,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    select_targets_as_with(
        coords,
        world,
        &[],
        Arrivals::Together,
        &|_, _, _| false,
        &|_| 0,
    )
}

/// When the raster tiles a view wants under a terrain tile show in its drape while some of
/// them are still loading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arrivals {
    /// The set replaces its stand-in once its last tile has loaded. A view at rest gets there
    /// within moments, and the drape changes once.
    Together,
    /// Each tile is drawn over the stand-in as it arrives. An eye in flight keeps wanting new
    /// tiles under a terrain tile, so its set may never be whole.
    OverStandIn,
}

/// [`select_targets_with`] with the say over how a loading raster set shows.
pub(crate) fn select_targets_as_with(
    coords: impl Iterator<Item = WorldTileCoords>,
    world: &World,
    raster_coverings: &RasterCoverings,
    arrivals: Arrivals,
    is_raster_missing: &impl Fn(&RasterSourceId, WorldTileCoords, &World) -> bool,
    source_minzoom: &impl Fn(&RasterSourceId) -> u8,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    select_targets_as_with_depth(
        coords,
        world,
        raster_coverings,
        arrivals,
        DEFAULT_DESCENDANT_DEPTH,
        is_raster_missing,
        source_minzoom,
    )
}

/// [`select_targets_as_with`] with an explicit descendant depth cap (e.g. `3` under steep pitch).
pub(crate) fn select_targets_as_with_depth(
    coords: impl Iterator<Item = WorldTileCoords>,
    world: &World,
    raster_coverings: &RasterCoverings,
    arrivals: Arrivals,
    max_descendant_depth: u8,
    is_raster_missing: &impl Fn(&RasterSourceId, WorldTileCoords, &World) -> bool,
    source_minzoom: &impl Fn(&RasterSourceId) -> u8,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    let Some(sources) = world.resources.get::<ViewTileSources>() else {
        return Vec::new();
    };
    let vector_sources = sources.of_kind(TileKind::Vector);
    let raster_indices: Vec<(&RasterSourceId, CoveringIndex, u8)> = raster_coverings
        .iter()
        .map(|(source_id, covering)| {
            (
                source_id,
                CoveringIndex::new(covering),
                source_minzoom(source_id),
            )
        })
        .collect();
    let mut covered_scratch = Vec::new();
    coords
        .filter(|coords| coords.build_quad_key().is_some())
        .map(|coords| {
            let mut shapes: Vec<ShapeSource> =
                coverage::loaded_or_partial_cover(&vector_sources, coords, world)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|source| ShapeSource {
                        coords: source,
                        raster_source: None,
                        view_complete: false,
                        absent: false,
                    })
                    .collect();
            for (source_id, index, minzoom) in &raster_indices {
                shapes.extend(raster_shapes(
                    coords,
                    (source_id, index, *minzoom),
                    sources.of_kind(TileKind::Raster),
                    world,
                    (arrivals, max_descendant_depth),
                    is_raster_missing,
                    &mut covered_scratch,
                ));
            }
            (coords, shapes)
        })
        .collect()
}

/// The tiles of one raster source drawn into a terrain tile's drape.
///
/// A source with nothing over the terrain tile is absent, so its layers do not hold the
/// drape back: one whose view covering is empty (the view is outside its zoom range or
/// bounds) as well as one whose covering misses this tile. When every wanted tile has
/// either loaded or completed without an image, the source has delivered all it will; its
/// loaded ancestors and tiles are drawn as final, or it is absent when it has none.
fn absent_shape(coords: WorldTileCoords, source_id: &RasterSourceId) -> Vec<ShapeSource> {
    vec![ShapeSource {
        coords,
        raster_source: Some(source_id.clone()),
        view_complete: true,
        absent: true,
    }]
}

fn raster_shapes<H: HasTile>(
    coords: WorldTileCoords,
    (source_id, index, minzoom): (&RasterSourceId, &CoveringIndex, u8),
    availability: H,
    world: &World,
    (arrivals, max_descendant_depth): (Arrivals, u8),
    is_raster_missing: &impl Fn(&RasterSourceId, WorldTileCoords, &World) -> bool,
    covered_scratch: &mut Vec<WorldTileCoords>,
) -> Vec<ShapeSource> {
    let raster_sources = SourceTiles {
        source: source_id,
        availability,
    };
    index.shapes_for_into(coords, covered_scratch);
    let wanted: &[WorldTileCoords] = covered_scratch;
    if wanted.is_empty() {
        return absent_shape(coords, source_id);
    }
    let shape = |coords, view_complete| ShapeSource {
        coords,
        raster_source: Some(source_id.clone()),
        view_complete,
        absent: false,
    };
    let loaded: Vec<WorldTileCoords> = match scan_descendant_level(
        (source_id, coords, minzoom),
        wanted,
        max_descendant_depth,
        &raster_sources,
        world,
        is_raster_missing,
    ) {
        DescendantScan::Settled(descendants, partial) => {
            if descendants.is_empty() {
                return absent_shape(coords, source_id);
            }
            return descendants
                .into_iter()
                .map(|source| shape(source, partial))
                .collect();
        }
        DescendantScan::Resident(resident) => resident,
        DescendantScan::NonUniform => wanted
            .iter()
            .copied()
            .filter(|source| raster_sources.has_tile(*source, world))
            .collect(),
    };
    let all_loaded = wanted
        .iter()
        .all(|source| raster_sources.has_tile(*source, world));
    let settled = wanted.iter().all(|tile| {
        tile_settled(
            (source_id, *tile, minzoom),
            &raster_sources,
            world,
            is_raster_missing,
        )
    });
    let (under, over, view_complete) = resolve_partial_cover(
        (
            coords,
            minzoom,
            arrivals,
            stand_in_depth_for(coords, wanted, max_descendant_depth),
        ),
        (&raster_sources, world),
        (loaded, all_loaded, settled),
    );
    if settled && !all_loaded && under.is_empty() && over.is_empty() {
        return absent_shape(coords, source_id);
    }
    let under_complete = over.is_empty() && view_complete;
    under
        .into_iter()
        .map(|source| shape(source, under_complete))
        .chain(over.into_iter().map(|source| shape(source, view_complete)))
        .collect()
}

fn stand_in_depth_for(
    coords: WorldTileCoords,
    wanted: &[WorldTileCoords],
    max_descendant_depth: u8,
) -> usize {
    let max_wanted_z = wanted
        .iter()
        .map(|tile| u8::from(tile.z))
        .max()
        .unwrap_or_else(|| u8::from(coords.z));
    usize::from(
        max_wanted_z
            .saturating_sub(1)
            .saturating_sub(u8::from(coords.z))
            .min(max_descendant_depth),
    )
}

fn resolve_partial_cover<H: HasTile>(
    (coords, minzoom, arrivals, stand_in_depth): (WorldTileCoords, u8, Arrivals, usize),
    (raster_sources, world): (&SourceTiles<'_, H>, &World),
    (loaded, all_loaded, settled): (Vec<WorldTileCoords>, bool, bool),
) -> (Vec<WorldTileCoords>, Vec<WorldTileCoords>, bool) {
    if let Some(complete) = coverage::complete_cover(coords, loaded.clone()) {
        return (Vec::new(), complete, false);
    }
    let under = coverage::finest_loaded_cover(raster_sources, coords, stand_in_depth, world)
        .unwrap_or_default();
    let over_stand_in = arrivals == Arrivals::OverStandIn && !under.is_empty();
    let keep_high_minzoom_partial = minzoom > u8::from(coords.z) && !loaded.is_empty();
    let over = if all_loaded || settled || over_stand_in || keep_high_minzoom_partial {
        disjoint_from(loaded, &under)
    } else {
        Vec::new()
    };
    (under, over, all_loaded || settled)
}

/// Whether `tile` has either loaded or exhausted its missing-tile ancestor fallback chain.
fn tile_settled(
    (source_id, tile, minzoom): (&RasterSourceId, WorldTileCoords, u8),
    raster_sources: &impl HasTile,
    world: &World,
    is_raster_missing: &impl Fn(&RasterSourceId, WorldTileCoords, &World) -> bool,
) -> bool {
    if raster_sources.has_tile(tile, world) {
        return true;
    }
    if u8::from(tile.z) < minzoom {
        return true;
    }
    if !is_raster_missing(source_id, tile, world) {
        return false;
    }
    match missing_tile_fallback(tile, minzoom, |coords| {
        is_raster_missing(source_id, coords, world)
    }) {
        Some(fallback) => raster_sources.has_tile(fallback, world),
        None => true,
    }
}

/// `tiles` without those the stand-in already holds or would overwrite with a coarser tile.
fn disjoint_from(tiles: Vec<WorldTileCoords>, under: &[WorldTileCoords]) -> Vec<WorldTileCoords> {
    tiles
        .into_iter()
        .filter(|tile| {
            !under
                .iter()
                .any(|u| *u == *tile || crate::projection::tile_covering::covers(*tile, *u))
        })
        .collect()
}

/// Default descendant depth limit (`3` on `wasm32`, `4` on native) for canonical retention.
#[cfg(target_arch = "wasm32")]
pub(crate) const DEFAULT_DESCENDANT_DEPTH: u8 = 3;
/// Default descendant depth limit on native (`4` covers `512px` DEM -> `1024px` terrain +
/// `128px` HiDPI VFR charts).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const DEFAULT_DESCENDANT_DEPTH: u8 = 4;

enum DescendantScan {
    Settled(Vec<WorldTileCoords>, bool),
    Resident(Vec<WorldTileCoords>),
    NonUniform,
}

fn uniform_descendant_level(
    coords: WorldTileCoords,
    wanted: &[WorldTileCoords],
    max_depth: u8,
) -> Option<(crate::coords::ZoomLevel, u8)> {
    let level = wanted.first()?.z;
    let depth = u8::from(level).checked_sub(u8::from(coords.z))?;
    if depth == 0
        || depth > max_depth.min(DEFAULT_DESCENDANT_DEPTH)
        || wanted.iter().any(|tile| tile.z != level)
    {
        return None;
    }
    Some((level, depth))
}

fn for_each_descendant(
    coords: WorldTileCoords,
    level: crate::coords::ZoomLevel,
    depth: u8,
    mut f: impl FnMut(WorldTileCoords),
) {
    let side = 1_i32 << depth;
    let base_x = coords.x << depth;
    let base_y = coords.y << depth;
    for dy in 0..side {
        for dx in 0..side {
            f(WorldTileCoords::from((base_x + dx, base_y + dy, level)));
        }
    }
}

/// Single-pass scan over every descendant at a uniform finer level: returns `Settled` when all
/// children loaded or settled as missing, or `Resident` loaded children in canonical order.
fn scan_descendant_level(
    (source_id, coords, minzoom): (&RasterSourceId, WorldTileCoords, u8),
    wanted: &[WorldTileCoords],
    max_depth: u8,
    sources: &impl HasTile,
    world: &World,
    is_raster_missing: &impl Fn(&RasterSourceId, WorldTileCoords, &World) -> bool,
) -> DescendantScan {
    let Some((level, depth)) = uniform_descendant_level(coords, wanted, max_depth) else {
        return DescendantScan::NonUniform;
    };
    let mut resident = Vec::new();
    let mut resolved = Vec::new();
    let mut settled_all = true;
    let mut mark_complete = false;
    for_each_descendant(coords, level, depth, |tile| {
        if sources.has_tile(tile, world) {
            resident.push(tile);
            if settled_all && !resolved.contains(&tile) {
                resolved.push(tile);
            }
            return;
        }
        if !settled_all {
            return;
        }
        if u8::from(tile.z) < minzoom {
            mark_complete = true;
        } else if is_raster_missing(source_id, tile, world) {
            match missing_tile_fallback(tile, minzoom, |c| is_raster_missing(source_id, c, world)) {
                Some(fallback) if sources.has_tile(fallback, world) => {
                    mark_complete = true;
                    if !resolved.contains(&fallback) {
                        resolved.push(fallback);
                    }
                }
                Some(_) => settled_all = false,
                None => mark_complete = true,
            }
        } else {
            settled_all = false;
        }
    });
    if settled_all {
        DescendantScan::Settled(resolved, mark_complete)
    } else {
        DescendantScan::Resident(resident)
    }
}
