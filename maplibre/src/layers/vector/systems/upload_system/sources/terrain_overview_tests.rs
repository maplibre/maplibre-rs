#![allow(clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use cgmath::Deg;
use serde_json::json;

use crate::{
    coords::{LatLon, WorldTileCoords, ZoomLevel},
    geojson::update::prepare_geojson_bytes_against,
    headless::{create_headless_renderer_with_loader, map::HeadlessMap},
    io::{
        resource_loader::SharedLoader,
        source_client::{
            HttpClient, ImageProviderError, ImageRequest, ImageResolution, ProvideFuture,
            ProvidedImage, SourceFetchError, StyleImageProvider,
        },
        tile_backpressure::tiles_in_flight,
    },
    map::{terrain_drape::targets::target_specs, RenderPlugin, TerrainPlugin},
    raster::{DefaultRasterTransferables, RasterPlugin},
    render::{
        eventually::Eventually,
        projection::terrain_region,
        settings::{BufferPoolSizes, RendererSettings},
        tile_view_pattern::WgpuTileViewPattern,
        view_state::{CameraOptions, GlobePose, NavigationMode, ViewStatePadding},
    },
    sdf::{covering::SymbolCovering, SdfPlugin},
    style::{Style, StyleImage},
    terrain::{drape_targets::TargetSpec, DefaultDemTransferables},
    vector::{DefaultVectorTransferables, VectorPlugin},
};

#[derive(Clone, Copy)]
struct OverviewMockHttp;

#[async_trait::async_trait]
impl HttpClient for OverviewMockHttp {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        let (size, pixel) = if url.contains("dem.invalid") {
            (512, image::Rgba([128, 0, 0, 255]))
        } else {
            (256, image::Rgba([200, 220, 200, 255]))
        };
        let img = image::RgbaImage::from_pixel(size, size, pixel);
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .expect("png");
        Ok(png.into_inner())
    }
}

struct AeroImageProvider;

impl StyleImageProvider for AeroImageProvider {
    fn generation(&self) -> String {
        "aero-v1".to_owned()
    }

    fn provide(&self, request: ImageRequest) -> ProvideFuture<'_> {
        Box::pin(async move {
            crate::headless::map::test_async::yield_once().await;
            if request.id.is_empty() {
                return Err(ImageProviderError::Failed("empty id".to_owned()));
            }
            let ratio = request.pixel_ratio.max(1.0);
            let side = (16.0 * ratio).round() as u32;
            let data = vec![255; (side * side * 4) as usize];
            Ok(ImageResolution::Image(ProvidedImage {
                image: StyleImage {
                    width: side,
                    height: side,
                    data,
                    pixel_ratio: ratio,
                    sdf: false,
                },
                anchor: None,
            }))
        })
    }
}

fn ipad_renderer_settings() -> RendererSettings {
    RendererSettings {
        terrain_drape_size: 2048,
        buffer_pools: BufferPoolSizes {
            vertices: 8_000_000,
            indices: 24_000_000,
            feature_metadata: 8_000_000,
            layer_metadata: 10 * 1024,
        },
        symbol_pools: BufferPoolSizes {
            vertices: 2_000_000,
            indices: 4_000_000,
            feature_metadata: 2_000_000,
            layer_metadata: 10 * 1024,
        },
        tight_tile_requests: true,
        ..RendererSettings::default()
    }
}

fn globe_pose_at(
    map: &HeadlessMap,
    lat: f64,
    lon: f64,
    zoom: f64,
    pitch_deg: f64,
    bearing_deg: f64,
) -> GlobePose {
    map.view_state().globe_pose_for(CameraOptions {
        center: Some(LatLon::new(lat, lon)),
        zoom: Some(zoom),
        bearing: Some(Deg(bearing_deg)),
        pitch: Some(Deg(pitch_deg)),
        roll: None,
        elevation: None,
    })
}

fn nationwide_airports_json(icon_id: &str) -> serde_json::Value {
    let mut features = Vec::new();
    let mut id = 1_u64;
    for lat_i in 0..19 {
        let lat = 20.0 + f64::from(lat_i) * 2.0;
        for lon_i in 0..31 {
            let lon = -125.0 + f64::from(lon_i) * 2.0;
            features.push(json!({
                "type": "Feature",
                "id": id,
                "properties": {
                    "ident": format!("K{id:03}"),
                    "kind": "airport",
                    "tier": 1,
                    "priority": 100 + id,
                    "icon_id": icon_id,
                    "symbol_id": icon_id
                },
                "geometry": { "type": "Point", "coordinates": [lon, lat] }
            }));
            id += 1;
        }
    }
    json!({ "type": "FeatureCollection", "features": features })
}

fn overview_test_style(with_airspace: bool, points: serde_json::Value) -> Style {
    let mut layers = vec![
        json!({ "id": "bg", "type": "background", "paint": { "background-color": "#060e1c" } }),
        json!({
            "id": "vfr-sectional-drape",
            "type": "raster",
            "source": "vfr_sectional",
            "paint": { "raster-opacity": 1.0, "raster-fade-duration": 0, "raster-resampling": "linear" }
        }),
    ];
    if with_airspace {
        layers.push(json!({
            "id": "airspace-volumes-vfr-tier1",
            "type": "fill-extrusion",
            "source": "airspace",
            "minzoom": 5.0,
            "paint": {
                "fill-extrusion-translucent": true,
                "fill-extrusion-color": "#1d4ed8",
                "fill-extrusion-base": ["get", "lower_m"],
                "fill-extrusion-height": ["get", "upper_m"],
                "fill-extrusion-opacity": 0.4
            }
        }));
    }
    layers.push(json!({
        "id": "country-labels",
        "type": "symbol",
        "source": "openmaptiles",
        "minzoom": 1.0,
        "maxzoom": 7.0,
        "layout": { "text-field": ["get", "name"], "text-allow-overlap": false }
    }));
    layers.push(json!({
        "id": "aero-point-symbol-upright-major",
        "type": "symbol",
        "source": "aero_nav_points",
        "minzoom": 2.0,
        "metadata": { "maplibre-rs:perspective-density": true },
        "filter": ["has", "icon_id"],
        "layout": {
            "symbol-sort-key": ["coalesce", ["get", "priority"], 500],
            "icon-image": ["get", "icon_id"],
            "icon-size": 0.85,
            "icon-rotation-alignment": "viewport",
            "icon-pitch-alignment": "viewport",
            "icon-allow-overlap": false,
            "icon-ignore-placement": false,
            "icon-padding": 2.0
        },
        "paint": { "icon-opacity": 0.9 }
    }));
    serde_json::from_value(json!({
        "version": 8,
        "center": [-85.5, 37.5],
        "zoom": 4.8,
        "pitch": 52.0,
        "bearing": 348.0,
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
            "vfr_sectional": {
                "type": "raster",
                "tiles": ["https://vfr.invalid/{z}/{x}/{y}.png"],
                "tileSize": 128,
                "minzoom": 0,
                "maxzoom": 12,
                "bounds": [-180.0, 16.636, -63.281, 71.965]
            },
            "openmaptiles": {
                "type": "geojson",
                "maxzoom": 5,
                "data": {
                    "type": "FeatureCollection",
                    "features": [{
                        "type": "Feature",
                        "id": 9001,
                        "properties": { "name": "United States" },
                        "geometry": { "type": "Point", "coordinates": [-98.5, 39.8] }
                    }]
                }
            },
            "airspace": {
                "type": "geojson",
                "maxzoom": 10,
                "data": {
                    "type": "FeatureCollection",
                    "features": [{
                        "type": "Feature",
                        "id": 1,
                        "properties": { "lower_m": 0.0, "upper_m": 2100.0 },
                        "geometry": { "type": "Polygon", "coordinates": [[[-84.6, 33.5], [-84.1, 33.5], [-84.1, 34.0], [-84.6, 34.0], [-84.6, 33.5]]] }
                    }]
                }
            },
            "aero_nav_points": {
                "type": "geojson",
                "maxzoom": 12,
                "buffer": 128,
                "data": points
            }
        },
        "layers": layers
    }))
    .expect("valid overview style")
}

async fn create_overview_map(style: Style) -> HeadlessMap {
    let (kernel, renderer) = create_headless_renderer_with_loader(
        1194,
        834,
        ipad_renderer_settings(),
        SharedLoader::new(OverviewMockHttp),
    )
    .await
    .expect("renderer");
    let mut map = HeadlessMap::new(
        style,
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(crate::background::BackgroundPlugin),
            Box::new(VectorPlugin::<DefaultVectorTransferables>::default()),
            Box::new(SdfPlugin::<DefaultVectorTransferables>::default()),
            Box::new(RasterPlugin::<DefaultRasterTransferables>::default()),
            Box::new(TerrainPlugin::<DefaultDemTransferables>::default()),
        ],
    )
    .expect("map");
    map.image_providers()
        .expect("providers")
        .register("aero", Arc::new(AeroImageProvider));
    map.set_max_pitch(Deg(89.0));
    map.set_navigation_mode(NavigationMode::FreeGlobe)
        .expect("free globe");
    map.set_drape_budget(crate::terrain::DrapeBudget {
        per_frame: 2,
        per_eye_frame: 2,
        moving_time: std::time::Duration::from_millis(1),
    });
    map
}

async fn settle_overview(map: &mut HeadlessMap, max_frames: usize) {
    let mut idle_streak = 0_u32;
    for _ in 0..max_frames {
        map.frame_input_mut().timestamp += std::time::Duration::from_millis(16);
        map.run_frame().expect("run_frame");
        map.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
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

struct OverviewMetrics {
    t_count: usize,
    t_z_min: u8,
    t_z_max: u8,
    specs: Vec<TargetSpec>,
    pattern_targets: Vec<WorldTileCoords>,
    sym_covering: Vec<WorldTileCoords>,
    placed_tiles: Vec<WorldTileCoords>,
}

fn collect_metrics(map: &mut HeadlessMap, style: &Style) -> OverviewMetrics {
    let world = map.world();
    let terrain_tiles =
        terrain_region(style, map.view_state(), world, 512, ViewStatePadding::Tight)
            .expect("terrain_region")
            .expect("non-empty terrain_region");
    let t_coords: Vec<_> = terrain_tiles.iter().collect();
    let t_z_min = t_coords.iter().map(|c| u8::from(c.z)).min().unwrap_or(0);
    let t_z_max = t_coords.iter().map(|c| u8::from(c.z)).max().unwrap_or(0);
    let view_state_cloned = map.view_state().clone();
    let specs = target_specs(style, &view_state_cloned, map.world_mut()).expect("target_specs");

    let world = map.world();
    let pattern_targets: Vec<WorldTileCoords> =
        match world.resources.get::<Eventually<WgpuTileViewPattern>>() {
            Some(Eventually::Initialized(p)) => p.iter().map(|t| t.coords()).collect(),
            _ => Vec::new(),
        };
    let sym_covering = world
        .resources
        .get::<SymbolCovering>()
        .map(|c| c.tiles.clone())
        .unwrap_or_default();
    let mut placed_tiles: Vec<WorldTileCoords> = world
        .resources
        .get::<crate::sdf::query::PlacedSymbols>()
        .map(|p| p.0.iter().map(|s| s.coords).collect())
        .unwrap_or_default();
    placed_tiles.sort();
    placed_tiles.dedup();

    OverviewMetrics {
        t_count: t_coords.len(),
        t_z_min,
        t_z_max,
        specs,
        pattern_targets,
        sym_covering,
        placed_tiles,
    }
}

fn assert_overview_healthy(label: &str, m: &OverviewMetrics) {
    assert!(
        m.t_count <= crate::render::memory_budget::DRAPE_TEXTURE_LIMIT,
        "{label}: terrain_tiles={} exceeds DRAPE_TEXTURE_LIMIT",
        m.t_count
    );
    assert!(
        m.t_z_max > m.t_z_min,
        "{label}: expected variable terrain LOD, got uniform z={}..{}",
        m.t_z_min,
        m.t_z_max
    );
    let mut max_rz = 0_u8;
    for spec in &m.specs {
        assert!(
            spec.shapes.len() < 124,
            "{label}: spec {} exceeds stencil limit with {} shapes",
            spec.coords,
            spec.shapes.len()
        );
        let spec_z = u8::from(spec.coords.z);
        for shape in spec.shapes.iter().filter(|s| !s.raster_layers.is_empty()) {
            let rz = u8::from(shape.source.z);
            max_rz = max_rz.max(rz);
            assert!(
                rz.saturating_sub(spec_z) <= 4,
                "{label}: spec {} has excessive raster delta rz={rz}",
                spec.coords
            );
        }
    }
    assert!(
        max_rz >= 7,
        "{label}: foreground raster must reach z>=7, got {max_rz}"
    );
    assert!(
        !m.sym_covering
            .contains(&WorldTileCoords::from((0, 0, ZoomLevel::new(0)))),
        "{label}: sym_covering fell back to WT(0,0,0): {:?}",
        m.sym_covering
    );
    for target in &m.pattern_targets {
        assert!(
            m.sym_covering.contains(target),
            "{label}: symbol covering missing view target {target} (sym={:?})",
            m.sym_covering
        );
    }
    assert!(
        m.placed_tiles.len() >= 6,
        "{label}: airports must span CONUS, only placed in {:?}",
        m.placed_tiles
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pitched_conus_overview_crisp_drapes_and_all_tiles_with_and_without_airspace() {
    for with_airspace in [true, false] {
        for zoom in [4.85, 5.15, 5.5] {
            let style = overview_test_style(
                with_airspace,
                nationwide_airports_json("aero:apt_ov_b_f_lh"),
            );
            let mut map = create_overview_map(style.clone()).await;
            let pose = globe_pose_at(&map, 37.5, -85.5, zoom, 52.0, 348.0);
            map.restore_globe_pose(pose).expect("pose");
            settle_overview(&mut map, 300).await;
            let label = format!(
                "{}_z{zoom:.2}",
                if with_airspace { "air" } else { "no_air" }
            );
            let metrics = collect_metrics(&mut map, &style);
            assert_overview_healthy(&label, &metrics);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zoom_out_to_conus_overview_with_prepared_geojson_covers_all_tiles() {
    for (with_airspace, start_lat, start_lon) in
        [(false, 33.6407, -84.4277), (true, 40.6895, -74.1745)]
    {
        let local_pts = json!({
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "id": 10,
                "properties": {
                    "ident": "START",
                    "kind": "airport",
                    "tier": 1,
                    "priority": 100,
                    "icon_id": "aero:apt_ov_b_f_lh",
                    "symbol_id": "aero:apt_ov_b_f_lh"
                },
                "geometry": { "type": "Point", "coordinates": [start_lon, start_lat] }
            }]
        });
        let style = overview_test_style(with_airspace, local_pts);
        let mut map = create_overview_map(style.clone()).await;
        let start_pose = globe_pose_at(&map, start_lat, start_lon, 10.0, 55.0, 0.0);
        map.restore_globe_pose(start_pose).expect("start pose");
        settle_overview(&mut map, 120).await;

        let conus_pose = globe_pose_at(&map, 37.5, -85.5, 5.15, 52.0, 348.0);
        map.restore_globe_pose(conus_pose).expect("conus pose");
        map.run_frame().expect("mid frame");
        let snap = map
            .geojson_source_snapshot("aero_nav_points")
            .expect("snap");
        let bytes =
            serde_json::to_vec(&nationwide_airports_json("aero:apt_ov_b_f_lh")).expect("bytes");
        let prepared = prepare_geojson_bytes_against(&bytes, &snap).expect("prepare");
        map.set_prepared_geojson("aero_nav_points", prepared)
            .expect("apply");
        settle_overview(&mut map, 300).await;

        let label = format!("zoom_out_air={with_airspace}");
        let metrics = collect_metrics(&mut map, &style);
        assert_overview_healthy(&label, &metrics);
    }
}
