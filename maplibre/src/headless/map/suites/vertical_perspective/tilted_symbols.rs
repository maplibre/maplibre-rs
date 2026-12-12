//! Regression tests ensuring tilted `vertical-perspective` symbols never snap to coarse
//! ancestor tile quantization corners when mixed zoom levels occupy `SymbolCovering`.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)
)]

mod accuracy;

use accuracy::{assert_placed_symbols_accurate, assert_symbols_accurate};
use serde_json::json;

use crate::{
    coords::LatLon,
    headless::{
        create_headless_renderer_with_loader, environment::HeadlessEnvironment, map::HeadlessMap,
    },
    io::{
        resource_loader::SharedLoader,
        source_client::{HttpClient, SourceFetchError},
    },
    map::RenderPlugin,
    plugin::Plugin,
    render::view_state::{CameraOptions, NavigationMode},
    sdf::{covering::SymbolCovering, SdfPlugin},
    style::{Style, StyleImage},
    vector::{DefaultVectorTransferables, VectorPlugin},
};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 705;

struct SymSpec {
    ident: &'static str,
    lat: f64,
    lon: f64,
    color: [u8; 3],
    priority: u16,
}

const SYMS: &[SymSpec] = &[
    SymSpec {
        ident: "SWR",
        lat: 39.18032,
        lon: -120.26961,
        color: [255, 0, 0],
        priority: 228,
    },
    SymSpec {
        ident: "O79",
        lat: 39.58152,
        lon: -120.35430,
        color: [0, 255, 0],
        priority: 300,
    },
    SymSpec {
        ident: "NV09",
        lat: 39.72435,
        lon: -119.89936,
        color: [0, 128, 255],
        priority: 320,
    },
    SymSpec {
        ident: "77NV",
        lat: 39.84667,
        lon: -119.68667,
        color: [255, 255, 0],
        priority: 340,
    },
    SymSpec {
        ident: "KTRK",
        lat: 39.32006,
        lon: -120.13956,
        color: [255, 0, 255],
        priority: 150,
    },
    SymSpec {
        ident: "LEKYI",
        lat: 39.48640,
        lon: -120.35507,
        color: [0, 255, 255],
        priority: 440,
    },
    SymSpec {
        ident: "O02",
        lat: 39.79458,
        lon: -120.35267,
        color: [255, 128, 0],
        priority: 310,
    },
];

#[derive(Clone, Copy)]
struct SyntheticDem512 {
    meters: f64,
    relief: f64,
}

impl SyntheticDem512 {
    fn height(&self, x: f64, y: f64) -> f64 {
        self.meters + self.relief * (x * 9000.0).sin() * (y * 7000.0).cos()
    }
}

#[cfg_attr(not(feature = "thread-safe-futures"), async_trait::async_trait(?Send))]
#[cfg_attr(feature = "thread-safe-futures", async_trait::async_trait)]
impl HttpClient for SyntheticDem512 {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        if url.starts_with("https://raster.example/") {
            let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([20, 24, 28, 255]));
            let mut png = std::io::Cursor::new(Vec::new());
            img.write_to(&mut png, image::ImageFormat::Png)
                .expect("PNG");
            return Ok(png.into_inner());
        }
        let address: Vec<f64> = url
            .trim_end_matches(".png")
            .rsplit('/')
            .take(3)
            .map(|part| part.parse().expect("tile address"))
            .collect();
        let (y, x, scale) = (address[0], address[1], 2_f64.powf(address[2]));
        let image = image::RgbaImage::from_fn(512, 512, |column, row| {
            let height = self.height(
                (x + (f64::from(column) + 0.5) / 512.0) / scale,
                (y + (f64::from(row) + 0.5) / 512.0) / scale,
            );
            let encoded = ((height + 32768.0) * 256.0).round() as u32;
            image::Rgba([
                (encoded >> 16) as u8,
                (encoded >> 8) as u8,
                encoded as u8,
                255,
            ])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("PNG");
        Ok(png.into_inner())
    }
}

fn aero_geojson() -> serde_json::Value {
    let mut features: Vec<serde_json::Value> = SYMS
        .iter()
        .map(|s| {
            json!({
                "type": "Feature",
                "id": s.priority,
                "properties": {
                    "ident": s.ident,
                    "icon_id": format!("dot_{}", s.ident),
                    "priority": s.priority,
                },
                "geometry": {
                    "type": "Point",
                    "coordinates": [s.lon, s.lat]
                }
            })
        })
        .collect();
    features.push(json!({
        "type": "Feature",
        "id": 9999,
        "properties": {
            "kind": "iac_runway_line",
            "ident": "O79"
        },
        "geometry": {
            "type": "LineString",
            "coordinates": [[-120.360, 39.580], [-120.348, 39.583]]
        }
    }));
    json!({
        "type": "FeatureCollection",
        "features": features
    })
}

fn build_style(
    center: [f64; 2],
    zoom: f64,
    pitch: f64,
    bearing: f64,
    with_drape_and_collision: bool,
) -> Style {
    let mut sources = json!({
        "terrainSource": {
            "type": "raster-dem",
            "tiles": ["https://dem.example/{z}/{x}/{y}.png"],
            "encoding": "terrarium",
            "tileSize": 512,
            "minzoom": 0,
            "maxzoom": 11
        },
        "aero_nav_points": {
            "type": "geojson",
            "maxzoom": 12,
            "buffer": 128,
            "data": aero_geojson()
        }
    });
    if with_drape_and_collision {
        sources["vfr_sectional"] = json!({
            "type": "raster",
            "tiles": ["https://raster.example/{z}/{x}/{y}.png"],
            "tileSize": 256,
            "minzoom": 5,
            "maxzoom": 12
        });
    }
    let allow_overlap = !with_drape_and_collision;
    let mut layers = vec![json!({
        "id": "background",
        "type": "background",
        "paint": {"background-color": "#000000"}
    })];
    if with_drape_and_collision {
        layers.push(json!({
            "id": "vfr-sectional-layer",
            "type": "raster",
            "source": "vfr_sectional"
        }));
        layers.push(json!({
            "id": "iac-runway-lines",
            "type": "line",
            "source": "aero_nav_points",
            "filter": ["==", ["get", "kind"], "iac_runway_line"],
            "paint": {"line-color": "#444444", "line-width": 2.0}
        }));
    }
    layers.push(json!({
        "id": "aero-point-navaids",
        "type": "symbol",
        "source": "aero_nav_points",
        "minzoom": 5.5,
        "metadata": { "maplibre-rs:perspective-density": true },
        "filter": ["has", "icon_id"],
        "layout": {
            "symbol-sort-key": ["coalesce", ["get", "priority"], 500],
            "icon-image": ["get", "icon_id"],
            "icon-rotation-alignment": "viewport",
            "icon-pitch-alignment": "viewport",
            "icon-allow-overlap": allow_overlap,
            "icon-ignore-placement": allow_overlap,
            "icon-size": 1.0
        }
    }));

    let mut style: Style = serde_json::from_value(json!({
        "version": 8,
        "center": center,
        "zoom": zoom,
        "pitch": pitch,
        "bearing": bearing,
        "projection": {"type": "vertical-perspective"},
        "terrain": {"source": "terrainSource", "exaggeration": 1},
        "sources": sources,
        "layers": layers
    }))
    .expect("style parses");

    for s in SYMS {
        let px = [s.color[0], s.color[1], s.color[2], 255];
        style.images.insert(
            format!("dot_{}", s.ident),
            StyleImage {
                width: 12,
                height: 12,
                data: px.repeat(12 * 12),
                pixel_ratio: 1.0,
                sdf: false,
            },
        );
    }
    style
}

async fn make_map(style: Style, width: u32, height: u32) -> HeadlessMap {
    let (kernel, renderer) = create_headless_renderer_with_loader(
        width,
        height,
        Default::default(),
        SharedLoader::new(SyntheticDem512 {
            meters: 2000.0,
            relief: 600.0,
        }),
    )
    .await
    .expect("renderer");
    let plugins: Vec<Box<dyn Plugin<HeadlessEnvironment>>> = vec![
        Box::new(RenderPlugin),
        Box::new(crate::raster::RasterPlugin::<
            crate::raster::DefaultRasterTransferables,
        >::default()),
        Box::new(crate::background::BackgroundPlugin),
        Box::new(crate::map::TerrainPlugin::<
            crate::terrain::DefaultDemTransferables,
        >::default()),
        Box::new(VectorPlugin::<DefaultVectorTransferables>::default()),
        Box::new(SdfPlugin::<DefaultVectorTransferables>::default()),
    ];
    let mut map = HeadlessMap::new(style, renderer, kernel, plugins).expect("map");
    map.set_max_pitch(cgmath::Deg(85.0));
    map
}

async fn settle_map(map: &mut HeadlessMap) {
    let mut quiet = 0_u32;
    for _ in 0..400 {
        map.frame_input_mut().timestamp += std::time::Duration::from_millis(16);
        map.run_frame().expect("run_frame");
        map.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("device poll");
        for _ in 0..4 {
            crate::headless::map::test_async::yield_once().await;
        }
        let reasons = map.redraw_reasons();
        let ready = map.take_ready_resources();
        let has_symbols = map
            .world()
            .resources
            .get::<SymbolCovering>()
            .is_some_and(|c| !c.tiles.is_empty());
        let idle = !map.needs_redraw()
            && !reasons.loading
            && !reasons.awaiting_images
            && !reasons.worker_results
            && ready.is_empty();
        if has_symbols && idle {
            quiet = quiet.wrapping_add(1);
            if quiet >= 8 {
                break;
            }
        } else {
            quiet = 0;
        }
    }
}

#[test]
fn tilted_free_globe_symbols_do_not_snap_to_coarse_ancestor_corners() {
    crate::headless::map::test_async::run_async(async {
        // Nadir baseline followed by FreeGlobe tilt + GeoJSON refresh.
        let style_b = build_style([-120.26, 39.21], 10.4, 0.0, 0.0, false);
        let mut map_b = make_map(style_b, WIDTH, HEIGHT).await;
        settle_map(&mut map_b).await;
        assert_symbols_accurate("Nadir", &map_b, WIDTH, HEIGHT, 1.0, &["SWR", "KTRK"]);

        map_b
            .set_navigation_mode(NavigationMode::FreeGlobe)
            .expect("FreeGlobe");
        map_b
            .jump_to(CameraOptions {
                center: Some(LatLon::new(39.3584, -120.2356)),
                zoom: Some(10.4824),
                pitch: Some(cgmath::Deg(81.86)),
                bearing: Some(cgmath::Deg(3.24)),
                ..Default::default()
            })
            .expect("jump_to");
        map_b
            .set_geojson_source("aero_nav_points", aero_geojson())
            .expect("set_geojson_source");
        settle_map(&mut map_b).await;
        let covering = map_b
            .world()
            .resources
            .get::<SymbolCovering>()
            .expect("SymbolCovering");
        assert!(
            covering.tiles.iter().any(|c| u8::from(c.z) <= 8)
                && covering.tiles.iter().any(|c| u8::from(c.z) >= 10),
            "expected mixed coarse (z<=8) + fine (z>=10) covering tiles, got {:?}",
            covering.tiles
        );
        assert_placed_symbols_accurate("FreeGlobe tilted", &map_b, SYMS.len());
        assert_symbols_accurate(
            "FreeGlobe tilted",
            &map_b,
            WIDTH,
            HEIGHT,
            1.0,
            &["SWR", "O79", "NV09", "KTRK", "LEKYI"],
        );
        drop(map_b);

        // Draped raster + runway lines + collision filtering at pixel_ratio = 2.0.
        let style_c = build_style([-120.2356, 39.3584], 10.72, 81.86, 3.24, true);
        let mut map_c = make_map(style_c, 2420, 1668).await;
        map_c.set_pixel_ratio(2.0);
        map_c
            .set_navigation_mode(NavigationMode::FreeGlobe)
            .expect("FreeGlobe");
        settle_map(&mut map_c).await;
        assert_placed_symbols_accurate("Draped DPR=2 tilted", &map_c, SYMS.len());
        assert_symbols_accurate(
            "Draped DPR=2 tilted",
            &map_c,
            2420,
            1668,
            2.0,
            &["SWR", "O79", "NV09", "LEKYI"],
        );
    });
}
