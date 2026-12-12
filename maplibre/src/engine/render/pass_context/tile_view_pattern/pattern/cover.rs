//! Source shape selection, covering overlap pairing, and sub-tile clip rectangles.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{CHILDREN_SEARCH_DEPTH, COMPLETE_CHILDREN_SEARCH_DEPTH};
use crate::{
    coords::{WorldTileCoords, Zoom, ZoomLevel},
    render::tile_view_pattern::{HasTile, SourceShapes, TileShape},
    tcs::world::World,
};

/// The loaded shapes nearest to `coords` in the pyramid: the tile itself, complete children,
/// a parent, or whatever children exist. A parent already standing in for another view tile
/// is not drawn twice.
pub(super) fn source_shapes<T: HasTile>(
    container: &T,
    coords: WorldTileCoords,
    zoom: Zoom,
    world: &World,
    used_parents: &mut FxHashSet<WorldTileCoords>,
) -> SourceShapes {
    source_shapes_bounded(container, coords, zoom, world, used_parents, None)
}

/// Candidate source tile selection holding a single tile without heap allocation.
pub(super) enum CoverTiles {
    Single(WorldTileCoords),
    Many(Vec<WorldTileCoords>),
}

pub(super) fn source_shapes_bounded<T: HasTile>(
    container: &T,
    coords: WorldTileCoords,
    zoom: Zoom,
    world: &World,
    used_parents: &mut FxHashSet<WorldTileCoords>,
    max_zoom: Option<u8>,
) -> SourceShapes {
    let max_child_depth = max_zoom.map_or(usize::MAX, |max_z| {
        usize::from(max_z.saturating_sub(u8::from(coords.z)))
    });
    let cover = if container.has_tile(coords, world) {
        Some(CoverTiles::Single(coords))
    } else if let Some(children) = container.get_complete_children(
        coords,
        world,
        COMPLETE_CHILDREN_SEARCH_DEPTH.min(max_child_depth),
    ) {
        (!children.is_empty()).then_some(CoverTiles::Many(children))
    } else {
        let parent = container.get_available_parent(coords, world);
        let partial_depth = if parent.is_some() {
            COMPLETE_CHILDREN_SEARCH_DEPTH
        } else {
            CHILDREN_SEARCH_DEPTH
        }
        .min(max_child_depth);
        let partial = container
            .get_available_children(coords, world, partial_depth)
            .filter(|tiles| !tiles.is_empty());
        match (parent, partial) {
            (Some(parent), Some(children)) => {
                // Coarser backdrop first; TileMaskItem sorts coarse-to-fine so finer child
                // quadrants overwrite the parent's stencil without double-blending.
                let mut tiles = Vec::with_capacity(1 + children.len());
                tiles.push(parent);
                tiles.extend(children);
                Some(CoverTiles::Many(tiles))
            }
            (Some(parent), None) => Some(CoverTiles::Single(parent)),
            (None, Some(children)) => Some(CoverTiles::Many(children)),
            (None, None) => None,
        }
    };
    match cover {
        Some(tiles) => selected_shapes(coords, tiles, zoom, used_parents),
        None => SourceShapes::None,
    }
}

pub(super) fn selected_shapes(
    coords: WorldTileCoords,
    tiles: CoverTiles,
    zoom: Zoom,
    used_parents: &mut FxHashSet<WorldTileCoords>,
) -> SourceShapes {
    // Adjacent view tiles sharing an ancestor must not blend that ancestor repeatedly.
    let tiles = match tiles {
        CoverTiles::Single(tile) => {
            if tile.z < coords.z && !used_parents.insert(tile) {
                return SourceShapes::None;
            }
            CoverTiles::Single(tile)
        }
        CoverTiles::Many(mut tiles) => {
            tiles.retain(|tile| tile.z >= coords.z || used_parents.insert(*tile));
            if tiles.is_empty() {
                return SourceShapes::None;
            }
            CoverTiles::Many(tiles)
        }
    };
    shapes_from_tiles(coords, tiles, zoom)
}

/// Shapes for covering tiles that overlap `coords`: the tile itself, its descendants, or the
/// one ancestor standing in for it.
fn shapes_from_tiles(coords: WorldTileCoords, tiles: CoverTiles, zoom: Zoom) -> SourceShapes {
    match tiles {
        CoverTiles::Single(tile) if tile == coords => {
            SourceShapes::SourceEqTarget(TileShape::new(coords, zoom))
        }
        CoverTiles::Single(tile) if tile.z < coords.z => {
            SourceShapes::Parent(TileShape::new(tile, zoom))
        }
        CoverTiles::Single(tile) => SourceShapes::Children(vec![TileShape::new(tile, zoom)]),
        CoverTiles::Many(tiles) => match tiles.as_slice() {
            [tile] if *tile == coords => SourceShapes::SourceEqTarget(TileShape::new(coords, zoom)),
            [tile] if tile.z < coords.z => SourceShapes::Parent(TileShape::new(*tile, zoom)),
            _ => SourceShapes::Children(
                tiles
                    .into_iter()
                    .map(|tile| TileShape::new(tile, zoom))
                    .collect(),
            ),
        },
    }
}

/// Pre-indexed covering tiles supporting O(log N) / O(1) target-overlap queries without
/// scanning the entire covering slice for every terrain or view tile.
pub(crate) struct CoveringIndex {
    by_coords: FxHashMap<WorldTileCoords, usize>,
    canonical_sorted: Vec<(u64, usize, WorldTileCoords)>,
    non_canonical: Vec<(usize, WorldTileCoords)>,
    min_z: u8,
    max_z: u8,
}

impl CoveringIndex {
    const MAX_CANONICAL_Z: u8 = 22;

    /// Builds an index over `covering` once per frame/rebuild.
    pub(crate) fn new(covering: &[WorldTileCoords]) -> Self {
        let mut by_coords = FxHashMap::with_capacity_and_hasher(covering.len(), Default::default());
        let mut canonical_sorted = Vec::with_capacity(covering.len());
        let mut non_canonical = Vec::new();
        let mut min_z = u8::MAX;
        let mut max_z = 0_u8;
        for (idx, &tile) in covering.iter().enumerate() {
            let z = u8::from(tile.z);
            min_z = min_z.min(z);
            max_z = max_z.max(z);
            if by_coords.contains_key(&tile) {
                continue;
            }
            by_coords.insert(tile, idx);
            if let Some((tx, ty, tz)) = Self::canonical_coords(tile) {
                canonical_sorted.push((Self::sub_key(tx, ty, tz), idx, tile));
            } else {
                non_canonical.push((idx, tile));
            }
        }
        canonical_sorted.sort_unstable_by_key(|(key, _, _)| *key);
        Self {
            by_coords,
            canonical_sorted,
            non_canonical,
            min_z,
            max_z,
        }
    }

    /// Populates `out` with all covering tiles overlapping `target` (ancestors, exact match,
    /// or descendants) in their original covering order.
    pub(crate) fn shapes_for_into(&self, target: WorldTileCoords, out: &mut Vec<WorldTileCoords>) {
        out.clear();
        if self.by_coords.is_empty() {
            return;
        }
        let mut hits: SmallVec<[(usize, WorldTileCoords); 8]> = SmallVec::new();
        let tz = u8::from(target.z);
        let top_z = tz.min(self.max_z);
        if top_z >= self.min_z {
            for z in (self.min_z..=top_z).rev() {
                if let Some(anc) = ancestor_at(target, ZoomLevel::new(z))
                    && let Some(&idx) = self.by_coords.get(&anc)
                {
                    hits.push((idx, anc));
                }
            }
        }
        if tz < self.max_z {
            if let Some((tx, ty, _)) = Self::canonical_coords(target) {
                let shift = Self::MAX_CANONICAL_Z - tz;
                let lo_x = tx << shift;
                let lo_y = ty << shift;
                let mask = (1_u32 << shift) - 1;
                let hi_x = lo_x | mask;
                let hi_y = lo_y | mask;
                let lo = Self::morton_22(lo_x, lo_y) << 5;
                let hi = (Self::morton_22(hi_x, hi_y) << 5) | 31;
                let start = self.canonical_sorted.partition_point(|(k, _, _)| *k < lo);
                if let Some(tail) = self.canonical_sorted.get(start..) {
                    for &(key, idx, tile) in tail {
                        if key > hi {
                            break;
                        }
                        if u8::from(tile.z) > tz {
                            hits.push((idx, tile));
                        }
                    }
                }
            }
            for &(idx, tile) in &self.non_canonical {
                if tile.z > target.z && overlaps(target, tile) {
                    hits.push((idx, tile));
                }
            }
        }
        if hits.len() > 1 {
            hits.sort_unstable_by_key(|(idx, _)| *idx);
        }
        out.extend(hits.into_iter().map(|(_, tile)| tile));
    }

    #[inline]
    fn canonical_coords(tile: WorldTileCoords) -> Option<(u32, u32, u8)> {
        let z = u8::from(tile.z);
        if z > Self::MAX_CANONICAL_Z || tile.x < 0 || tile.y < 0 {
            return None;
        }
        let limit = 1_i64 << z;
        if i64::from(tile.x) >= limit || i64::from(tile.y) >= limit {
            return None;
        }
        Some((tile.x as u32, tile.y as u32, z))
    }

    #[inline]
    fn sub_key(tx: u32, ty: u32, tz: u8) -> u64 {
        let shift = Self::MAX_CANONICAL_Z - tz;
        (Self::morton_22(tx << shift, ty << shift) << 5) | u64::from(tz)
    }

    #[inline]
    const fn part1by1(v: u32) -> u64 {
        let mut x = (v as u64) & 0x003F_FFFF;
        x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFF;
        x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FF;
        x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
        x = (x | (x << 2)) & 0x3333_3333_3333_3333;
        (x | (x << 1)) & 0x5555_5555_5555_5555
    }

    #[inline]
    const fn morton_22(x: u32, y: u32) -> u64 {
        Self::part1by1(x) | (Self::part1by1(y) << 1)
    }
}

/// The tiles of a covering that overlap a view tile: the tile itself, its descendants, or the
/// ancestor standing in for it, as GL JS `getTerrainCoords` pairs them.
pub fn covering_shapes_for(
    target: WorldTileCoords,
    covering: &[WorldTileCoords],
) -> Vec<WorldTileCoords> {
    covering
        .iter()
        .copied()
        .filter(|source| overlaps(target, *source))
        .collect()
}

fn overlaps(target: WorldTileCoords, source: WorldTileCoords) -> bool {
    if source.z >= target.z {
        ancestor_at(source, target.z) == Some(target)
    } else {
        ancestor_at(target, source.z) == Some(source)
    }
}

pub(super) fn ancestor_at(tile: WorldTileCoords, level: ZoomLevel) -> Option<WorldTileCoords> {
    let tz = u8::from(tile.z);
    let lz = u8::from(level);
    if tz < lz {
        return None;
    }
    let dz = tz - lz;
    if dz == 0 {
        return Some(tile);
    }
    if dz >= 31 {
        return None;
    }
    Some(WorldTileCoords {
        x: tile.x >> dz,
        y: tile.y >> dz,
        z: level,
    })
}

/// The square of its tile a shape draws, in tile coordinates: that of the finer tile it is
/// drawn within, or the whole tile.
pub(super) fn clip_region(
    shape: &TileShape,
) -> crate::render::resource::vertex_buffer::formats::Vec4f32 {
    let Some(within) = shape.within else {
        return crate::render::resource::vertex_buffer::formats::WHOLE_TILE;
    };
    let levels = i32::from(u8::from(within.z)) - i32::from(u8::from(shape.coords.z));
    if levels <= 0 || within.x >> levels != shape.coords.x || within.y >> levels != shape.coords.y {
        return crate::render::resource::vertex_buffer::formats::WHOLE_TILE;
    }
    let size = crate::coords::EXTENT / f64::from(1_u32 << levels);
    let x = f64::from(within.x - (shape.coords.x << levels)) * size;
    let y = f64::from(within.y - (shape.coords.y << levels)) * size;
    [x as f32, y as f32, (x + size) as f32, (y + size) as f32]
}

#[cfg(test)]
mod tests {
    use super::{covering_shapes_for, CoveringIndex};
    use crate::coords::{WorldTileCoords, ZoomLevel};

    #[test]
    fn covering_index_matches_linear_scan_across_levels_and_wraps() {
        let covering = vec![
            WorldTileCoords::from((3, 5, ZoomLevel::new(4))),
            WorldTileCoords::from((28, 42, ZoomLevel::new(7))),
            WorldTileCoords::from((56, 84, ZoomLevel::new(8))),
            WorldTileCoords::from((57, 85, ZoomLevel::new(8))),
            WorldTileCoords::from((112, 168, ZoomLevel::new(9))),
            WorldTileCoords::from((3650, 6235, ZoomLevel::new(14))),
            WorldTileCoords::from((-1, 3, ZoomLevel::new(4))),
            WorldTileCoords::from((-3, 6, ZoomLevel::new(5))),
        ];
        let index = CoveringIndex::new(&covering);
        let targets = [
            WorldTileCoords::from((3, 5, ZoomLevel::new(4))),
            WorldTileCoords::from((7, 10, ZoomLevel::new(5))),
            WorldTileCoords::from((28, 42, ZoomLevel::new(7))),
            WorldTileCoords::from((14602, 24941, ZoomLevel::new(16))),
            WorldTileCoords::from((0, 0, ZoomLevel::new(2))),
            WorldTileCoords::from((-2, 3, ZoomLevel::new(4))),
        ];
        let mut indexed = Vec::new();
        for target in targets {
            index.shapes_for_into(target, &mut indexed);
            assert_eq!(
                indexed,
                covering_shapes_for(target, &covering),
                "mismatch for target {target:?}"
            );
        }
    }
}
