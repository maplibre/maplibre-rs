#![allow(clippy::expect_used, clippy::panic)]

use cgmath::{Deg, InnerSpace, Matrix3, Point2, Quaternion};
use serde_json::json;

use super::frame_upload_sources;
use crate::{
    coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
    geojson::update::prepare_geojson_bytes_against,
    headless::{create_headless_renderer, create_headless_renderer_with_loader, map::HeadlessMap},
    io::{
        resource_loader::SharedLoader,
        source_client::{HttpClient, SourceFetchError},
        tile_backpressure::tiles_in_flight,
        tile_sources::TileKind,
    },
    map::{RenderPlugin, TerrainPlugin},
    projection::globe::lat_lon_to_unit_sphere,
    render::{
        eventually::Eventually,
        tile_view_pattern::ViewTileSources,
        view_state::{GlobePose, NavigationMode, ViewState, ViewStatePadding},
        ShaderVertex,
    },
    sdf::{covering::SymbolCovering, SdfPlugin, SymbolBufferPool},
    style::{Style, StyleImage},
    tcs::{tiles::Tiles, world::World},
    terrain::{request_system::DrapeRequests, DefaultDemTransferables},
    vector::{
        tessellation::OverAlignedVertexBuffer, AvailableVectorLayerBucket,
        DefaultVectorTransferables, VectorBufferPool, VectorLayerBucket,
        VectorLayerBucketComponent, VectorPlugin,
    },
    window::PhysicalSize,
};

#[derive(Clone, Copy)]
struct FlatDem512;

#[async_trait::async_trait]
impl HttpClient for FlatDem512 {
    async fn fetch(&self, _url: &str) -> Result<Vec<u8>, SourceFetchError> {
        let img = image::RgbaImage::from_pixel(512, 512, image::Rgba([128, 0, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .expect("png");
        Ok(png.into_inner())
    }
}

fn seed_cpu_tile(world: &mut World, coords: WorldTileCoords) {
    let bucket = AvailableVectorLayerBucket {
        coords,
        source_layer: "land".into(),
        style_layer_id: "land".into(),
        buffer: OverAlignedVertexBuffer::from_iters(
            [ShaderVertex::default(); 4],
            [0, 1, 2, 2, 1, 3],
            6,
        ),
        feature_indices: vec![4],
        feature_colors: Vec::new(),
        feature_sort_keys: Vec::new(),
    };
    world
        .tiles
        .spawn_mut(coords)
        .expect("valid")
        .insert(VectorLayerBucketComponent {
            done: true,
            layers: vec![VectorLayerBucket::AvailableLayer(bucket)],
            ..Default::default()
        });
}

fn terrain_drape_test_style() -> Style {
    serde_json::from_str(
        r##"{
            "version": 8,
            "projection": { "type": "vertical-perspective" },
            "terrain": { "source": "terrainSource", "exaggeration": 1 },
            "sources": {
                "terrainSource": {
                    "type": "raster-dem",
                    "tiles": ["https://dem.example/{z}/{x}/{y}.png"],
                    "encoding": "terrarium",
                    "tileSize": 512
                }
            },
            "layers": [{
                "id": "airspace-volumes",
                "type": "fill-extrusion",
                "paint": { "fill-extrusion-color": "#1d4ed8" }
            }]
        }"##,
    )
    .expect("style")
}

#[tokio::test]
async fn terrain_mode_uploads_elevated_view_tiles_absent_from_drape_requests() {
    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut world = World::default();
    world
        .resources
        .get_or_init_mut::<ViewTileSources>()
        .add::<crate::vector::VectorTilesDone>(TileKind::Vector);
    world
        .resources
        .insert(Eventually::Initialized(VectorBufferPool::from_device(
            &renderer.device,
        )));
    world.tiles = Tiles::default();

    let style = terrain_drape_test_style();
    let view_atlanta = ViewState::new(
        PhysicalSize::new(512, 512).expect("size"),
        WorldCoords::from_lat_lon(LatLon::new(33.75, -84.38), Zoom::new(8.0)),
        Zoom::new(8.0),
        Deg(0.0),
        Deg(55.0),
    );
    let region = crate::render::projection::view_region_for_projection(
        &style,
        &view_atlanta,
        &world,
        ZoomLevel::new(8),
        ViewStatePadding::Tight,
    )
    .expect("view region")
    .expect("non-empty view region");
    let target_z8 = region
        .copies()
        .filter_map(|c| c.wrapped().map(|(coords, _)| coords))
        .next()
        .expect("at least one z8 view tile");
    let coarse_z5 = WorldTileCoords {
        x: target_z8.x >> 3,
        y: target_z8.y >> 3,
        z: ZoomLevel::new(5),
    };
    world.resources.insert(DrapeRequests(vec![coarse_z5]));
    seed_cpu_tile(&mut world, coarse_z5);
    seed_cpu_tile(&mut world, target_z8);

    let resolved = frame_upload_sources(&world, &style, &view_atlanta).expect("sources");
    assert!(resolved.source_tiles.contains(&target_z8));
    assert!(resolved.painted_tiles.contains(&target_z8));
    assert!(resolved.uncovered.contains(&target_z8));
    assert!(resolved.source_tiles.contains(&coarse_z5));
}

fn globe_pose_at(lat: f64, lon: f64, zoom: f64, pitch_deg: f64, radius: f64) -> GlobePose {
    let pos = LatLon::new(lat, lon);
    let rot = Matrix3::from_angle_x(Deg(-pitch_deg))
        * Matrix3::from_angle_x(Deg(lat))
        * Matrix3::from_angle_y(Deg(-lon));
    let orient = Quaternion::from(rot).normalize();
    let radius_pixels = 256.0 * 2_f64.powf(zoom);
    let fov_half = (36.87_f64 * 0.5).to_radians();
    let distance_meters = (300.0 / fov_half.tan()) / radius_pixels * radius;
    GlobePose {
        target: lat_lon_to_unit_sphere(pos).into(),
        target_elevation_meters: 0.0,
        orientation: [orient.s, orient.v.x, orient.v.y, orient.v.z],
        distance_meters,
    }
}

async fn settle_for(map: &mut HeadlessMap, max_frames: usize) {
    let mut idle_streak = 0_u32;
    for _ in 0..max_frames {
        map.frame_input_mut().timestamp += std::time::Duration::from_millis(16);
        map.run_frame().expect("run_frame");
        map.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("device poll");
        for _ in 0..8 {
            crate::headless::map::test_async::yield_once().await;
        }
        let ready = map.take_ready_resources();
        let idle = !map.needs_redraw()
            && !map.has_ready_work()
            && ready.is_empty()
            && tiles_in_flight(map.world()) == 0;
        if idle {
            idle_streak = idle_streak.wrapping_add(1);
            if idle_streak >= 4 {
                break;
            }
        } else {
            idle_streak = 0;
        }
    }
}

fn pan_test_airspace() -> serde_json::Value {
    json!({
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "id": 1,
                "properties": { "lower_m": 0.0, "upper_m": 2100.0 },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[[-74.35, 40.55], [-74.00, 40.55], [-74.00, 40.85], [-74.35, 40.85], [-74.35, 40.55]]]
                }
            },
            {
                "type": "Feature",
                "id": 2,
                "properties": { "lower_m": 0.0, "upper_m": 2500.0 },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[[-84.60, 33.55], [-84.15, 33.55], [-84.15, 33.95], [-84.60, 33.95], [-84.60, 33.55]]]
                }
            }
        ]
    })
}

fn build_pan_test_style() -> Style {
    let kewr_pts = json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "id": 10,
            "properties": { "icon_id": "dot_apt" },
            "geometry": { "type": "Point", "coordinates": [-74.1745, 40.6895] }
        }]
    });
    let mut style: Style = serde_json::from_value(json!({
        "version": 8,
        "center": [-74.1745, 40.6895],
        "zoom": 10.0,
        "pitch": 55.0,
        "projection": { "type": "vertical-perspective" },
        "terrain": { "source": "terrainSource", "exaggeration": 1 },
        "sources": {
            "terrainSource": {
                "type": "raster-dem",
                "tiles": ["https://dem.invalid/{z}/{x}/{y}.png"],
                "encoding": "terrarium",
                "tileSize": 512,
                "maxzoom": 11
            },
            "airspace_geo": { "type": "geojson", "maxzoom": 10, "data": pan_test_airspace() },
            "aero_nav_points": { "type": "geojson", "maxzoom": 12, "buffer": 128, "data": kewr_pts }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#050a14" } },
            {
                "id": "airspace-volumes",
                "type": "fill-extrusion",
                "source": "airspace_geo",
                "paint": {
                    "fill-extrusion-color": "#1d4ed8",
                    "fill-extrusion-base": ["get", "lower_m"],
                    "fill-extrusion-height": ["get", "upper_m"],
                    "fill-extrusion-opacity": 0.4
                }
            },
            {
                "id": "aero-points",
                "type": "symbol",
                "source": "aero_nav_points",
                "minzoom": 4.0,
                "layout": {
                    "icon-image": ["get", "icon_id"],
                    "icon-size": 1.0,
                    "icon-allow-overlap": true,
                    "icon-ignore-placement": true
                }
            }
        ]
    }))
    .expect("style");
    style.images.insert(
        "dot_apt".to_owned(),
        StyleImage {
            width: 8,
            height: 8,
            data: vec![255; 8 * 8 * 4],
            pixel_ratio: 1.0,
            sdf: false,
        },
    );
    style
}

fn assert_atlanta_uploaded(map: &HeadlessMap) {
    assert_eq!(tiles_in_flight(map.world()), 0, "all tile fetches settled");
    let required = map.required_tile_coords().expect("required_tile_coords");
    assert!(!required.is_empty(), "atlanta view has required tiles");

    let any_done = required.iter().any(|coords| {
        map.world()
            .tiles
            .query::<&VectorLayerBucketComponent>(*coords)
            .is_some_and(|b| b.done && !b.failed)
    });
    assert!(any_done, "atlanta tiles must reach VectorTilesDone");

    let Eventually::Initialized(vpool) = map
        .world()
        .resources
        .get::<Eventually<VectorBufferPool>>()
        .expect("VectorBufferPool")
    else {
        panic!("VectorBufferPool not initialized");
    };
    let extrusion_uploaded = required.iter().any(|coords| {
        vpool.as_ref().get_layers(*coords).is_some_and(|entries| {
            entries
                .iter()
                .any(|e| e.style_layer_id.as_str() == "airspace-volumes")
        })
    });
    assert!(
        extrusion_uploaded,
        "airspace-volumes fill-extrusion must upload to VectorBufferPool (required={required:?})"
    );

    let Eventually::Initialized(spool) = map
        .world()
        .resources
        .get::<Eventually<SymbolBufferPool>>()
        .expect("SymbolBufferPool")
    else {
        panic!("SymbolBufferPool not initialized");
    };
    let covering = map
        .world()
        .resources
        .get::<SymbolCovering>()
        .expect("SymbolCovering");
    let symbols_uploaded = covering.tiles.iter().any(|coords| {
        spool.as_ref().get_layers(*coords).is_some_and(|entries| {
            entries
                .iter()
                .any(|e| e.style_layer_id.as_str() == "aero-points")
        })
    });
    assert!(
        symbols_uploaded,
        "aero-points symbol layer must upload to SymbolBufferPool (covering={:?})",
        covering.tiles
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_globe_pan_and_zoom_from_kewr_to_atlanta_uploads_extrusion_and_symbols() {
    let (kernel, renderer) = create_headless_renderer_with_loader(
        800,
        600,
        crate::render::settings::RendererSettings::default(),
        SharedLoader::new(FlatDem512),
    )
    .await
    .expect("renderer");
    let mut map = HeadlessMap::new(
        build_pan_test_style(),
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(crate::background::BackgroundPlugin),
            Box::new(TerrainPlugin::<DefaultDemTransferables>::default()),
            Box::new(VectorPlugin::<DefaultVectorTransferables>::default()),
            Box::new(SdfPlugin::<DefaultVectorTransferables>::default()),
        ],
    )
    .expect("map");
    map.set_max_pitch(Deg(85.0));
    map.set_navigation_mode(NavigationMode::FreeGlobe)
        .expect("free globe");
    let earth_radius = map.view_state().body().radius_meters;
    map.restore_globe_pose(globe_pose_at(40.6895, -74.1745, 10.0, 55.0, earth_radius))
        .expect("kewr pose");
    settle_for(&mut map, 120).await;

    let _ = map.zoom_globe(Point2::new(400.0, 300.0), -3.0);
    let _ = map.drag_globe(Point2::new(400.0, 300.0), Point2::new(260.0, 420.0));
    map.run_frame().expect("mid-pan frame");
    map.restore_globe_pose(globe_pose_at(34.5, -83.5, 5.8, 75.0, earth_radius))
        .expect("east coast pose");
    map.run_frame().expect("overview frame");
    map.restore_globe_pose(globe_pose_at(33.75, -84.38, 9.8, 55.0, earth_radius))
        .expect("atlanta pose");

    let snap = map
        .geojson_source_snapshot("aero_nav_points")
        .expect("snapshot");
    let atl_bytes = br#"{"type":"FeatureCollection","features":[{"type":"Feature","id":20,"properties":{"icon_id":"dot_apt"},"geometry":{"type":"Point","coordinates":[-84.38,33.75]}},{"type":"Feature","id":21,"properties":{"icon_id":"dot_apt"},"geometry":{"type":"Point","coordinates":[-84.3020,33.8756]}}]}"#;
    let prepared = prepare_geojson_bytes_against(atl_bytes, &snap).expect("prepare atl");
    map.set_prepared_geojson("aero_nav_points", prepared)
        .expect("apply prepared geojson");
    settle_for(&mut map, 240).await;

    assert_atlanta_uploaded(&map);
}
