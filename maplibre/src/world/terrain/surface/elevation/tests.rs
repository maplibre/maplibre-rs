#![allow(clippy::expect_used, clippy::panic)]

use image::{Rgba, RgbaImage};

use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::source_type::{RasterSource, SourceType},
    style::source::TileAddressingScheme,
    tcs::tiles::Tiles,
    terrain::{
        dem::DemTile, source::DemSource, DemDetail, DemTileComponent, LoadedDem,
        TerrainCoverageIndex,
    },
};

const TERRARIUM: [f64; 4] = [256.0, 1.0, 1.0 / 256.0, 32768.0];

fn source(exaggeration: f32) -> DemSource {
    DemSource {
        name: "dem".to_string(),
        source: SourceType::Raster(RasterSource::from_template(
            "https://dem.example/{z}/{x}/{y}.png",
            TileAddressingScheme::XYZ,
        )),
        tile_size: 256,
        unpack: TERRARIUM,
        minzoom: 0,
        maxzoom: 12,
        exaggeration,
    }
}

fn flat_tile(elevation: f64) -> DemTile {
    let value = elevation + 32768.0;
    let red = (value / 256.0).floor();
    let green = value - red * 256.0;
    let mut image = RgbaImage::new(4, 4);
    for pixel in image.pixels_mut() {
        *pixel = Rgba([red as u8, green as u8, 0, 255]);
    }
    DemTile::from_image(&image, TERRARIUM).expect("tile decodes")
}

#[test]
fn samples_the_dem_tile_under_the_position_with_exaggeration() {
    let mut tiles = Tiles::default();
    // A zoom 5 tile samples DEM tiles at zoom 4; place the position inside tile (3, 2) at z4.
    let dem_coords = WorldTileCoords {
        x: 3,
        y: 2,
        z: ZoomLevel::new(4),
    };
    tiles
        .spawn_mut(dem_coords)
        .expect("valid coords")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(1500.0))));
    // Nothing rendered: the loaded DEM answers for ground outside the view too.
    let index = TerrainCoverageIndex::build([], &tiles, &source(2.0));

    let elevation = index.loaded_ground_cached(&tiles, 3.5 / 16.0, 2.25 / 16.0, DemDetail::Tile(5));

    assert!((elevation.expect("covered") - 3000.0).abs() < 1e-6);
}

#[test]
fn falls_back_to_a_loaded_ancestor_and_reports_no_coverage() {
    let mut tiles = Tiles::default();
    let ancestor = WorldTileCoords {
        x: 0,
        y: 0,
        z: ZoomLevel::new(2),
    };
    tiles
        .spawn_mut(ancestor)
        .expect("valid coords")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(-100.0))));
    let index = TerrainCoverageIndex::build([], &tiles, &source(1.0));
    for detail in [DemDetail::Tile(5), DemDetail::Finest] {
        let covered = index.loaded_ground_cached(&tiles, 0.01, 0.01, detail);
        assert!((covered.expect("ancestor covers") + 100.0).abs() < 1e-6);
        assert!(index
            .loaded_ground_cached(&tiles, 0.6, 0.6, detail)
            .is_none());
    }
}

#[test]
fn only_pure_vertical_perspective_orbits_the_center_elevation() {
    let style = |projection: &str, terrain: bool| -> crate::style::Style {
        let terrain = if terrain {
            r#","terrain":{"source":"dem"}"#
        } else {
            ""
        };
        serde_json::from_str(&format!(
            r#"{{"version":8,"sources":{{"dem":{{"type":"raster-dem","tiles":["https://dem.example/{{z}}/{{x}}/{{y}}.png"]}}}},"layers":[]{terrain}{projection}}}"#
        ))
        .expect("style")
    };
    let vertical = r#","projection":{"type":"vertical-perspective"}"#;
    assert!(super::globe_orbits_center(&style(vertical, true)));
    // Without terrain the center rests at its altitude, which the globe camera orbits too.
    assert!(super::globe_orbits_center(&style(vertical, false)));
    for other in [
        r#","projection":{"type":"globe"}"#,
        r#","projection":{"type":"mercator"}"#,
        r#","projection":{"type":["interpolate",["linear"],["zoom"],10,"vertical-perspective",12,"mercator"]}"#,
        "",
    ] {
        assert!(
            !super::globe_orbits_center(&style(other, true)),
            "{other} keeps the sea-level orbit"
        );
    }
}

#[test]
fn polar_pole_elevations_configure_north_and_south_cap_ground_datums() {
    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        projection::ProjectionType,
        render::view_state::{CameraOptions, NavigationMode, ViewState},
        tcs::world::World,
        terrain::PolarPoleElevations,
        window::PhysicalSize,
    };

    let mut world = World::default();
    assert_eq!(
        super::ground_under(
            &world,
            LatLon::new(90.0, 0.0),
            8.0,
            crate::projection::body::Body::EARTH
        ),
        Some(0.0)
    );
    assert_eq!(
        super::ground_under(
            &world,
            LatLon::new(-90.0, 0.0),
            8.0,
            crate::projection::body::Body::EARTH
        ),
        Some(0.0)
    );

    let poles = PolarPoleElevations {
        north_meters: -15.0,
        south_meters: 2_835.0,
    };
    world.resources.insert(poles);
    world
        .resources
        .insert(TerrainCoverageIndex::build([], &world.tiles, &source(1.5)).with_poles(poles));

    let north_ground = super::ground_under(
        &world,
        LatLon::new(89.9, 45.0),
        10.0,
        crate::projection::body::Body::EARTH,
    )
    .expect("north cap ground");
    let south_ground = super::ground_under(
        &world,
        LatLon::new(-90.0, -19.7),
        10.0,
        crate::projection::body::Body::EARTH,
    )
    .expect("south cap ground");
    // At the pole the cap meets the datum; 0.1° off it, its chords sag under a metre.
    assert!((north_ground - (-22.5)).abs() < 1.0);
    assert!((south_ground - 4_252.5).abs() < 1e-6);

    let mut view_state = ViewState::new(
        PhysicalSize::new(512, 512).expect("viewport"),
        WorldCoords::at_ground(256.0, 256.0),
        Zoom::new(10.0),
        cgmath::Deg(0.0),
        cgmath::Deg(36.87),
    );
    view_state
        .set_navigation_mode(
            NavigationMode::FreeGlobe,
            &ProjectionType::VerticalPerspective,
        )
        .expect("free-globe navigation");
    view_state
        .jump_to(CameraOptions {
            center: Some(LatLon::new(-89.95, -19.7)),
            zoom: Some(10.0),
            ..Default::default()
        })
        .expect("free-globe polar pose");
    let center = super::center_ground(&view_state, &world).expect("south pole center ground");
    assert!((center - 4_252.5).abs() < 1.0);
}

#[test]
fn coarse_to_fine_dem_refinement_damps_center_drop_without_camera_motion() {
    use std::time::Duration;

    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        render::view_state::ViewState,
        tcs::world::World,
        window::PhysicalSize,
    };

    let zoom = Zoom::new(12.7);
    let pos = WorldCoords::from_lat_lon(LatLon::new(47.269, 11.392), zoom);
    let view_tile = pos.into_world_tile(ZoomLevel::new(12), zoom);
    let fine = crate::terrain::dem::dem_tile_coords(view_tile, 0, 12).expect("fine dem");
    let coarse = fine
        .get_parent()
        .and_then(|p| p.get_parent())
        .expect("coarse dem");
    let mut view = ViewState::new(
        PhysicalSize::new(1280, 800).expect("viewport"),
        pos,
        zoom,
        cgmath::Deg(66.0),
        cgmath::Deg(36.87),
    );
    view.set_center_over_terrain(true);

    let mut world = World::default();
    world
        .tiles
        .spawn_mut(coarse)
        .expect("coarse")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(1600.0))));
    world
        .resources
        .insert(TerrainCoverageIndex::build([], &world.tiles, &source(1.0)));

    super::ground_center_smoothed(&mut view, &mut world, Some(Duration::from_millis(16)));
    assert!((view.center_elevation() - 1600.0).abs() < 1e-6);

    // Finer valley DEM arrives at 575 m while the user has not panned or zoomed.
    world
        .tiles
        .spawn_mut(fine)
        .expect("fine")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(575.0))));
    world
        .resources
        .insert(TerrainCoverageIndex::build([], &world.tiles, &source(1.0)));

    super::ground_center_smoothed(&mut view, &mut world, Some(Duration::from_millis(32)));
    let after_one_frame = view.center_elevation();
    assert!(
        after_one_frame < 1550.0 && after_one_frame > 900.0,
        "first refined frame damps smoothly instead of snapping 1025 m: {after_one_frame}"
    );

    // Subsequent frames converge cleanly to the exact 575 m valley floor.
    for step in 3..=40 {
        super::ground_center_smoothed(
            &mut view,
            &mut world,
            Some(Duration::from_millis(step * 16)),
        );
    }
    assert!((view.center_elevation() - 575.0).abs() < 1e-6);
}

#[test]
fn eye_dem_arriving_before_center_dem_does_not_zoom_camera_into_space() {
    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        render::view_state::ViewState,
        style::{terrain::TerrainSpecification, Style},
        tcs::world::World,
        window::PhysicalSize,
    };

    let zoom = Zoom::new(15.0);
    let pos = WorldCoords::from_lat_lon(LatLon::new(0.010986328, 0.010986328125), zoom);
    let mut view = ViewState::new(
        PhysicalSize::new(512, 512).expect("viewport"),
        pos,
        zoom,
        cgmath::Deg(60.0),
        cgmath::Deg(36.87),
    );
    view.camera_mut().set_bearing(cgmath::Deg(25.0));
    view.set_center_over_terrain(true);

    let style = Style::from_document(crate::style::StyleDocument {
        terrain: Some(TerrainSpecification {
            source: "dem".into(),
            exaggeration: 1.0,
        }),
        ..Default::default()
    });

    // Only the western eye DEM tile (2047, 2047, z12) at 1,050 m has arrived; center tile (2048, 2047)
    // has not arrived yet.
    let mut world = World::default();
    let eye_tile = WorldTileCoords {
        x: 2047,
        y: 2047,
        z: ZoomLevel::new(12),
    };
    world
        .tiles
        .spawn_mut(eye_tile)
        .expect("eye dem")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(1050.0))));
    world
        .resources
        .insert(TerrainCoverageIndex::build([], &world.tiles, &source(1.0)));

    crate::terrain::interaction::ground_and_clear_terrain(&style, &mut view, &world);
    assert!(
        (view.zoom().value() - 15.0).abs() < 1e-9,
        "camera zoom must not lift prematurely while center DEM is unloaded: {}",
        view.zoom().value()
    );
}

#[test]
fn falls_back_to_finer_loaded_dem_when_coarser_center_tile_is_absent() {
    use crate::tcs::world::World;
    let mut world = World::default();
    let fine_dem = WorldTileCoords {
        x: 8,
        y: 0,
        z: ZoomLevel::new(4),
    };
    world
        .tiles
        .spawn_mut(fine_dem)
        .expect("fine dem")
        .insert(DemTileComponent::Loaded(LoadedDem::new(flat_tile(500.0))));
    world
        .resources
        .insert(TerrainCoverageIndex::build([], &world.tiles, &source(1.0)));

    let (elev, dem_zoom) =
        super::ground_at_mercator_with_dem_zoom(&world, (8.5) / 16.0, (0.5) / 16.0, 3.93)
            .expect("finer DEM covers center");
    assert!((elev - 500.0).abs() < 1e-6);
    assert_eq!(dem_zoom, Some(4));
}
