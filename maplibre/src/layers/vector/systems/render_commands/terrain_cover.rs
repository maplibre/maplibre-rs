//! Overlap and finer-cover checks for draped terrain vector line suppression.

use crate::{
    coords::WorldTileCoords,
    render::tile_view_pattern::{coverage::covers_target, WgpuTileViewPattern},
    style::StyleLayerId,
    vector::VectorBufferPool,
};

/// Where one tile contains the other.
pub(in super::super) fn overlaps(a: WorldTileCoords, b: WorldTileCoords) -> bool {
    let (coarse, fine) = if u8::from(a.z) <= u8::from(b.z) {
        (a, b)
    } else {
        (b, a)
    };
    let levels = u8::from(fine.z) - u8::from(coarse.z);
    fine.x >> levels == coarse.x && fine.y >> levels == coarse.y
}

pub(super) fn finer_cover_covers_target<I>(
    tile: WorldTileCoords,
    within: Option<WorldTileCoords>,
    draw_coords: WorldTileCoords,
    finer_candidates: I,
) -> bool
where
    I: Iterator<Item = (WorldTileCoords, WorldTileCoords)>,
{
    let active_tile = within.unwrap_or(tile);
    if !overlaps(draw_coords, active_tile) {
        return false;
    }
    let target = if draw_coords.z >= active_tile.z {
        draw_coords
    } else {
        active_tile
    };
    let finer: Vec<WorldTileCoords> = finer_candidates
        .filter(|(coords, cover)| coords.z > tile.z && overlaps(target, *cover))
        .map(|(_, cover)| cover)
        .collect();
    !finer.is_empty() && covers_target(target, &finer)
}

/// Returns whether active finer vector tiles completely cover the active overlap of
/// `(tile, within)` on `draw_coords` for `style_layer`.
pub(in super::super) fn terrain_tile_has_finer_vector_cover(
    tile_view_pattern: &WgpuTileViewPattern,
    buffer_pool: &VectorBufferPool,
    style_layer: StyleLayerId,
    wrap: i32,
    tile: WorldTileCoords,
    within: Option<WorldTileCoords>,
    draw_coords: WorldTileCoords,
) -> bool {
    let (min_z, max_z) = tile_view_pattern.vector_zoom_bounds();
    if min_z >= max_z || u8::from(tile.z) >= max_z {
        return false;
    }
    let mut finer_candidates = Vec::new();
    for view_tile in tile_view_pattern.iter() {
        view_tile.render_kind(crate::io::tile_sources::TileKind::Vector, |shape| {
            if shape.wrap == wrap
                && shape.coords().z > tile.z
                && buffer_pool
                    .as_ref()
                    .get_layers(shape.coords())
                    .is_some_and(|entries| entries.iter().any(|e| e.style_layer_id == style_layer))
            {
                let cover = shape.within_tile().unwrap_or_else(|| shape.coords());
                finer_candidates.push((shape.coords(), cover));
            }
        });
    }
    finer_cover_covers_target(tile, within, draw_coords, finer_candidates.into_iter())
}

#[cfg(test)]
mod tests {
    use super::finer_cover_covers_target;
    use crate::coords::{WorldTileCoords, ZoomLevel};

    fn tile(z: u8, x: i32, y: i32) -> WorldTileCoords {
        WorldTileCoords {
            x,
            y,
            z: ZoomLevel::new(z),
        }
    }

    #[test]
    fn partial_finer_quadrant_never_suppresses_coarse_ancestor() {
        let coarse = tile(0, 0, 0);
        let draw_coords = tile(1, 0, 0);
        // Only 1 of 4 grandchildren inside (1, 0, 0) has finer vector data.
        let one_grandchild = [(tile(2, 0, 0), tile(2, 0, 0))];
        assert!(!finer_cover_covers_target(
            coarse,
            Some(draw_coords),
            draw_coords,
            one_grandchild.into_iter(),
        ));

        // Sibling quadrant (1, 1, 0) covered does NOT suppress (1, 0, 0).
        let other_quadrant = [(tile(1, 1, 0), tile(1, 1, 0))];
        assert!(!finer_cover_covers_target(
            coarse,
            Some(draw_coords),
            draw_coords,
            other_quadrant.into_iter(),
        ));

        // All 4 grandchildren inside (1, 0, 0) completely cover it -> suppress coarse fallback.
        let all_four = [
            (tile(2, 0, 0), tile(2, 0, 0)),
            (tile(2, 1, 0), tile(2, 1, 0)),
            (tile(2, 0, 1), tile(2, 0, 1)),
            (tile(2, 1, 1), tile(2, 1, 1)),
        ];
        assert!(finer_cover_covers_target(
            coarse,
            Some(draw_coords),
            draw_coords,
            all_four.into_iter(),
        ));
    }
}
