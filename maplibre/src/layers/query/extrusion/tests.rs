use cgmath::Deg;

use super::*;
use crate::{
    coords::{WorldCoords, Zoom},
    window::PhysicalSize,
};

const ZOOM: f64 = 15.0;

fn centre() -> f64 {
    256.0 * 2.0_f64.powf(ZOOM)
}

fn view(pitch: f64) -> ViewState {
    ViewState::new(
        PhysicalSize::new(800, 600).unwrap(),
        WorldCoords::at_ground(centre(), centre()),
        Zoom::new(ZOOM),
        Deg(pitch),
        Deg(36.87),
    )
}

/// A closed square ring `half` world pixels either side of `(x, y)`.
fn square(x: f64, y: f64, half: f64) -> Vec<[f64; 2]> {
    vec![
        [x - half, y - half],
        [x + half, y - half],
        [x + half, y + half],
        [x - half, y + half],
        [x - half, y - half],
    ]
}

fn block(half: f64) -> Vec<Vec<[f64; 2]>> {
    vec![square(centre(), centre(), half)]
}

#[test]
fn a_point_on_the_roof_meets_it_and_one_beside_it_misses() {
    let view = view(0.0);
    let on = ScreenQuery::Point([400.0, 300.0]);
    let beside = ScreenQuery::Point([700.0, 300.0]);

    assert!(intersection_depth(&view, &block(50.0), (0.0, 20.0), on).is_some());
    assert_eq!(
        intersection_depth(&view, &block(50.0), (0.0, 20.0), beside),
        None
    );
}

#[test]
fn a_taller_roof_is_nearer() {
    let view = view(0.0);
    let query = ScreenQuery::Point([400.0, 300.0]);

    let low = intersection_depth(&view, &block(50.0), (0.0, 10.0), query).unwrap();
    let high = intersection_depth(&view, &block(50.0), (0.0, 200.0), query).unwrap();

    assert!(high < low, "{high} should be nearer than {low}");
}

#[test]
fn a_pitched_extrusion_is_met_where_it_stands_up_above_its_footprint() {
    let view = view(60.0);
    let rings = block(50.0);
    let far_edge = |metres| project(&view, [centre(), centre() - 50.0], metres).unwrap();
    let (ground, roof) = (far_edge(0.0), far_edge(300.0));
    assert!(roof.y < ground.y, "the roof stands up the screen");
    let above_footprint = ScreenQuery::Point([ground.x, (ground.y + roof.y) / 2.0]);

    assert!(intersection_depth(&view, &rings, (0.0, 300.0), above_footprint).is_some());
    assert_eq!(
        intersection_depth(&view, &rings, (0.0, 0.0), above_footprint),
        None
    );
}

#[test]
fn a_box_takes_the_nearest_corner_of_what_it_covers() {
    let view = view(0.0);
    let rings = block(50.0);
    let corner = project(&view, [centre() - 50.0, centre() - 50.0], 20.0).unwrap();
    let all = ScreenQuery::Box([0.0, 0.0, 800.0, 600.0]);

    let depth = intersection_depth(&view, &rings, (0.0, 20.0), all).unwrap();

    assert!(
        (depth - corner.depth).abs() < 1e-9,
        "{depth} vs {}",
        corner.depth
    );
}

#[test]
fn a_point_in_a_hole_misses_the_roof() {
    let view = view(0.0);
    let rings = vec![
        square(centre(), centre(), 100.0),
        square(centre(), centre(), 40.0),
    ];
    let in_hole = ScreenQuery::Point([400.0, 300.0]);
    let on_roof = project(&view, [centre() + 70.0, centre()], 20.0).unwrap();

    assert_eq!(
        intersection_depth(&view, &rings, (0.0, 20.0), in_hole),
        None
    );
    assert!(intersection_depth(
        &view,
        &rings,
        (0.0, 20.0),
        ScreenQuery::Point([on_roof.x, on_roof.y])
    )
    .is_some());
}

#[test]
fn face_depth_remains_finite_with_leading_collinear_edge() {
    let collinear_first = [
        Projected {
            x: 100.0,
            y: 100.0,
            depth: 0.4,
        },
        Projected {
            x: 200.0,
            y: 100.0,
            depth: 0.4,
        },
        Projected {
            x: 300.0,
            y: 100.0,
            depth: 0.4,
        },
        Projected {
            x: 200.0,
            y: 200.0,
            depth: 0.6,
        },
    ];
    let depth = face_depth(ScreenQuery::Point([200.0, 150.0]), &collinear_first);
    assert!(depth.is_finite());
    assert!((depth - 0.5).abs() < 1e-9, "got {depth}");

    let degenerate = [
        Projected {
            x: 10.0,
            y: 10.0,
            depth: 0.3,
        },
        Projected {
            x: 20.0,
            y: 20.0,
            depth: 0.5,
        },
        Projected {
            x: 30.0,
            y: 30.0,
            depth: 0.7,
        },
    ];
    let fallback = face_depth(ScreenQuery::Point([15.0, 15.0]), &degenerate);
    assert!(fallback.is_finite());
    assert!((fallback - 0.3).abs() < 1e-9);
}

#[test]
fn box_query_clips_face_to_query_bounds_before_taking_min_depth() {
    let face = [
        Projected {
            x: 0.0,
            y: 0.0,
            depth: 0.1,
        },
        Projected {
            x: 100.0,
            y: 0.0,
            depth: 0.9,
        },
        Projected {
            x: 100.0,
            y: 100.0,
            depth: 0.9,
        },
        Projected {
            x: 0.0,
            y: 100.0,
            depth: 0.1,
        },
    ];
    let right_half_box = ScreenQuery::Box([50.0, 0.0, 100.0, 100.0]);
    let clipped_depth = visible_face_depth(right_half_box, &face, None, None).unwrap();
    // Inside x in [50, 100], depth linearly interpolates from 0.5 at x=50 to 0.9 at x=100.
    assert!((clipped_depth - 0.5).abs() < 1e-9, "got {clipped_depth}");

    // Ensure clip_face_to_box handles a box whose rectangle spans strictly outside any vertex.
    let mid_strip = clip_face_to_box(&face, [25.0, 25.0, 75.0, 75.0]);
    assert_eq!(mid_strip.len(), 4);
}

#[test]
fn wall_front_corner_beats_taller_background_roof_in_overlapping_box() {
    let view = view(60.0);
    let front_wall = block(60.0);
    let wall_front_pt = project(&view, [centre(), centre() + 60.0], 40.0).unwrap();
    let roof_only_query = ScreenQuery::Point([wall_front_pt.x, wall_front_pt.y]);
    let wall_depth = intersection_depth(&view, &front_wall, (0.0, 40.0), roof_only_query).unwrap();

    // A short pad pushed further back should have strictly larger clip depth than the near wall.
    let far_pad = vec![square(centre(), centre() - 180.0, 40.0)];
    let far_pt = project(&view, [centre(), centre() - 180.0], 80.0).unwrap();
    let box_query = ScreenQuery::Box([
        wall_front_pt.x.min(far_pt.x) - 5.0,
        wall_front_pt.y.min(far_pt.y) - 5.0,
        wall_front_pt.x.max(far_pt.x) + 5.0,
        wall_front_pt.y.max(far_pt.y) + 5.0,
    ]);
    let far_depth = intersection_depth(&view, &far_pad, (0.0, 80.0), box_query).unwrap();
    assert!(
        wall_depth < far_depth,
        "front wall {wall_depth} must beat far block {far_depth}"
    );
}
