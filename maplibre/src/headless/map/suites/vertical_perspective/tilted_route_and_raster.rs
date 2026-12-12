//! Regression test ensuring tilted `FreeGlobe` terrain `Overlay` route lines, `Marker`
//! waypoint circles, and draped raster charts never duplicate at coarse `(0,0,z0)` corners or
//! degrade foreground chart LOD below screen resolution over mountains.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)
)]

use serde_json::json;

use crate::{
    coords::{LatLon, WorldTileCoords},
    headless::{
        create_headless_renderer_with_loader,
        environment::HeadlessEnvironment,
        map::{readback::read_blocking, HeadlessMap},
    },
    io::{
        resource_loader::SharedLoader,
        source_client::{HttpClient, SourceFetchError},
        tile_sources::TileKind,
    },
    map::RenderPlugin,
    plugin::Plugin,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        projection::globe_camera_for_view,
        tile_view_pattern::WgpuTileViewPattern,
        view_state::NavigationMode,
    },
    style::Style,
    vector::{DefaultVectorTransferables, VectorPlugin},
};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 705;
fn swr() -> LatLon {
    LatLon::new(39.18032, -120.26961)
}
fn ktrk() -> LatLon {
    LatLon::new(39.32006, -120.13956)
}

#[derive(Clone, Copy)]
struct SyntheticDemAndZoomRaster;

impl SyntheticDemAndZoomRaster {
    fn height(x: f64, y: f64) -> f64 {
        2000.0 + 600.0 * (x * 9000.0).sin() * (y * 7000.0).cos()
    }
}

#[cfg_attr(not(feature = "thread-safe-futures"), async_trait::async_trait(?Send))]
#[cfg_attr(feature = "thread-safe-futures", async_trait::async_trait)]
impl HttpClient for SyntheticDemAndZoomRaster {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        let parts: Vec<f64> = url
            .trim_end_matches(".png")
            .rsplit('/')
            .take(3)
            .map(|part| part.parse().expect("tile address"))
            .collect();
        let (y, x, z) = (parts[0], parts[1], parts[2]);
        if url.starts_with("https://sectional.example/") {
            let green = ((z.round() as u32) * 20).min(255) as u8;
            let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([0, green, 0, 255]));
            let mut png = std::io::Cursor::new(Vec::new());
            img.write_to(&mut png, image::ImageFormat::Png)
                .expect("PNG");
            return Ok(png.into_inner());
        }
        let scale = 2_f64.powf(z);
        let image = image::RgbaImage::from_fn(512, 512, |column, row| {
            let height = Self::height(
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

/// The active leg from SWR toward KTRK and its first waypoint, as a GeoJSON source.
fn route_source() -> serde_json::Value {
    json!({
        "type": "geojson",
        "maxzoom": 16,
        "buffer": 128,
        "data": {
            "type": "FeatureCollection",
            "features": [
                {
                    "type": "Feature",
                    "id": 1,
                    "properties": {"kind": "active_leg"},
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [[-120.26961, 39.18032], [-120.13956, 39.32006]]
                    }
                },
                {
                    "type": "Feature",
                    "id": 2,
                    "properties": {"kind": "active_waypoint"},
                    "geometry": {
                        "type": "Point",
                        "coordinates": [-120.26961, 39.18032]
                    }
                }
            ]
        }
    })
}

fn build_route_and_sectional_style() -> Style {
    serde_json::from_value(json!({
        "version": 8,
        "center": [-120.2356, 39.3584],
        "zoom": 10.72,
        "pitch": 81.86,
        "bearing": 3.24,
        "projection": {"type": "vertical-perspective"},
        "terrain": {"source": "terrainSource", "exaggeration": 1},
        "sources": {
            "terrainSource": {
                "type": "raster-dem",
                "tiles": ["https://dem.example/{z}/{x}/{y}.png"],
                "encoding": "terrarium",
                "tileSize": 512,
                "minzoom": 0,
                "maxzoom": 11
            },
            "vfr_sectional": {
                "type": "raster",
                "tiles": ["https://sectional.example/{z}/{x}/{y}.png"],
                "tileSize": 256,
                "minzoom": 5,
                "maxzoom": 12
            },
            "flight_plan_route": route_source(),
        },
        "layers": [
            {
                "id": "background",
                "type": "background",
                "paint": {"background-color": "#000000"}
            },
            {
                "id": "vfr-sectional-drape",
                "type": "raster",
                "source": "vfr_sectional",
                "paint": {"raster-fade-duration": 0}
            },
            {
                "id": "flight-plan-active-core",
                "type": "line",
                "source": "flight_plan_route",
                "filter": ["==", ["get", "kind"], "active_leg"],
                "metadata": {"maplibre-rs:terrain-structure": "overlay"},
                "paint": {"line-color": "#ff0000", "line-width": 4.0}
            },
            {
                "id": "flight-plan-waypoint-active",
                "type": "circle",
                "source": "flight_plan_route",
                "filter": ["==", ["get", "kind"], "active_waypoint"],
                "paint": {
                    "circle-radius": 8.0,
                    "circle-color": "#0000ff",
                    "circle-stroke-width": 2.0,
                    "circle-stroke-color": "#0000ff"
                }
            }
        ]
    }))
    .expect("style parses")
}

async fn make_settled_map() -> HeadlessMap {
    let (kernel, renderer) = create_headless_renderer_with_loader(
        WIDTH,
        HEIGHT,
        Default::default(),
        SharedLoader::new(SyntheticDemAndZoomRaster),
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
    ];
    let mut map = HeadlessMap::new(build_route_and_sectional_style(), renderer, kernel, plugins)
        .expect("map");
    map.set_max_pitch(cgmath::Deg(85.0));
    map.set_navigation_mode(NavigationMode::FreeGlobe)
        .expect("FreeGlobe");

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
        let idle = !map.needs_redraw()
            && !reasons.loading
            && !reasons.awaiting_images
            && !reasons.worker_results
            && ready.is_empty();
        if idle {
            quiet = quiet.wrapping_add(1);
            if quiet >= 8 {
                break;
            }
        } else {
            quiet = 0;
        }
    }
    map
}

fn quantized_z0_latlon(loc: LatLon) -> LatLon {
    let x = ((loc.longitude + 180.0) / 360.0 * 4096.0).round() / 4096.0;
    let lat_rad = loc.latitude.to_radians();
    let merc_y = 0.5 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / (2.0 * std::f64::consts::PI);
    let y = (merc_y * 4096.0).round() / 4096.0;
    let n = std::f64::consts::PI * (1.0 - 2.0 * y);
    LatLon::new(n.sinh().atan().to_degrees(), x * 360.0 - 180.0)
}

fn count_channel_dominant_pixels(
    pixels: &[u8],
    (cx, cy): (f64, f64),
    radius: i32,
    is_match: impl Fn(u8, u8, u8) -> bool,
) -> (usize, Option<(f64, f64)>) {
    let mut sx = 0.0_f64;
    let mut sy = 0.0_f64;
    let mut count = 0_usize;
    let ix = cx.round() as i32;
    let iy = cy.round() as i32;
    for py in (iy - radius).max(0)..=(iy + radius).min(HEIGHT as i32 - 1) {
        for px in (ix - radius).max(0)..=(ix + radius).min(WIDTH as i32 - 1) {
            let idx = ((py as u32 * WIDTH + px as u32) * 4) as usize;
            let (r, g, b) = (pixels[idx], pixels[idx + 1], pixels[idx + 2]);
            if is_match(r, g, b) {
                sx += f64::from(px) + 0.5;
                sy += f64::from(py) + 0.5;
                count = count.wrapping_add(1);
            }
        }
    }
    (
        count,
        (count > 0).then(|| (sx / count as f64, sy / count as f64)),
    )
}

/// The frame draws vector shapes from z0 and from z10 or finer at once, the mix in which a
/// coarse ancestor's quantized copy of the route could bleed into the foreground.
fn assert_mixed_zoom_vector_shapes(map: &HeadlessMap) {
    let mut vector_shapes: Vec<WorldTileCoords> = Vec::new();
    if let Some(Initialized(pat)) = map
        .world()
        .resources
        .get::<Eventually<WgpuTileViewPattern>>()
    {
        for vt in pat.iter() {
            vt.render_kind(TileKind::Vector, |shape| vector_shapes.push(shape.coords()));
        }
    }
    assert!(
        vector_shapes.iter().any(|c| u8::from(c.z) == 0)
            && vector_shapes.iter().any(|c| u8::from(c.z) >= 10),
        "expected mixed z0 + z>=10 vector shapes, got {vector_shapes:?}"
    );
}

/// Where `location` shows on screen, on the drawn ground, or 2000 m up where none is drawn.
fn on_screen(
    map: &HeadlessMap,
    cam: &crate::projection::globe::camera::GlobeCameraState,
    location: LatLon,
) -> cgmath::Point2<f64> {
    let elevation = map
        .context()
        .drawn_ground_cached(location)
        .expect("ground")
        .unwrap_or(2000.0);
    cam.location_to_screen(location, elevation)
}

#[test]
fn tilted_free_globe_route_and_sectional_stay_sharp_without_z0_duplication() {
    crate::headless::map::test_async::run_async(async {
        let map = make_settled_map().await;
        let tex = map.head_texture().expect("head texture");
        let pixels = read_blocking(&map, tex, wgpu::TextureAspect::All).expect("readback");
        let cam = globe_camera_for_view(map.view_state()).expect("globe camera");

        assert_mixed_zoom_vector_shapes(&map);
        let swr_px = on_screen(&map, &cam, swr());

        // Exact blue circle at SWR.
        let (blue_cnt, blue_ctr) =
            count_channel_dominant_pixels(&pixels, (swr_px.x, swr_px.y), 16, |r, g, b| {
                b > 180 && r < 40 && g < 80
            });
        let (bx, by) = blue_ctr.expect("missing active waypoint circle at SWR");
        let blue_err = (bx - swr_px.x).hypot(by - swr_px.y);
        assert!(
            blue_cnt >= 30 && blue_err <= 2.5,
            "waypoint circle at SWR inaccurate: cnt={blue_cnt} err={blue_err:.2} px"
        );

        // Exact red route leg emerging from SWR toward KTRK.
        let ktrk_px = on_screen(&map, &cam, ktrk());
        let mid_px = (0.5 * (swr_px.x + ktrk_px.x), 0.5 * (swr_px.y + ktrk_px.y));
        let (red_cnt, _) = count_channel_dominant_pixels(&pixels, mid_px, 16, |r, g, b| {
            r > 180 && g < 80 && b < 40
        });
        assert!(red_cnt >= 10, "missing exact route leg near midpoint");

        // Zero quantized z0 ghost circles or ghost route lines around SWR's z12 tile corner.
        let ghost_px = on_screen(&map, &cam, quantized_z0_latlon(swr()));
        assert!(
            (ghost_px.x - swr_px.x).hypot(ghost_px.y - swr_px.y) > 40.0,
            "ghost corner too close to SWR to distinguish"
        );
        let (ghost_cnt, _) =
            count_channel_dominant_pixels(&pixels, (ghost_px.x, ghost_px.y), 16, |r, _g, b| {
                (b > 180 && r < 40) || (r > 180 && b < 40)
            });
        assert_eq!(
            ghost_cnt, 0,
            "z0 quantized ghost circle or route line bled into foreground at ({:.1},{:.1})",
            ghost_px.x, ghost_px.y
        );

        // Foreground VFR sectional around SWR must load HD zoom >= 11 (green >= 220).
        let (hd_cnt, _) =
            count_channel_dominant_pixels(&pixels, (swr_px.x - 36.0, swr_px.y), 16, |r, g, b| {
                g >= 210 && r < 40 && b < 40
            });
        assert!(
            hd_cnt >= 50,
            "expected HD z>=11 sectional near SWR, found only {hd_cnt} HD pixels"
        );
    });
}
