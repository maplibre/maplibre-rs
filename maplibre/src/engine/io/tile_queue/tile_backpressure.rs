//! Bounds how many tiles are being fetched and processed at once.
//!
//! A covering can ask for hundreds of tiles in one frame: a flight's destination joins the
//! requests, and a warm disk cache answers every one of them within a second. Each worker
//! then tessellates a tile at a time, and a low-zoom planet tile takes hundreds of
//! megabytes while it is being built. Processing dozens at once exhausts a headset's memory
//! limit. The request systems take the nearest tiles first and stop once this many are in
//! flight, so a burst becomes a stream the frame loop drains.

use crate::{
    coords::WorldTileCoords,
    io::tile_load,
    tcs::{memory_budget::MemoryBudget, tiles::Tiles, world::World},
};

/// Tiles that may be fetched or processed at the same time across every source.
pub const MAX_TILES_IN_FLIGHT: usize = 16;

/// Records whether each request family had to skip at least one wanted tile in its last run
/// because the in-flight request budget was exhausted (`budget == 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BackpressureDeferred {
    pub vector: bool,
    pub raster: bool,
    pub dem: bool,
}

impl BackpressureDeferred {
    fn any(self) -> bool {
        self.vector || self.raster || self.dem
    }
}

/// Updates whether the vector request pass deferred wanted tiles under backpressure.
pub(crate) fn set_vector_deferred(world: &mut World, deferred: bool) {
    world
        .resources
        .get_or_init_mut::<BackpressureDeferred>()
        .vector = deferred;
}

/// Updates whether the raster request pass deferred wanted tiles under backpressure.
#[cfg(feature = "raster")]
pub(crate) fn set_raster_deferred(world: &mut World, deferred: bool) {
    world
        .resources
        .get_or_init_mut::<BackpressureDeferred>()
        .raster = deferred;
}

/// Updates whether the DEM request pass deferred wanted tiles under backpressure.
pub(crate) fn set_dem_deferred(world: &mut World, deferred: bool) {
    world
        .resources
        .get_or_init_mut::<BackpressureDeferred>()
        .dem = deferred;
}

fn backpressure_deferred(world: &World) -> BackpressureDeferred {
    world
        .resources
        .get::<BackpressureDeferred>()
        .copied()
        .unwrap_or_default()
}

/// Whether the last raster request pass deferred wanted tiles under backpressure.
#[cfg(feature = "raster")]
pub(crate) fn has_raster_deferred(world: &World) -> bool {
    backpressure_deferred(world).raster
}

/// Whether the last DEM request pass deferred wanted tiles under backpressure.
pub(crate) fn has_dem_deferred(world: &World) -> bool {
    backpressure_deferred(world).dem
}

/// Whether wanted tiles remain unrequested while the host allows in-flight tile work.
pub(crate) fn has_unrequested_visible_tiles(world: &World) -> bool {
    backpressure_deferred(world).any() && allowed_in_flight(world) > 0
}

/// Whether deferred wanted tiles can be dispatched immediately on the next frame because
/// `tiles_in_flight` has dropped below the allowed in-flight ceiling.
pub(crate) fn has_ready_deferred_requests(world: &World) -> bool {
    has_unrequested_visible_tiles(world) && request_budget(world) > 0
}

/// Whether every request for the tile has produced its outcome or was given up.
pub(crate) fn is_settled(tiles: &Tiles, coords: WorldTileCoords) -> bool {
    !tile_load::is_loading(tiles, coords)
}

/// Tiles with a request that has not produced its outcome yet.
pub fn tiles_in_flight(world: &World) -> usize {
    tile_load::loading_count(world)
}

/// Cumulative count of tile requests admitted across all request families in `world`.
pub fn total_tile_requests(world: &World) -> u64 {
    tile_load::total_issued(world)
}

fn memory_budget(world: &World) -> MemoryBudget {
    world
        .resources
        .get::<MemoryBudget>()
        .copied()
        .unwrap_or_default()
}

fn allowed_in_flight(world: &World) -> usize {
    memory_budget(world).tiles_in_flight_allowed(MAX_TILES_IN_FLIGHT)
}

/// How many more tiles may be requested this frame: up to the in-flight bound, fewer
/// while the host is short of memory and none while it is nearly out.
pub fn request_budget(world: &World) -> usize {
    allowed_in_flight(world).saturating_sub(tiles_in_flight(world))
}

fn reserve_budget(available: usize, enabled: bool, divisor: usize, cap: usize) -> usize {
    let reserved = if enabled {
        (available / divisor).min(cap)
    } else {
        0
    };
    available - reserved
}

/// Shares available requests with the raster and DEM passes without starving vector tiles under pressure.
pub(crate) fn vector_request_budget(world: &World, has_dem_or_raster: bool) -> usize {
    let available = request_budget(world);
    if !has_dem_or_raster || available == 0 {
        return available;
    }
    let deferred = backpressure_deferred(world);
    let other_deferred = [
        deferred
            .raster
            .then(|| tile_load::loading_count_for_kind(world, tile_load::RequestKind::Raster)),
        deferred
            .dem
            .then(|| tile_load::loading_count_for_kind(world, tile_load::RequestKind::Dem)),
    ]
    .into_iter()
    .flatten()
    .min();
    if let Some(other) = other_deferred
        && tile_load::loading_count_for_kind(world, tile_load::RequestKind::Vector) > other
    {
        return available.saturating_sub(available.div_ceil(2).max(1));
    }
    reserve_budget(available, true, 2, 8)
}

/// Shares available requests with the raster pass so slow remote DEM fetches never starve
/// local or draped raster tiles.
pub(crate) fn dem_request_budget(world: &World, has_raster: bool) -> usize {
    let available = request_budget(world);
    if !has_raster || available == 0 {
        return available;
    }
    // Without the raster feature no raster request is ever deferred.
    #[cfg(feature = "raster")]
    let raster_deferred = has_raster_deferred(world);
    #[cfg(not(feature = "raster"))]
    let raster_deferred = false;
    if raster_deferred
        && tile_load::loading_count_for_kind(world, tile_load::RequestKind::Dem)
            > tile_load::loading_count_for_kind(world, tile_load::RequestKind::Raster)
    {
        return available.saturating_sub(available.div_ceil(2).max(1));
    }
    reserve_budget(available, true, 3, 8)
}

#[cfg(test)]
mod tests;
