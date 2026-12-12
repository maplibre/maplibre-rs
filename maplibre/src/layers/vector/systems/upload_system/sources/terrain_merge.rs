//! Merges terrain `DrapeRequests` sources with elevated `view_tiles` upload targets.
use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::{
    cache::{append_missing_gpu_stand_ins, terrain_sources},
    partition_non_terrain_sources, FrameUploadSources,
};
use crate::{
    coords::WorldTileCoords, render::tile_view_pattern::HasTile, style::Style, tcs::world::World,
};

fn extend_unique(
    dst: &mut Vec<WorldTileCoords>,
    seen: &mut FxHashSet<WorldTileCoords>,
    items: impl IntoIterator<Item = WorldTileCoords>,
) {
    for coords in items {
        if seen.insert(coords) {
            dst.push(coords);
        }
    }
}

pub(super) fn merge_terrain_and_view_sources(
    world: &World,
    style: &Style,
    view_tiles: Option<&[WorldTileCoords]>,
    cpu_vector: &impl HasTile,
    gpu_vector: &impl HasTile,
) -> FrameUploadSources {
    let (terrain_src, mut uncov) = terrain_sources(world, style);
    let Some(tiles) = view_tiles else {
        let painted_arc: Arc<[WorldTileCoords]> = Arc::from(terrain_src);
        return FrameUploadSources {
            source_tiles: Arc::clone(&painted_arc),
            painted_tiles: Arc::clone(&painted_arc),
            active_painted_tiles: painted_arc,
            uncovered: Arc::new(uncov),
        };
    };

    let (view_src, mut view_active, view_retained, view_uncov, all_view_painted) =
        partition_non_terrain_sources(world, Some(tiles), cpu_vector, gpu_vector);
    if !all_view_painted {
        append_missing_gpu_stand_ins(world, tiles, gpu_vector, &mut view_active);
    }
    uncov.extend(view_uncov);

    let mut seen_src = FxHashSet::default();
    let mut source_tiles = Vec::with_capacity(terrain_src.len() + view_src.len());
    extend_unique(
        &mut source_tiles,
        &mut seen_src,
        terrain_src.iter().copied().filter(|c| uncov.contains(c)),
    );
    extend_unique(
        &mut source_tiles,
        &mut seen_src,
        view_src.iter().copied().filter(|c| uncov.contains(c)),
    );
    extend_unique(
        &mut source_tiles,
        &mut seen_src,
        terrain_src.iter().copied(),
    );
    extend_unique(&mut source_tiles, &mut seen_src, view_src);

    let mut seen_painted = FxHashSet::default();
    let mut active_painted = Vec::with_capacity(terrain_src.len() + view_active.len());
    extend_unique(&mut active_painted, &mut seen_painted, terrain_src);
    extend_unique(&mut active_painted, &mut seen_painted, view_active);

    let active_arc: Arc<[WorldTileCoords]> = Arc::from(active_painted);
    let painted_arc = if view_retained.is_empty() {
        Arc::clone(&active_arc)
    } else {
        let mut painted = active_arc.to_vec();
        extend_unique(&mut painted, &mut seen_painted, view_retained);
        Arc::from(painted)
    };
    FrameUploadSources {
        source_tiles: Arc::from(source_tiles),
        painted_tiles: painted_arc,
        active_painted_tiles: active_arc,
        uncovered: Arc::new(uncov),
    }
}
