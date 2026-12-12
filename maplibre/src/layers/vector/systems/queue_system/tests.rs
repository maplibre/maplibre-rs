use rustc_hash::FxHashSet;

use super::{has_active_ancestor, has_active_descendant, phase_cache::admit_overlay_line};
use crate::coords::{WorldTileCoords, ZoomLevel};

#[test]
fn ancestor_without_matching_3d_layer_never_blanks_descendant_airspace() {
    let overview = WorldTileCoords {
        x: 0,
        y: 0,
        z: ZoomLevel::new(0),
    };
    let parent_z8 = WorldTileCoords {
        x: 75,
        y: 96,
        z: ZoomLevel::new(8),
    };
    let child_z10 = WorldTileCoords {
        x: 300,
        y: 384,
        z: ZoomLevel::new(10),
    };
    let mut active = FxHashSet::default();
    // Overview 0/0/0 only holds layer 1 (e.g. coastline/ice), NOT layer 9 (3D airspace).
    active.insert((0, overview, 1));
    assert!(!has_active_ancestor(&active, 0, child_z10, 9));

    // When parent z8 actively draws the same 3D layer 9, child z10 yields to avoid double alpha.
    active.insert((0, parent_z8, 9));
    assert!(has_active_ancestor(&active, 0, child_z10, 9));
}

#[test]
fn descendant_suppresses_coarse_ancestor_only_for_matching_layer() {
    let overview = WorldTileCoords {
        x: 0,
        y: 0,
        z: ZoomLevel::new(0),
    };
    let fine_z10 = WorldTileCoords {
        x: 169,
        y: 390,
        z: ZoomLevel::new(10),
    };
    let mut active = FxHashSet::default();
    // Fine z10 for another layer (e.g. index 2) must not suppress overview for layer index 7.
    active.insert((0, fine_z10, 2));
    assert!(!has_active_descendant(&active, 0, overview, 7));

    // Once fine z10 draws for the same layer index 7, overview yields to the finer tile.
    active.insert((0, fine_z10, 7));
    assert!(has_active_descendant(&active, 0, overview, 7));

    // And the overview itself must never suppress the fine child.
    active.insert((0, overview, 7));
    assert!(!has_active_descendant(&active, 0, fine_z10, 7));
}

#[test]
fn overlay_line_keeps_distinct_within_subquadrants_of_same_coarse_tile() {
    let coarse = WorldTileCoords {
        x: 0,
        y: 0,
        z: ZoomLevel::new(0),
    };
    let quad_a = WorldTileCoords {
        x: 0,
        y: 0,
        z: ZoomLevel::new(1),
    };
    let quad_b = WorldTileCoords {
        x: 1,
        y: 0,
        z: ZoomLevel::new(1),
    };
    let mut queued = FxHashSet::default();
    assert!(admit_overlay_line(&mut queued, 0, coarse, Some(quad_a), 4));
    assert!(admit_overlay_line(&mut queued, 0, coarse, Some(quad_b), 4));
    assert!(!admit_overlay_line(&mut queued, 0, coarse, Some(quad_a), 4));
}
