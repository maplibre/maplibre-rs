//! Platform cache budgets, `z±1` eviction bias, and gentle parent handoff for [`super::retention_system`].

use std::{collections::HashSet, hash::BuildHasher};

use super::CacheBudget;
use crate::{
    coords::{WorldTileCoords, MAX_ZOOM},
    io::{
        tile_backpressure::{is_settled, tiles_in_flight, MAX_TILES_IN_FLIGHT},
        tile_retry::{self, RequestKind},
    },
    render::{
        eventually::{Eventually, Eventually::Initialized},
        memory_budget::{MemoryBudget, MemoryPressure},
    },
    tcs::world::World,
    vector::VectorBufferPool,
};

pub(super) const CACHE_TILES_PER_VIEW_TILE: usize = 3;
pub(super) const WASM_MIN_CACHE_TILES: usize = 4;
pub(super) const NATIVE_MIN_CACHE_TILES: usize = 8;
pub(super) const WASM_MAX_CACHE_TILES: usize = 96;
pub(super) const NATIVE_MAX_CACHE_TILES: usize = 224;
pub(super) const WASM_MIN_CACHE_BYTES: usize = 16 << 20;
pub(super) const WASM_CACHE_BYTES_PER_VIEW_TILE: usize = 2_816 << 10;
pub(super) const WASM_CACHE_BYTES: usize = 96 << 20;
pub(super) const WASM_TOTAL_GPU_BUFFER_SOFT_CAP: usize = 38 << 20;
pub(super) const WASM_LOW_CACHE_BYTES: usize = 5 << 20;
pub(super) const NATIVE_CACHE_BYTES: usize = 160 << 20;
pub(super) const NATIVE_LOW_CACHE_BYTES: usize = 24 << 20;
const MOVING_EVICT_SKIP_LIMIT: u8 = 8;
const MOVING_EVICT_TILE_DELTA: usize = 64;
const MOVING_EVICT_MIN_TILES: usize = 32;

pub(super) fn should_skip_moving_eviction(world: &mut World, tiles_len: usize) -> bool {
    let Some(ret) = world.resources.get::<super::TileRetention>() else {
        return false;
    };
    if cfg!(target_arch = "wasm32")
        || tiles_len < MOVING_EVICT_MIN_TILES
        || ret.moving_skip_streak >= MOVING_EVICT_SKIP_LIMIT
        || tiles_len
            > ret
                .last_evict_tiles_len
                .saturating_add(MOVING_EVICT_TILE_DELTA)
    {
        return false;
    }
    let moving = world
        .resources
        .get::<crate::render::memory_budget::FrameUploads>()
        .is_some_and(crate::render::memory_budget::FrameUploads::is_moving);
    let comfortable = world
        .resources
        .get::<MemoryBudget>()
        .is_none_or(|b| b.pressure() == MemoryPressure::Comfortable);
    if !(moving && comfortable) {
        return false;
    }
    let r = world.resources.get_or_init_mut::<super::TileRetention>();
    r.moving_skip_streak = r.moving_skip_streak.wrapping_add(1);
    true
}

pub(super) fn gpu_pools(
    resources: &crate::tcs::resources::Resources,
) -> (
    Option<&VectorBufferPool>,
    Option<&crate::sdf::SymbolBufferPool>,
    Option<&crate::mesh::MeshBufferPool>,
) {
    let vector = match resources.get::<Eventually<VectorBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    let symbol = match resources.get::<Eventually<crate::sdf::SymbolBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    let mesh = match resources.get::<Eventually<crate::mesh::MeshBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    (vector, symbol, mesh)
}

pub(super) fn effective_bytes_budget(
    budget_bytes: usize,
    kept_bytes: usize,
    vector_pool: Option<&VectorBufferPool>,
    symbol_pool: Option<&crate::sdf::SymbolBufferPool>,
    mesh_pool: Option<&crate::mesh::MeshBufferPool>,
) -> usize {
    let total_gpu = vector_pool.map_or(0, |p| p.device_buffer_bytes() as usize)
        + symbol_pool.map_or(0, |p| p.device_buffer_bytes() as usize)
        + mesh_pool.map_or(0, |p| p.device_buffer_bytes() as usize);
    tighten_bytes_for_gpu_cap(
        budget_bytes,
        kept_bytes,
        total_gpu,
        cfg!(target_arch = "wasm32"),
    )
}

pub(super) fn tighten_bytes_for_gpu_cap(
    budget_bytes: usize,
    kept_bytes: usize,
    total_gpu_device_bytes: usize,
    is_wasm: bool,
) -> usize {
    if !is_wasm
        || budget_bytes == usize::MAX
        || total_gpu_device_bytes <= WASM_TOTAL_GPU_BUFFER_SOFT_CAP
    {
        return budget_bytes;
    }
    let excess = total_gpu_device_bytes - WASM_TOTAL_GPU_BUFFER_SOFT_CAP;
    budget_bytes.min(kept_bytes.saturating_sub(excess))
}

pub(super) const fn clamp_usize(value: usize, min: usize, max: usize) -> usize {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

pub(super) const fn cache_budget_for_platform(
    pressure: MemoryPressure,
    view_tiles: usize,
    is_wasm: bool,
) -> CacheBudget {
    let (min_tiles, max_tiles, low_bytes) = if is_wasm {
        (
            WASM_MIN_CACHE_TILES,
            WASM_MAX_CACHE_TILES,
            WASM_LOW_CACHE_BYTES,
        )
    } else {
        (
            NATIVE_MIN_CACHE_TILES,
            NATIVE_MAX_CACHE_TILES,
            NATIVE_LOW_CACHE_BYTES,
        )
    };
    match pressure {
        MemoryPressure::Critical => CacheBudget { tiles: 0, bytes: 0 },
        MemoryPressure::Low => CacheBudget {
            tiles: min_tiles,
            bytes: low_bytes,
        },
        MemoryPressure::Comfortable => {
            let scaled = view_tiles.saturating_mul(CACHE_TILES_PER_VIEW_TILE);
            let tiles = clamp_usize(scaled, min_tiles, max_tiles);
            let bytes = if is_wasm {
                let scaled_bytes = view_tiles.saturating_mul(WASM_CACHE_BYTES_PER_VIEW_TILE);
                clamp_usize(scaled_bytes, WASM_MIN_CACHE_BYTES, WASM_CACHE_BYTES)
            } else {
                NATIVE_CACHE_BYTES
            };
            CacheBudget { tiles, bytes }
        }
    }
}

/// Returns `true` when `coords` is a direct `z - 1` parent or `z + 1` child of any `in_use` tile
/// so pinch-zoom oscillations retain adjacent zoom history ahead of unrelated tiles.
pub(super) fn is_adjacent_zoom_relative<S: BuildHasher>(
    coords: WorldTileCoords,
    in_use: &HashSet<WorldTileCoords, S>,
) -> bool {
    if coords.get_parent().is_some_and(|p| in_use.contains(&p)) {
        return true;
    }
    usize::from(u8::from(coords.z)) + 1 < MAX_ZOOM
        && coords
            .get_children()
            .into_iter()
            .any(|child| in_use.contains(&child))
}

fn has_near_gpu_stand_in(pool: Option<&VectorBufferPool>, coords: WorldTileCoords) -> bool {
    let Some(pool) = pool else {
        return false;
    };
    let idx = pool.as_ref();
    if idx.get_layers(coords).is_some() {
        return true;
    }
    if coords
        .get_parent()
        .is_some_and(|p| idx.get_layers(p).is_some())
    {
        return true;
    }
    usize::from(u8::from(coords.z)) + 1 < MAX_ZOOM
        && coords
            .get_children()
            .into_iter()
            .any(|c| idx.get_layers(c).is_some())
}

/// Spares nearest in-flight `z - 1..z - 4` ancestor requests from immediate cancellation when an
/// `in_use` child still lacks any `Δz <= 1` GPU stand-in and memory/flight slots allow.
pub(super) fn gentle_handoff_in_flight_parents<S: BuildHasher>(
    world: &World,
    in_use: &HashSet<WorldTileCoords, S>,
) -> Vec<WorldTileCoords> {
    let pressure = world
        .resources
        .get::<MemoryBudget>()
        .map_or(MemoryPressure::Comfortable, MemoryBudget::pressure);
    if pressure != MemoryPressure::Comfortable || tiles_in_flight(world) >= MAX_TILES_IN_FLIGHT {
        return Vec::new();
    }
    let vector_pool = match world.resources.get::<Eventually<VectorBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    let mut protected = Vec::new();
    for &coords in in_use {
        if has_near_gpu_stand_in(vector_pool, coords) {
            continue;
        }
        let mut ancestor = coords.get_parent();
        for _ in 0..4 {
            let Some(anc) = ancestor else {
                break;
            };
            let in_flight_ancestor = !is_settled(&world.tiles, anc)
                || tile_retry::is_pending(world, anc, RequestKind::Vector);
            if in_flight_ancestor {
                if !in_use.contains(&anc) && !protected.contains(&anc) {
                    protected.push(anc);
                    if protected.len() >= 4 {
                        return protected;
                    }
                }
                break;
            }
            ancestor = anc.get_parent();
        }
    }
    protected
}

#[cfg(test)]
mod tests {
    use super::gentle_handoff_in_flight_parents;
    use crate::{
        coords::{WorldTileCoords, ZoomLevel},
        io::tile_retry::{self, RequestKind},
        tcs::world::World,
        vector::VectorLayerBucketComponent,
    };

    #[test]
    fn gentle_handoff_spares_in_flight_coarse_ancestor_until_child_settles() {
        let mut world = World::default();
        let target_z14 = WorldTileCoords {
            x: 8192,
            y: 5400,
            z: ZoomLevel::new(14),
        };
        let coarse_z11 = target_z14
            .get_parent()
            .and_then(|p| p.get_parent())
            .and_then(|p| p.get_parent())
            .expect("z11 coarse ancestor");
        world
            .tiles
            .spawn_mut(coarse_z11)
            .expect("spawn")
            .insert(VectorLayerBucketComponent::default());
        let attempt = tile_retry::next_attempt(&mut world);
        tile_retry::started(&mut world, coarse_z11, RequestKind::Vector, attempt, None);
        let in_use = std::collections::HashSet::from([target_z14]);

        let spared = gentle_handoff_in_flight_parents(&world, &in_use);
        assert_eq!(spared, vec![coarse_z11]);
    }
}
