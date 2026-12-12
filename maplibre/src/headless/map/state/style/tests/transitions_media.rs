use serde_json::json;

use super::{center_rgba, vector_map, world_box_feature};
use crate::{
    background::BackgroundPlugin,
    headless::{create_headless_renderer, map::HeadlessMap, HeadlessPlugin},
    map::RenderPlugin,
    raster::{DefaultRasterTransferables, RasterPlugin},
    style::Style,
};

#[test]
fn video_and_canvas_sources_render_pushed_rgba_frames_and_corner_updates() {
    crate::headless::map::test_async::run_async(async {
        let full_quad = [
            [-180.0, 85.0511],
            [180.0, 85.0511],
            [180.0, -85.0511],
            [-180.0, -85.0511],
        ];
        let style: Style = serde_json::from_value(json!({
            "version": 8,
            "center": [0.0, 0.0],
            "zoom": 0.0,
            "sources": {
                "vid": {
                    "type": "video",
                    "urls": ["offline://clip.mp4"],
                    "coordinates": full_quad
                },
                "canv": {
                    "type": "canvas",
                    "canvas": "hud-canvas",
                    "animate": true,
                    "coordinates": full_quad
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
                {"id": "vid-layer", "type": "raster", "source": "vid"},
                {"id": "canv-layer", "type": "raster", "source": "canv"}
            ]
        }))
        .expect("valid media style");
        let (kernel, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("renderer");
        let mut map = HeadlessMap::new(
            style,
            renderer,
            kernel,
            vec![
                Box::new(RenderPlugin),
                Box::new(BackgroundPlugin),
                Box::new(RasterPlugin::<DefaultRasterTransferables>::default()),
                Box::new(HeadlessPlugin::new(false).preserve_tile_sources()),
            ],
        )
        .expect("headless map");

        assert!(map
            .set_video_source_frame("vid", 2, 2, &[0; 15], None)
            .is_err());
        assert!(map
            .set_video_source_frame("canv", 1, 1, &[0; 4], None)
            .is_err());
        assert!(map
            .set_canvas_source_frame("vid", 1, 1, &[0; 4], None)
            .is_err());

        let solid = |rgba: [u8; 4]| -> Vec<u8> { rgba.repeat(16) };
        map.set_video_source_frame("vid", 4, 4, &solid([255, 0, 0, 255]), None)
            .expect("red video frame");
        map.run_frame().expect("frame 1");
        map.run_frame().expect("frame 2");
        assert_eq!(center_rgba(&map), [255, 0, 0, 255]);

        map.set_video_source_frame("vid", 4, 4, &solid([0, 255, 0, 255]), None)
            .expect("green video frame");
        map.run_frame().expect("frame 3");
        assert_eq!(center_rgba(&map), [0, 255, 0, 255]);

        map.set_canvas_source_frame("canv", 4, 4, &solid([0, 0, 255, 255]), None)
            .expect("blue canvas frame");
        map.run_frame().expect("frame 4");
        assert_eq!(center_rgba(&map), [0, 0, 255, 255]);

        // Move canvas quad away from the origin so the underlying green video shows at center.
        let corner_quad = [[120.0, 70.0], [170.0, 70.0], [170.0, 30.0], [120.0, 30.0]];
        map.set_canvas_coordinates("canv", corner_quad)
            .expect("move canvas corners");
        map.run_frame().expect("frame 5");
        assert_eq!(center_rgba(&map), [0, 255, 0, 255]);
    })
}

#[test]
fn paint_transitions_and_set_style_diffing_work_in_headless_frames() {
    crate::headless::map::test_async::run_async(async {
        let mut map = vector_map(json!({
            "version": 8,
            "center": [0.0, 0.0],
            "zoom": 0.0,
            "sources": {
                "parks": {
                    "type": "geojson",
                    "data": {"type": "FeatureCollection", "features": [world_box_feature(json!({}))]}
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
                {
                    "id": "park",
                    "type": "fill",
                    "source": "parks",
                    "paint": {
                        "fill-color": "#000000",
                        "fill-color-transition": {"duration": 64}
                    }
                }
            ]
        }))
        .await;
        assert_eq!(center_rgba(&map), [0, 0, 0, 255]);
        map.mutate_style(|style| style.set_paint_property("park", "fill-color", json!("#ffffff")))
            .expect("start park fill-color transition");
        // Advance 2 headless frames (32 ms out of 64 ms): color is midway between 0 and 255.
        let step = std::time::Duration::from_millis(16);
        map.frame_input_mut().advance(step);
        map.run_frame().expect("t=16ms");
        map.frame_input_mut().advance(step);
        map.run_frame().expect("t=32ms");
        let mid = center_rgba(&map)[0];
        assert!(
            (40..=220).contains(&mid),
            "expected mid-transition gray, got {mid}"
        );
        for _ in 0..4 {
            map.frame_input_mut().advance(step);
            map.run_frame().expect("finish transition");
        }
        assert_eq!(center_rgba(&map), [255, 255, 255, 255]);

        // Whole-style replacement retaining identical `parks` GeoJSON source while recoloring `park`.
        let next_style: Style = serde_json::from_value(json!({
            "version": 8,
            "center": [0.0, 0.0],
            "zoom": 0.0,
            "sources": {
                "parks": {
                    "type": "geojson",
                    "data": {"type": "FeatureCollection", "features": [world_box_feature(json!({}))]}
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#000000"}},
                {"id": "park", "type": "fill", "source": "parks", "paint": {"fill-color": "#00ff00"}}
            ]
        }))
        .expect("next style");
        let diff = map.set_style(next_style);
        assert!(diff.updated_sources.is_empty());
        assert!(
            !diff.redraw_tiles,
            "identical parks source keeps loaded vector tiles"
        );
        map.run_frame().expect("diffed style frame");
        assert_eq!(center_rgba(&map), [0, 255, 0, 255]);
    })
}

async fn build_held_clock_fade_map() -> HeadlessMap {
    use image::{Rgba, RgbaImage};

    use crate::{
        coords::{WorldTileCoords, ZoomLevel},
        raster::AvailableRasterLayerData,
    };

    let style: Style = serde_json::from_value(json!({
        "version": 8,
        "center": [0.0, 0.0],
        "zoom": 1.0,
        "sources": {
            "ras": { "type": "raster", "tiles": ["offline://ras/{z}/{x}/{y}.png"], "tileSize": 512 }
        },
        "layers": [
            {
                "id": "bg",
                "type": "background",
                "paint": {
                    "background-color": "#000000",
                    "background-color-transition": {"duration": 200}
                }
            },
            {
                "id": "ras-layer",
                "type": "raster",
                "source": "ras",
                "paint": {
                    "raster-fade-duration": 200
                }
            }
        ]
    }))
    .expect("valid fade style");
    let (kernel, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut map = HeadlessMap::new(
        style,
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(BackgroundPlugin),
            Box::new(RasterPlugin::<DefaultRasterTransferables>::default()),
            Box::new(
                HeadlessPlugin::new(false)
                    .preserve_tile_sources()
                    .retain_supplied_tiles(),
            ),
        ],
    )
    .expect("headless map");

    let mut raster = Vec::new();
    for &(x, y, z) in &[(0, 0, 1_u8), (1, 0, 1), (0, 1, 1), (1, 1, 1)] {
        raster.push(AvailableRasterLayerData {
            coords: WorldTileCoords::from((x, y, ZoomLevel::from(z))),
            source: "ras".into(),
            image: RgbaImage::from_pixel(16, 16, Rgba([200, 40, 40, 255])),
        });
    }
    raster.push(AvailableRasterLayerData {
        coords: WorldTileCoords::from((0, 0, ZoomLevel::from(0_u8))),
        source: "ras".into(),
        image: RgbaImage::from_pixel(16, 16, Rgba([40, 40, 200, 255])),
    });
    map.render_frames_with_terrain(Default::default(), raster, Vec::new(), 3)
        .expect("initial z1 frames");
    map
}

#[test]
fn held_clock_drives_paint_and_raster_fades_deterministically() {
    crate::headless::map::test_async::run_async(async {
        use std::time::Duration;

        let mut map = build_held_clock_fade_map().await;
        map.mutate_style(|s| s.set_paint_property("bg", "background-color", json!("#ffffff")))
            .expect("start bg transition");
        map.jump_to(crate::render::view_state::CameraOptions {
            zoom: Some(0.0),
            ..Default::default()
        })
        .expect("zoom out to z0");

        // Frame 1 triggers the live raster fade at the current held timestamp.
        map.run_frame().expect("fade start frame");
        let start_bg = map
            .context()
            .style
            .layers
            .first()
            .and_then(|l| l.paint.as_ref()?.color_at(0.0))
            .expect("bg color");
        assert!(
            start_bg.color.r < 0.05,
            "expected held bg at 0%, got {start_bg:?}"
        );
        let start_opacity = map
            .context()
            .world
            .resources
            .get::<crate::raster::cross_fade::RasterCrossFade>()
            .and_then(|f| f.departing(Some("ras")).map(|d| d.opacity))
            .expect("active raster fade");
        assert!((start_opacity - 1.0).abs() < 1e-4, "got {start_opacity}");

        // Multiple frames without advancing FrameInput must NOT leak wall-clock time.
        for _ in 0..3 {
            map.run_frame().expect("held frame");
            let frozen_opacity = map
                .context()
                .world
                .resources
                .get::<crate::raster::cross_fade::RasterCrossFade>()
                .and_then(|f| f.departing(Some("ras")).map(|d| d.opacity))
                .expect("still frozen");
            assert!(
                (frozen_opacity - 1.0).abs() < 1e-4,
                "fade leaked wall-clock: {frozen_opacity}"
            );
        }

        // Advance held clock to exact midpoint (100 ms of 200 ms).
        map.frame_input_mut().advance(Duration::from_millis(100));
        map.run_frame().expect("midpoint frame");
        let mid_opacity = map
            .context()
            .world
            .resources
            .get::<crate::raster::cross_fade::RasterCrossFade>()
            .and_then(|f| f.departing(Some("ras")).map(|d| d.opacity))
            .expect("midpoint fade");
        assert!(
            (0.45..=0.55).contains(&mid_opacity),
            "expected ~0.5 opacity at 100/200ms, got {mid_opacity}"
        );
        let mid_bg = map
            .context()
            .style
            .layers
            .first()
            .and_then(|l| l.paint.as_ref()?.color_at(0.0))
            .expect("mid bg color");
        assert!(
            (0.3..=0.7).contains(&mid_bg.color.r),
            "expected mid bg transition at 100/200ms, got {mid_bg:?}"
        );

        // Advance past completion (200 ms total).
        map.frame_input_mut().advance(Duration::from_millis(100));
        map.run_frame().expect("end frame");
        let fade = map
            .context()
            .world
            .resources
            .get::<crate::raster::cross_fade::RasterCrossFade>()
            .expect("RasterCrossFade");
        assert!(!fade.has_active_timed_fade());
        assert!(fade.departing(Some("ras")).is_none());
    })
}
