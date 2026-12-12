//! A free-globe camera tilted over mountains keeps raster tiles at screen resolution.

use super::*;

#[test]
fn free_globe_tilted_mountain_raster_preserves_screen_resolution_lod() {
    use cgmath::Deg;

    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        render::{
            eye_covering::raster_source_regions,
            view_state::{CameraOptions, NavigationMode},
        },
        window::PhysicalSize,
    };
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "projection": {"type": "vertical-perspective"},
            "terrain": {"source": "dem", "exaggeration": 1},
            "sources": {
                "dem": {"type": "raster-dem", "tiles": ["dem/{z}/{x}/{y}.png"], "tileSize": 512},
                "vfr_sectional": {"type": "raster", "tiles": ["sec/{z}/{x}/{y}.png"], "tileSize": 256, "minzoom": 5, "maxzoom": 12}
            },
            "layers": [{"id": "vfr-sectional-drape", "type": "raster", "source": "vfr_sectional"}]
        }"#,
    )
    .expect("style");
    let zoom = Zoom::new(11.0);
    let mut view = ViewState::new(
        PhysicalSize::new(1024, 705).expect("viewport"),
        WorldCoords::from_lat_lon(LatLon::new(39.18032, -120.26961), zoom),
        zoom,
        Deg(3.24),
        Deg(36.87),
    );
    view.set_max_pitch(Deg(85.0));
    view.set_navigation_mode(
        NavigationMode::FreeGlobe,
        &ProjectionType::VerticalPerspective,
    )
    .expect("FreeGlobe");
    view.set_center_elevation(2_500.0);
    view.jump_to(CameraOptions {
        pitch: Some(Deg(82.0)),
        ..Default::default()
    })
    .expect("tilt");

    let world = World::default();
    let regions = raster_source_regions(&style, &view, &world, ViewStatePadding::Tight)
        .expect("raster regions");
    let tiles = &regions.first().expect("sectional region").1;
    let max_selected_z = tiles.iter().map(|c| u8::from(c.z)).max().unwrap_or(0);
    assert!(
        max_selected_z >= 11,
        "tilted 82° FreeGlobe sectional must retain z>=11 resolution at zoom=11, got tiles={tiles:?}"
    );
    assert!(
        tiles.len() <= 128,
        "raster region stayed bounded: {} tiles",
        tiles.len()
    );
}
