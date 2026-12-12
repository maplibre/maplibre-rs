#![allow(clippy::expect_used, clippy::panic)]

use super::{
    dem_request_budget, has_ready_deferred_requests, request_budget, set_raster_deferred,
    tiles_in_flight, vector_request_budget, MAX_TILES_IN_FLIGHT,
};
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::tile_retry::{
        completed, next_attempt, started, RequestDisposition, RequestKind, TileRequestOutcome,
    },
    render::memory_budget::{
        MemoryBudget, CRITICAL_MEMORY_BYTES, LOW_MEMORY_BYTES, TILES_IN_FLIGHT_WHEN_CRITICAL,
        TILES_IN_FLIGHT_WHEN_LOW,
    },
    tcs::world::World,
};

fn coords(x: i32, y: i32, z: u8) -> WorldTileCoords {
    WorldTileCoords {
        x,
        y,
        z: ZoomLevel::new(z),
    }
}

/// Admits a request as a request system does, returning its attempt.
fn request(world: &mut World, coords: WorldTileCoords, kind: RequestKind) -> u64 {
    let attempt = next_attempt(world);
    started(world, coords, kind, attempt, None);
    attempt
}

fn complete(world: &mut World, coords: WorldTileCoords, kind: RequestKind, attempt: u64) {
    completed(
        world,
        TileRequestOutcome {
            coords,
            kind,
            attempt: Some(attempt),
            disposition: RequestDisposition::Complete,
        },
    );
}

#[test]
fn the_budget_counts_every_unfinished_request_and_saturates_at_zero() {
    let mut world = World::default();
    assert_eq!(request_budget(&world), MAX_TILES_IN_FLIGHT);

    let attempts: Vec<_> = (0..MAX_TILES_IN_FLIGHT as i32 + 5)
        .map(|x| request(&mut world, coords(x, 0, 6), RequestKind::Vector))
        .collect();
    request(&mut world, coords(0, 1, 6), RequestKind::Dem);
    assert_eq!(tiles_in_flight(&world), MAX_TILES_IN_FLIGHT + 6);
    assert_eq!(request_budget(&world), 0);

    for (x, attempt) in attempts.iter().enumerate().take(10) {
        complete(
            &mut world,
            coords(x as i32, 0, 6),
            RequestKind::Vector,
            *attempt,
        );
    }
    assert_eq!(tiles_in_flight(&world), MAX_TILES_IN_FLIGHT - 4);
    assert_eq!(request_budget(&world), 4);
}

#[test]
fn few_tiles_are_requested_while_memory_is_low_or_critical() {
    let mut world = World::default();
    world.resources.insert(MemoryBudget {
        available_bytes: Some(LOW_MEMORY_BYTES - 1),
    });
    assert_eq!(request_budget(&world), TILES_IN_FLIGHT_WHEN_LOW);
    world.resources.insert(MemoryBudget {
        available_bytes: Some(CRITICAL_MEMORY_BYTES - 1),
    });
    assert_eq!(request_budget(&world), TILES_IN_FLIGHT_WHEN_CRITICAL);
    set_raster_deferred(&mut world, true);
    assert!(has_ready_deferred_requests(&world));
    world.resources.insert(MemoryBudget {
        available_bytes: Some(LOW_MEMORY_BYTES),
    });
    assert_eq!(request_budget(&world), MAX_TILES_IN_FLIGHT);
}

#[test]
fn terrain_and_vectors_both_make_progress_under_low_memory() {
    let mut world = World::default();
    world.resources.insert(MemoryBudget {
        available_bytes: Some(LOW_MEMORY_BYTES - 1),
    });
    let vectors = vector_request_budget(&world, true);
    assert!(vectors > 0);
    assert!(vectors < request_budget(&world));
    let attempts: Vec<_> = (0..vectors as i32)
        .map(|x| request(&mut world, coords(x, 0, 6), RequestKind::Vector))
        .collect();
    let terrain = request_budget(&world);
    assert!(terrain > 0);
    for x in 0..terrain as i32 {
        request(&mut world, coords(x, 1, 6), RequestKind::Dem);
    }
    assert_eq!(vector_request_budget(&world, true), 0);
    complete(
        &mut world,
        coords(0, 0, 6),
        RequestKind::Vector,
        attempts[0],
    );
    assert_eq!(vector_request_budget(&world, true), 1);
    world.resources.insert(MemoryBudget {
        available_bytes: Some(CRITICAL_MEMORY_BYTES - 1),
    });
    assert_eq!(vector_request_budget(&world, true), 0);
}

#[test]
fn dem_budget_leaves_headroom_for_raster_requests() {
    let world = World::default();
    assert_eq!(dem_request_budget(&world, false), MAX_TILES_IN_FLIGHT);
    assert_eq!(
        dem_request_budget(&world, true),
        MAX_TILES_IN_FLIGHT - (MAX_TILES_IN_FLIGHT / 3).min(8)
    );
}

#[test]
fn vector_budget_reserves_headroom_when_raster_or_dem_is_present() {
    let world = World::default();
    assert_eq!(vector_request_budget(&world, false), MAX_TILES_IN_FLIGHT);
    let shared = vector_request_budget(&world, true);
    assert!(shared > 0 && shared < MAX_TILES_IN_FLIGHT);
}

#[test]
fn deferred_raster_receives_freed_slot_when_vector_and_dem_hold_in_flight() {
    let mut world = World::default();
    let vec_attempts: Vec<_> = (0..10)
        .map(|x| request(&mut world, coords(x, 0, 10), RequestKind::Vector))
        .collect();
    for x in 0..6 {
        request(&mut world, coords(x, 1, 10), RequestKind::Dem);
    }
    assert_eq!(request_budget(&world), 0);
    set_raster_deferred(&mut world, true);

    complete(
        &mut world,
        coords(0, 0, 10),
        RequestKind::Vector,
        vec_attempts[0],
    );
    assert_eq!(request_budget(&world), 1);
    assert_eq!(vector_request_budget(&world, true), 0);
    assert_eq!(dem_request_budget(&world, true), 0);
}

#[test]
fn critical_memory_does_not_starve_deferred_raster() {
    let mut world = World::default();
    world.resources.insert(MemoryBudget {
        available_bytes: Some(CRITICAL_MEMORY_BYTES - 1),
    });
    let vec_attempts = [
        request(&mut world, coords(0, 0, 10), RequestKind::Vector),
        request(&mut world, coords(1, 0, 10), RequestKind::Vector),
    ];
    request(&mut world, coords(0, 1, 10), RequestKind::Dem);
    request(&mut world, coords(1, 1, 10), RequestKind::Dem);
    set_raster_deferred(&mut world, true);

    complete(
        &mut world,
        coords(0, 0, 10),
        RequestKind::Vector,
        vec_attempts[0],
    );
    assert_eq!(request_budget(&world), 1);
    assert_eq!(vector_request_budget(&world, true), 0);
    assert_eq!(dem_request_budget(&world, true), 0);
}
