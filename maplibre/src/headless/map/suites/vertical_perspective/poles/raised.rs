//! A host raising a pole's height while the map runs moves the cap the frame draws and the
//! ground the map reports by the same amount.

use super::*;
use crate::terrain::PolarPoleElevations;

/// The ground under the frame's center pixel: the elevations the frame may have drawn, found
/// along the pixel's ray at the depths a few units of the stored depth's last place either
/// side; and the elevation a pick through the coverage index finds, `NaN` for none. Read back
/// this far out, tiles and cap alike come out a constant hundred-odd metres above their
/// picks, so frames are compared by how far their ground moved, not where it stands.
fn center_elevations(level: &LevelMap, depth: &[f32]) -> (std::ops::RangeInclusive<f64>, f64) {
    let camera = globe_camera_for_view(level.map.view_state()).expect("camera");
    let (near, far) = camera.depth_range();
    let world = level.map.world();
    let Some(index) = world.resources.get::<TerrainCoverageIndex>() else {
        return (f64::NAN..=f64::NAN, f64::NAN);
    };
    let terrain = DrawnTerrain {
        index,
        tiles: &world.tiles,
        body: camera.body(),
    };
    let (x, y) = (WIDTH / 2, HEIGHT / 2);
    let pixel = Point2::new(f64::from(x) + 0.5, f64::from(y) + 0.5);
    let picked = match pick_globe_terrain(&camera, terrain, pixel) {
        TerrainPick::Ground(hit) | TerrainPick::PolarCap(hit) => hit.elevation,
        TerrainPick::Sky | TerrainPick::Unknown => f64::NAN,
    };
    let distance_of = |stored: f32| near * far / (f64::from(stored) * (far - near) + near);
    let distance_at = |elevation: f64| {
        camera
            .screen_point_to_location_at(pixel, elevation)
            .map_or(f64::NAN, |location| {
                let point = crate::projection::globe::lat_lon_to_unit_sphere(location)
                    * camera.body().unit_radius_at(elevation);
                let view = camera.view() * point.extend(1.0);
                -view.z / view.w
            })
    };
    // Higher ground meets the ray nearer the eye.
    let elevation_of = |distance: f64| {
        let (mut low, mut high) = (-1000.0, 6000.0);
        for _ in 0..60 {
            let middle = 0.5 * (low + high);
            if distance_at(middle) > distance {
                low = middle;
            } else {
                high = middle;
            }
        }
        0.5 * (low + high)
    };
    let stored = depth[(y * WIDTH + x) as usize];
    let ulps = 4;
    let (a, b) = (
        elevation_of(distance_of(f32::from_bits(stored.to_bits() - ulps))),
        elevation_of(distance_of(f32::from_bits(stored.to_bits() + ulps))),
    );
    (a.min(b)..=a.max(b), picked)
}

/// Drags the free camera north from 84° until its center passes `latitude`.
fn drag_north_past(level: &mut LevelMap, latitude: f64) {
    let state = &mut level.map.map_context.view_state;
    let start = WorldCoords::from_lat_lon(LatLon::new(84.0, 10.0), state.zoom());
    state.camera_mut().move_to(Point2::new(start.x, start.y));
    state.camera_mut().set_bearing(cgmath::Deg(0.0));
    level
        .map
        .set_navigation_mode(NavigationMode::FreeGlobe)
        .expect("free navigation");
    let center = Point2::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    let mut reached = f64::NAN;
    for _ in 0..400 {
        let state = &mut level.map.map_context.view_state;
        assert!(state.drag_free_globe(center - cgmath::Vector2::new(0.0, 40.0), center));
        level.map.run_frame().expect("frame");
        reached = center_ground(level).0.latitude;
        if reached > latitude {
            return;
        }
    }
    assert!(reached > latitude, "the drag stopped at {reached}");
}

/// The view's center and the ground the map reports there, `NaN` while unknown.
fn center_ground(level: &LevelMap) -> (LatLon, f64) {
    let center = level
        .map
        .view_state()
        .pose_view()
        .map_or(LatLon::new(f64::NAN, f64::NAN), |pose| pose.center);
    let ground = level.map.context().loaded_ground_cached(center);
    (center, ground.unwrap_or(f64::NAN))
}

#[test]
fn a_pole_height_set_at_runtime_raises_the_drawn_cap_and_the_ground_queries_together() {
    crate::headless::map::test_async::run_async(async {
        let mut level = LevelMap::new(Scene {
            meters: 500.0,
            relief: 0.0,
            exaggeration: 1.0,
            pitch: 50.0,
            zoom: 4.0,
        })
        .await;
        // Past 86.8° the cap stands wholly on the pole's height, the edge ramp behind it.
        drag_north_past(&mut level, 88.0);
        let low = level.settle(Some(center_ground(&level).1)).await;
        let (low_drawn, low_picked) = center_elevations(&level, &low);
        assert!(low_picked.abs() < 30.0, "the cap picks {low_picked} m");
        // The depth buffer resolves the cap finely enough to tell the raised one apart.
        assert!(
            low_drawn.end() - low_drawn.start() < 1000.0,
            "the depth resolves only {low_drawn:?} m"
        );

        const NORTH: f64 = 3000.0;
        level.map.set_polar_pole_elevations(PolarPoleElevations {
            north_meters: NORTH as f32,
            south_meters: 0.0,
        });
        // The coverage index takes the new heights when the next frame rebuilds it.
        level.map.run_frame().expect("frame");
        let high = level.settle(Some(center_ground(&level).1)).await;
        let pole = level
            .map
            .context()
            .loaded_ground_cached(LatLon::new(89.9, 0.0));
        let (high_drawn, high_picked) = center_elevations(&level, &high);
        for (what, ground) in [("pole", pole.unwrap_or(f64::NAN)), ("center", high_picked)] {
            assert!(
                (NORTH - 30.0..=NORTH).contains(&ground),
                "the raised cap's {what} stands at {ground} m"
            );
        }
        let picked_rise = high_picked - low_picked;
        let drawn_rise =
            (high_drawn.start() - low_drawn.end())..=(high_drawn.end() - low_drawn.start());
        assert!(
            (drawn_rise.start() - 10.0..=drawn_rise.end() + 10.0).contains(&picked_rise),
            "the drawn cap rose {drawn_rise:?} m, the picked one {picked_rise} m"
        );
        check_frame(&level, &high, "the raised cap");
    })
}
