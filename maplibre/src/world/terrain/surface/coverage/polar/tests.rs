use crate::{
    coords::LatLon,
    projection::body::Body,
    terrain::{sightline::synthetic::Ground, DemDetail, PolarPoleElevations},
};

/// The South Pole station's ground, and the height the cap's edge row stands at.
const POLE: f32 = 2835.0;
const EDGE: f64 = 300.0;

/// Ground drawn level at `EDGE` along the south edge row around 20° E, with the south pole
/// datum at `POLE`.
fn south_ground() -> Ground {
    let ground = Ground::around(LatLon::new(-85.03, 20.0), |_| EDGE);
    let index = ground.index.with_poles(PolarPoleElevations {
        north_meters: 0.0,
        south_meters: POLE,
    });
    Ground { index, ..ground }
}

#[test]
fn the_cap_runs_from_the_edge_row_to_the_pole_datum() {
    let ground = south_ground();
    let at = |latitude: f64| {
        ground
            .index
            .polar_ground_cached(
                &ground.tiles,
                LatLon::new(latitude, 20.0),
                (DemDetail::Finest, Body::EARTH),
            )
            .expect("the edge row is loaded")
    };
    assert!((at(-85.0512) - EDGE).abs() < 1.0, "{}", at(-85.0512));
    assert!((at(-90.0) - f64::from(POLE)).abs() < 1e-6);
    // Past the ramp the cap is level at the datum, but for its chords between rings sagging
    // below the sphere: tens of metres in the wide outer rings, under a metre near the pole.
    for latitude in [-87.0, -88.0, -89.0, -89.9] {
        let sag = f64::from(POLE) - at(latitude);
        assert!(
            (0.0..30.0).contains(&sag),
            "{latitude}: {sag} m below the datum"
        );
    }
    assert!(f64::from(POLE) - at(-89.9) < 1.0);
    for step in 0..40 {
        let height = at(-85.06 - f64::from(step) * 0.05);
        assert!(
            (EDGE - 30.0..=f64::from(POLE)).contains(&height),
            "the ramp stays between the edge row and the datum: {height}"
        );
    }
}

#[test]
fn the_ramp_waits_for_the_edge_row_and_the_level_cap_does_not() {
    let ground = south_ground();
    let unloaded = LatLon::new(-85.5, -160.0);
    assert_eq!(
        ground
            .index
            .polar_ground_cached(&ground.tiles, unloaded, (DemDetail::Finest, Body::EARTH)),
        None
    );
    let level = ground
        .index
        .polar_ground_cached(
            &ground.tiles,
            LatLon::new(-89.9, -160.0),
            (DemDetail::Finest, Body::EARTH),
        )
        .expect("the level cap needs no edge row");
    assert!((level - f64::from(POLE)).abs() < 1.0);
    assert_eq!(
        ground.index.polar_ground_cached(
            &ground.tiles,
            LatLon::new(-80.0, 20.0),
            (DemDetail::Finest, Body::EARTH)
        ),
        None,
        "inside the Mercator world the cap says nothing"
    );
}

#[test]
fn the_query_matches_the_drawn_cap() {
    let ground = south_ground();
    let terrain = ground.terrain();
    let mut worst = (0.0_f64, LatLon::new(0.0, 0.0));
    for step in 0..60 {
        let location = LatLon::new(
            -85.06 - f64::from(step) * 0.08,
            20.0 + f64::from(step) * 0.003,
        );
        let query = ground
            .index
            .polar_ground_cached(&ground.tiles, location, (DemDetail::Finest, Body::EARTH))
            .expect("loaded");
        let drawn = terrain
            .ground_at(location)
            .expect("drawn tile loaded")
            .expect("the cap is drawn there");
        if (query - drawn).abs() > worst.0 {
            worst = ((query - drawn).abs(), location);
        }
    }
    assert!(
        worst.0 < 1.0,
        "query and drawn cap differ by {} m at {:?}",
        worst.0,
        worst.1
    );
}

#[test]
fn the_pole_datum_is_exaggerated_as_drawn() {
    let ground = south_ground().exaggerated(1.5);
    let index = ground.index.with_poles(PolarPoleElevations {
        north_meters: 0.0,
        south_meters: POLE,
    });
    assert!((index.pole_elevation(false) - 1.5 * f64::from(POLE)).abs() < 1e-6);
}
