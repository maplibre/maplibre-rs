//! Frame cache for resolved vector source and paint tile sets.
use rustc_hash::FxHashSet;

use super::{FrameUploadSources, FreshTightTiles};
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::tile_sources::{clamp_to_max_zoom, source_max_zoom, TileKind},
    render::{
        eventually::{Eventually, Eventually::Initialized},
        tile_view_pattern::DEFAULT_TILE_SIZE,
        view_state::ViewState,
    },
    style::Style,
    tcs::world::World,
    terrain::{
        drape_targets::select_vector_targets, queue_system::uniforms::has_present_ancestor,
        request_system::DrapeRequests, resources::TerrainResources,
    },
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FrameSourcesKey {
    view_tiles_present: bool,
    view_tiles_hash: u64,
    zoom_level: ZoomLevel,
    style_rev: u64,
    arrival_epoch: u64,
    pool_rev: u64,
    pool_evict: u64,
    tiles_len: usize,
    terrain_active: bool,
    pub(super) terrain_settled: bool,
    retained_drapes_len: usize,
    retained_drapes_hash: u64,
    multi_active: bool,
    current_slot: Option<u32>,
    drape_view: Option<u32>,
    drape_hash: u64,
    fallback_hash: u64,
}

#[derive(Default)]
pub(super) struct FrameSourcesCache {
    pub(super) key: Option<FrameSourcesKey>,
    pub(super) result: Option<FrameUploadSources>,
    pub(super) view_tiles_scratch: Vec<WorldTileCoords>,
    pub(super) needs_view_tiles_for_paint: Option<(u64, bool)>,
}

/// Digest of `coords` as a set. A covering lists its tiles nearest the camera's focus first, so
/// an orbit reorders an unchanged covering; the sources resolved from it stay the same set.
pub(super) fn hash_coord_set(coords: &[WorldTileCoords]) -> u64 {
    use std::hash::{Hash, Hasher};
    coords.iter().fold(coords.len() as u64, |digest, c| {
        let mut hasher = rustc_hash::FxHasher::default();
        c.hash(&mut hasher);
        digest.wrapping_add(hasher.finish())
    })
}

fn hash_retained_drapes(drapes: &FxHashSet<WorldTileCoords>) -> u64 {
    use std::hash::{Hash, Hasher};
    drapes.iter().fold(drapes.len() as u64, |digest, c| {
        let mut hasher = rustc_hash::FxHasher::default();
        c.hash(&mut hasher);
        digest.wrapping_add(hasher.finish())
    })
}

fn terrain_key_fields(world: &World, terrain_active: bool) -> (bool, u64, usize, u64) {
    if !terrain_active {
        return (true, 0, 0, 0);
    }
    let settled = world
        .resources
        .get::<crate::terrain::DrapePhase>()
        .is_none_or(|p| p.targets.is_empty())
        && !world
            .resources
            .get::<crate::terrain::queue_system::PendingDrapes>()
            .is_some_and(crate::terrain::queue_system::PendingDrapes::any_pending);
    let drape_hash = world
        .resources
        .get::<DrapeRequests>()
        .map_or(0, |r| hash_coord_set(&r.0));
    let (retained_len, retained_hash) = world
        .resources
        .get::<crate::render::eye_covering::SlotResidencyFloor>()
        .map_or((0, 0), |f| {
            (
                f.retained_drapes.len(),
                hash_retained_drapes(&f.retained_drapes),
            )
        });
    (settled, drape_hash, retained_len, retained_hash)
}

pub(super) fn build_frame_sources_key(
    world: &World,
    style: &Style,
    view_state: &ViewState,
    view_tiles: Option<&[WorldTileCoords]>,
) -> Option<FrameSourcesKey> {
    let multi_active = world
        .resources
        .get::<crate::render::eye_covering::MultiViewExtractCovering>()
        .is_some_and(|m| m.active);
    let Some(Initialized(pool)) = world
        .resources
        .get::<Eventually<crate::vector::VectorBufferPool>>()
    else {
        return None;
    };
    let terrain_active = style.terrain.is_some();
    let (terrain_settled, drape_hash, retained_drapes_len, retained_drapes_hash) =
        terrain_key_fields(world, terrain_active);
    let fallback_hash = world
        .resources
        .get::<crate::vector::request_system::VectorFallbackTiles>()
        .map_or(0, |f| hash_coord_set(&f.0));
    let slot_raw = |s: &Option<crate::render::eye_covering::ViewSlotId>| {
        s.map(crate::render::eye_covering::ViewSlotId::as_u32)
    };
    Some(FrameSourcesKey {
        view_tiles_present: view_tiles.is_some(),
        view_tiles_hash: view_tiles.map_or(0, hash_coord_set),
        zoom_level: view_state.zoom().zoom_level(DEFAULT_TILE_SIZE),
        style_rev: style.revision(),
        arrival_epoch: crate::vector::arrival_epoch(world),
        pool_rev: pool.revision(),
        pool_evict: pool.eviction_generation(),
        tiles_len: world.tiles.len(),
        terrain_active,
        terrain_settled,
        retained_drapes_len,
        retained_drapes_hash,
        multi_active,
        current_slot: world
            .resources
            .get::<crate::render::eye_covering::CurrentViewSlot>()
            .and_then(|s| slot_raw(&s.0)),
        drape_view: world
            .resources
            .get::<crate::render::eye_covering::DrapeView>()
            .and_then(|v| slot_raw(&v.0)),
        drape_hash,
        fallback_hash,
    })
}

pub(super) fn update_loose_tight_tiles(world: &mut World, fresh_tight: Option<&FreshTightTiles>) {
    if let Some((level, tiles)) = fresh_tight {
        let host_frame = crate::render::frame_signals::host_frame_in_progress(world);
        let cache = world
            .resources
            .get_or_init_mut::<crate::render::eye_covering::FrameLooseCovering>();
        if cache.host_frame != host_frame {
            *cache = crate::render::eye_covering::FrameLooseCovering::for_host_frame(host_frame);
        }
        cache.tight_view_tiles = Some((
            Some(std::sync::Arc::clone(tiles)),
            crate::render::view_state::ViewStatePadding::Tight,
            *level,
        ));
    }
}

pub(super) fn terrain_sources(
    world: &World,
    style: &Style,
) -> (Vec<WorldTileCoords>, FxHashSet<WorldTileCoords>) {
    let max_zoom = source_max_zoom(style, TileKind::Vector);
    let terrain = match world.resources.get::<Eventually<TerrainResources>>() {
        Some(Initialized(t)) => Some(t),
        _ => None,
    };
    let targets = std::iter::once(WorldTileCoords::default())
        .chain(
            world
                .resources
                .get::<DrapeRequests>()
                .into_iter()
                .flat_map(|requests| requests.0.iter().copied()),
        )
        .chain(
            world
                .resources
                .get::<crate::render::eye_covering::SlotResidencyFloor>()
                .into_iter()
                .flat_map(|floor| floor.retained_drapes.iter().copied()),
        );
    let selected = select_vector_targets(targets, world);
    let mut seen = FxHashSet::default();
    let mut uncovered_list = Vec::new();
    let mut covered_list = Vec::new();
    let mut uncovered_set = FxHashSet::default();
    for (target, shapes) in selected {
        let is_uncovered = terrain
            .is_some_and(|t| t.drape_texture(target).is_none() && !has_present_ancestor(target, t));
        for source in shapes
            .into_iter()
            .filter(|shape| shape.raster_source.is_none())
            .map(|shape| shape.coords)
            .chain(std::iter::once(clamp_to_max_zoom(target, max_zoom)))
        {
            if is_uncovered {
                uncovered_set.insert(source);
            }
            if seen.insert(source) {
                if is_uncovered {
                    uncovered_list.push(source);
                } else {
                    covered_list.push(source);
                }
            }
        }
    }
    uncovered_list.extend(covered_list);
    (uncovered_list, uncovered_set)
}

/// Orders `tiles` closest to the camera orbit center first so central viewport tiles upload
/// before edge tiles during continuous zoom crossings.
pub(super) fn sort_tiles_center_out(tiles: &mut [WorldTileCoords], view_state: &ViewState) {
    if tiles.len() <= 1 {
        return;
    }
    let scale_z0 = view_state.zoom().scale_to_zoom_level(ZoomLevel::new(0)) / DEFAULT_TILE_SIZE;
    let pos = view_state.camera().position();
    let cam_x = (pos.x * scale_z0).rem_euclid(1.0);
    let cam_y = pos.y * scale_z0;
    tiles.sort_by(|a, b| {
        let dist = |c: WorldTileCoords| {
            let inv_n = 1.0_f64 / f64::from(1_u32 << u8::from(c.z).min(24));
            let tx = (f64::from(c.x) + 0.5) * inv_n;
            let ty = (f64::from(c.y) + 0.5) * inv_n;
            let raw_dx = (tx - cam_x).rem_euclid(1.0);
            let dx = raw_dx.min(1.0 - raw_dx);
            let dy = ty - cam_y;
            dx * dx + dy * dy
        };
        dist(*a).total_cmp(&dist(*b))
    });
}

/// Returns `true` when every stand-in covering `target` is at `z`, a descendant, or a `z - 1`
/// parent (`Δz <= 1`), leaving `Δz >= 2` coarse ancestors in the uncovered fast lane.
#[inline]
pub(super) fn is_near_gpu_stand_in(target: WorldTileCoords, cover: &[WorldTileCoords]) -> bool {
    !cover.is_empty()
        && cover
            .iter()
            .all(|&s| s.z >= target.z || u8::from(target.z).saturating_sub(u8::from(s.z)) <= 1)
}

/// Retains GPU stand-ins matching `cover.rs::source_shapes_bounded`: the tile itself, complete
/// children, or coarse parent backdrop plus any loaded partial finer children.
pub(super) fn append_missing_gpu_stand_ins(
    world: &World,
    tiles: &[WorldTileCoords],
    gpu_vector: &impl crate::render::tile_view_pattern::HasTile,
    painted_tiles: &mut Vec<WorldTileCoords>,
) {
    use crate::render::tile_view_pattern::{
        coverage::COMPLETE_CHILDREN_SEARCH_DEPTH, CHILDREN_SEARCH_DEPTH,
    };
    let mut seen_painted: FxHashSet<_> = painted_tiles.iter().copied().collect();
    for &coords in tiles {
        if gpu_vector.has_tile(coords, world) {
            if seen_painted.insert(coords) {
                painted_tiles.push(coords);
            }
            continue;
        }
        if let Some(complete) =
            gpu_vector.get_complete_children(coords, world, COMPLETE_CHILDREN_SEARCH_DEPTH)
        {
            for stand_in in complete {
                if seen_painted.insert(stand_in) {
                    painted_tiles.push(stand_in);
                }
            }
            continue;
        }
        let parent = gpu_vector.get_available_parent(coords, world);
        if let Some(ancestor) = parent
            && seen_painted.insert(ancestor)
        {
            painted_tiles.push(ancestor);
        }
        let depth = if parent.is_some() {
            COMPLETE_CHILDREN_SEARCH_DEPTH
        } else {
            CHILDREN_SEARCH_DEPTH
        };
        for stand_in in gpu_vector
            .get_available_children(coords, world, depth)
            .into_iter()
            .flatten()
        {
            if seen_painted.insert(stand_in) {
                painted_tiles.push(stand_in);
            }
        }
    }
}
