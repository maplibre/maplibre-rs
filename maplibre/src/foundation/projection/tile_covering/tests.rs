#![allow(clippy::expect_used, clippy::panic)]
use std::convert::Infallible;

use super::*;

fn full(target: u8) -> Result<Option<Refinement>, Infallible> {
    Ok(Some(Refinement {
        target: ZoomLevel::new(target),
        fully_visible: true,
    }))
}

#[test]
fn deep_visible_world_has_bounded_work_and_complete_coverage() {
    let mut visits = 0;
    let limit = 512;
    let tiles = bounded(limit, 0, LatLon::new(40.7, -74.0), |_, _| {
        visits += 1;
        full(31)
    })
    .expect("infallible inspection");
    assert!(visits <= 1 + limit * 4 * 32, "{visits} inspections");
    assert!(tiles.len() <= limit);
    assert_eq!(
        tiles
            .iter()
            .map(|tile| 4_f64.powi(-i32::from(u8::from(tile.z))))
            .sum::<f64>(),
        1.0
    );
    for (index, tile) in tiles.iter().enumerate() {
        assert!(!tiles[index + 1..]
            .iter()
            .any(|other| covers(*tile, *other) || covers(*other, *tile)));
    }
    let coarse = tiles
        .iter()
        .map(|t| u8::from(t.z))
        .min()
        .expect("visible world");
    let fine = tiles
        .iter()
        .map(|t| u8::from(t.z))
        .max()
        .expect("visible world");
    assert!(
        fine <= coarse + 1,
        "uniform detail demand has balanced refinement"
    );
}

#[test]
fn higher_detail_demand_refines_the_nearby_quadrant_first() {
    let tiles = bounded(16, 0, LatLon::new(40.7, -74.0), |tile, _| {
        let nearby = covers(WorldTileCoords::from((0, 0, ZoomLevel::new(1))), tile);
        full(if tile.z.is_root() || nearby { 10 } else { 1 })
    })
    .expect("infallible inspection");
    assert!(tiles.iter().any(|tile| u8::from(tile.z) > 2));
    assert_eq!(tiles.iter().filter(|tile| u8::from(tile.z) == 1).count(), 3);
    assert!(tiles.len() <= 16);
}

#[test]
fn culled_children_allow_deep_refinement_without_expanding_the_frontier() {
    let mut visits = 0;
    let tiles = bounded(1, 0, LatLon::new(0.0, 0.0), |tile, _| {
        visits += 1;
        if tile.x == 0 && tile.y == 0 {
            full(31)
        } else {
            Ok(None)
        }
    })
    .expect("infallible inspection");
    assert_eq!(tiles, [WorldTileCoords::from((0, 0, ZoomLevel::new(31)))]);
    assert_eq!(visits, 1 + 4 * 31);
}

#[test]
fn unserved_parent_still_counts_towards_the_work_budget() {
    let mut visits = 0;
    let tiles = bounded(8, 31, LatLon::new(0.0, 0.0), |_, _| {
        visits += 1;
        full(31)
    })
    .expect("infallible inspection");
    assert!(tiles.is_empty());
    assert!(visits <= 1 + 8 * 4 * 32);
}

#[test]
fn empty_budget_does_not_traverse_and_inspection_errors_propagate() {
    let tiles = bounded(0, 0, LatLon::new(0.0, 0.0), |_, _| -> Result<_, &str> {
        Err("unused")
    });
    assert!(tiles.expect("no traversal").is_empty());
    let error = bounded(512, 0, LatLon::new(0.0, 0.0), |_, _| -> Result<_, &str> {
        Err("invalid bounds")
    });
    assert_eq!(error.err(), Some("invalid bounds"));
}

#[test]
fn bounded_spherical_splits_distant_tiles_to_min_zoom_before_exhausting_budget() {
    let min_zoom = 5_u8;
    let region_z2 = WorldTileCoords::from((0, 1, ZoomLevel::new(2)));
    let near_z5 = WorldTileCoords::from((5, 12, ZoomLevel::new(5)));
    let tiles = bounded(96, min_zoom, LatLon::new(38.33, -119.63), |tile, _| {
        let overlaps_region = covers(tile, region_z2) || covers(region_z2, tile);
        if !overlaps_region {
            return Ok(None);
        }
        let target = if covers(tile, near_z5) || covers(near_z5, tile) {
            12
        } else {
            7
        };
        full(target)
    })
    .expect("infallible inspection");

    assert!(tiles.len() <= 96);
    assert!(
        tiles.iter().all(|tile| u8::from(tile.z) >= min_zoom),
        "all retained tiles must meet min_zoom"
    );
    // Region z2 splits into 4^(5-2) = 64 tiles at z=5; every z=5 quadrant of region_z2 must be covered.
    for dx in 0..8 {
        for dy in 0..8 {
            let expected = WorldTileCoords::from((dx, 8 + dy, ZoomLevel::new(5)));
            assert!(
                tiles
                    .iter()
                    .any(|t| covers(expected, *t) || covers(*t, expected)),
                "distant z=5 tile {expected} inside visible region was dropped by min_zoom filter"
            );
        }
    }
}
