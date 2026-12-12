//! Headless GPU pixel tests for W3C `*-layer-blend` compositing across fill, line, and raster.

use super::read_blocking;
use crate::{
    headless::{
        create_headless_renderer,
        map::{HeadlessMap, ProcessedLayers},
    },
    map::RenderPlugin,
    projection::ProjectionType,
    style::{layer::LayerBlend, Style},
};

const CENTER: [f64; 2] = [0.044, 0.044];

const ALL_BLENDS: [(&str, LayerBlend); 17] = [
    ("normal", LayerBlend::Normal),
    ("multiply", LayerBlend::Multiply),
    ("screen", LayerBlend::Screen),
    ("overlay", LayerBlend::Overlay),
    ("darken", LayerBlend::Darken),
    ("lighten", LayerBlend::Lighten),
    ("color-dodge", LayerBlend::ColorDodge),
    ("color-burn", LayerBlend::ColorBurn),
    ("hard-light", LayerBlend::HardLight),
    ("soft-light", LayerBlend::SoftLight),
    ("difference", LayerBlend::Difference),
    ("exclusion", LayerBlend::Exclusion),
    ("hue", LayerBlend::Hue),
    ("saturation", LayerBlend::Saturation),
    ("color", LayerBlend::Color),
    ("luminosity", LayerBlend::Luminosity),
    ("plus-lighter", LayerBlend::PlusLighter),
];

fn lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn clip_color(mut c: [f64; 3]) -> [f64; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 {
        let denom = (l - n).max(1e-6);
        for ch in &mut c {
            *ch = l + (*ch - l) * l / denom;
        }
    }
    if x > 1.0 {
        let denom = (x - l).max(1e-6);
        for ch in &mut c {
            *ch = l + (*ch - l) * (1.0 - l) / denom;
        }
    }
    c
}

fn set_lum(c: [f64; 3], l: f64) -> [f64; 3] {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn sat(c: [f64; 3]) -> f64 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if x > n {
        c.map(|v| (v - n) * s / (x - n))
    } else {
        [0.0; 3]
    }
}

fn blend_channel(cs: f64, cb: f64, blend: LayerBlend) -> f64 {
    match blend {
        LayerBlend::Normal => cs,
        LayerBlend::Multiply => cs * cb,
        LayerBlend::Screen => cs + cb - cs * cb,
        LayerBlend::Overlay => {
            if cb <= 0.5 {
                2.0 * cs * cb
            } else {
                1.0 - 2.0 * (1.0 - cs) * (1.0 - cb)
            }
        }
        LayerBlend::Darken => cs.min(cb),
        LayerBlend::Lighten => cs.max(cb),
        LayerBlend::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                1.0_f64.min(cb / (1.0 - cs))
            }
        }
        LayerBlend::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - 1.0_f64.min((1.0 - cb) / cs)
            }
        }
        LayerBlend::HardLight => {
            if cs <= 0.5 {
                2.0 * cs * cb
            } else {
                1.0 - 2.0 * (1.0 - cs) * (1.0 - cb)
            }
        }
        LayerBlend::SoftLight => {
            let d = if cb <= 0.25 {
                ((16.0 * cb - 12.0) * cb + 4.0) * cb
            } else {
                cb.sqrt()
            };
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        LayerBlend::Difference => (cs - cb).abs(),
        LayerBlend::Exclusion => cs + cb - 2.0 * cs * cb,
        _ => cs,
    }
}

fn expected_composite(src_rgba: [f64; 4], dst_rgba: [f64; 4], blend: LayerBlend) -> [u8; 4] {
    let cs = [src_rgba[0], src_rgba[1], src_rgba[2]];
    let cb = [dst_rgba[0], dst_rgba[1], dst_rgba[2]];
    let sa = src_rgba[3];
    let da = dst_rgba[3];
    if blend == LayerBlend::PlusLighter {
        return [
            ((cs[0] * sa + cb[0] * da).clamp(0.0, 1.0) * 255.0).round() as u8,
            ((cs[1] * sa + cb[1] * da).clamp(0.0, 1.0) * 255.0).round() as u8,
            ((cs[2] * sa + cb[2] * da).clamp(0.0, 1.0) * 255.0).round() as u8,
            ((sa + da).clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
    }
    let blended = match blend {
        LayerBlend::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        LayerBlend::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        LayerBlend::Color => set_lum(cs, lum(cb)),
        LayerBlend::Luminosity => set_lum(cb, lum(cs)),
        _ => [
            blend_channel(cs[0], cb[0], blend),
            blend_channel(cs[1], cb[1], blend),
            blend_channel(cs[2], cb[2], blend),
        ],
    };
    let ao = (sa + da * (1.0 - sa)).clamp(0.0, 1.0);
    let mut out = [0_u8; 4];
    for (idx, (&s_ch, (&b_ch, &bl))) in cs.iter().zip(cb.iter().zip(blended.iter())).enumerate() {
        let premul = (1.0 - da) * sa * s_ch + (1.0 - sa) * da * b_ch + sa * da * bl;
        if let Some(slot) = out.get_mut(idx) {
            *slot = (premul.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out[3] = (ao * 255.0).round() as u8;
    out
}

fn center_pixel(pixels: &[u8]) -> [u8; 4] {
    let offset = (32 * 64 + 32) * 4;
    [
        pixels.get(offset).copied().unwrap_or(0),
        pixels.get(offset + 1).copied().unwrap_or(0),
        pixels.get(offset + 2).copied().unwrap_or(0),
        pixels.get(offset + 3).copied().unwrap_or(0),
    ]
}

async fn render_geojson_blend_map(mut style: Style, geojson: &serde_json::Value) -> HeadlessMap {
    for (index, layer) in style.layers.iter_mut().enumerate() {
        layer.index = index as u32;
    }
    let vector_layers = style.layers.get(1..).unwrap_or(&[]).to_vec();
    let (kernel, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("headless renderer");
    let mut map = HeadlessMap::new(
        style,
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(crate::background::BackgroundPlugin),
            Box::new(crate::vector::VectorPlugin::<
                crate::vector::DefaultVectorTransferables,
            >::default()),
            Box::new(
                crate::headless::HeadlessPlugin::new(false)
                    .preserve_tile_sources()
                    .retain_supplied_tiles(),
            ),
        ],
    )
    .expect("headless map");
    let mut processed = ProcessedLayers::default();
    for coords in map.required_tile_coords().expect("view tiles") {
        let mut tile = map
            .process_geojson(
                geojson,
                "shapes",
                vector_layers.clone(),
                coords,
                ProjectionType::Mercator,
            )
            .expect("geojson tessellation");
        processed.append(&mut tile);
    }
    map.render_frames_with_terrain(processed, Vec::new(), Vec::new(), 8)
        .expect("frames");
    map
}

#[test]
fn fill_layer_blend_matches_w3c_all_17_modes() {
    let polygon = serde_json::json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "properties": {},
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[0.015, 0.015], [0.073, 0.015], [0.073, 0.073], [0.015, 0.073], [0.015, 0.015]]]
            }
        }]
    });
    let dst = [64.0 / 255.0, 160.0 / 255.0, 224.0 / 255.0, 1.0];
    let src = [204.0 / 255.0, 102.0 / 255.0, 51.0 / 255.0, 0.75];

    futures::executor::block_on(async {
        for (name, blend) in ALL_BLENDS {
            let style: Style = serde_json::from_value(serde_json::json!({
                "version": 8,
                "center": CENTER,
                "zoom": 13.0,
                "sources": { "shapes": { "type": "vector", "tiles": ["offline://shapes"] } },
                "layers": [
                    { "id": "bg", "type": "background", "paint": { "background-color": "rgb(64, 160, 224)" } },
                    {
                        "id": "poly",
                        "type": "fill",
                        "source": "shapes",
                        "source-layer": "shapes",
                        "paint": {
                            "fill-color": "rgb(204, 102, 51)",
                            "fill-opacity": 0.75,
                            "fill-antialias": false,
                            "fill-layer-blend": name
                        }
                    }
                ]
            }))
            .expect("blend style");
            let map = render_geojson_blend_map(style, &polygon).await;
            let got = center_pixel(&read_blocking(&map));
            let want = expected_composite(src, dst, blend);
            for ch in 0..4 {
                let diff = got[ch].abs_diff(want[ch]);
                assert!(
                    diff <= 3,
                    "{name} channel {ch}: got {got:?}, expected {want:?}"
                );
            }
        }
    });
}

#[test]
fn fill_layer_blend_isolates_overlapping_features_in_same_layer() {
    let overlapping = serde_json::json!({
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "properties": {},
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[[0.015, 0.015], [0.073, 0.015], [0.073, 0.073], [0.015, 0.073], [0.015, 0.015]]]
                }
            },
            {
                "type": "Feature",
                "properties": {},
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[[0.020, 0.020], [0.068, 0.020], [0.068, 0.068], [0.020, 0.068], [0.020, 0.020]]]
                }
            }
        ]
    });

    futures::executor::block_on(async {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "sources": { "shapes": { "type": "vector", "tiles": ["offline://shapes"] } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "rgb(200, 200, 200)" } },
                {
                    "id": "poly",
                    "type": "fill",
                    "source": "shapes",
                    "source-layer": "shapes",
                    "paint": {
                        "fill-color": "rgb(100, 100, 100)",
                        "fill-opacity": 0.5,
                        "fill-antialias": false,
                        "fill-layer-blend": "multiply"
                    }
                }
            ]
        }))
        .expect("isolated style");
        let map = render_geojson_blend_map(style, &overlapping).await;
        let got = center_pixel(&read_blocking(&map));
        // Inside the isolated layer, two overlapping rgb(100,100,100) @ 0.5 features composite via
        // source-over to alpha = 0.75, premul color = 100/255 * 0.75 (straight gray = 100/255),
        // then multiply ONCE against backdrop 200/255.
        let want = expected_composite(
            [100.0 / 255.0, 100.0 / 255.0, 100.0 / 255.0, 0.75],
            [200.0 / 255.0, 200.0 / 255.0, 200.0 / 255.0, 1.0],
            LayerBlend::Multiply,
        );
        for ch in 0..3 {
            let diff = got[ch].abs_diff(want[ch]);
            assert!(
                diff <= 3,
                "isolated multiply ch {ch}: got {got:?}, want {want:?}"
            );
        }
    });
}

#[test]
fn line_layer_blend_difference_inverts_backdrop() {
    let line = serde_json::json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "properties": {},
            "geometry": {
                "type": "LineString",
                "coordinates": [[0.015, 0.044], [0.073, 0.044]]
            }
        }]
    });
    futures::executor::block_on(async {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "sources": { "shapes": { "type": "vector", "tiles": ["offline://shapes"] } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "rgb(60, 140, 220)" } },
                {
                    "id": "line",
                    "type": "line",
                    "source": "shapes",
                    "source-layer": "shapes",
                    "paint": {
                        "line-color": "rgb(255, 255, 255)",
                        "line-width": 24.0,
                        "line-layer-blend": "difference"
                    }
                }
            ]
        }))
        .expect("line blend style");
        let map = render_geojson_blend_map(style, &line).await;
        let got = center_pixel(&read_blocking(&map));
        assert!(
            got[0].abs_diff(195) <= 3 && got[1].abs_diff(115) <= 3 && got[2].abs_diff(35) <= 3,
            "expected inverted difference ~(195, 115, 35), got {got:?}"
        );
    });
}

#[cfg(feature = "raster")]
#[test]
fn raster_layer_blend_multiply_modulates_backdrop() {
    use image::{Rgba, RgbaImage};

    use crate::raster::{AvailableRasterLayerData, DefaultRasterTransferables, RasterPlugin};

    futures::executor::block_on(async {
        let mut style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "sources": {
                "ras": { "type": "raster", "tiles": ["offline://ras/{z}/{x}/{y}.png"], "tileSize": 256 }
            },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "rgb(200, 100, 50)" } },
                {
                    "id": "ras-layer",
                    "type": "raster",
                    "source": "ras",
                    "paint": { "raster-layer-blend": "multiply" }
                }
            ]
        }))
        .expect("raster blend style");
        for (index, layer) in style.layers.iter_mut().enumerate() {
            layer.index = index as u32;
        }
        let (kernel, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("headless renderer");
        let mut map = HeadlessMap::new(
            style,
            renderer,
            kernel,
            vec![
                Box::new(RenderPlugin),
                Box::new(crate::background::BackgroundPlugin),
                Box::new(RasterPlugin::<DefaultRasterTransferables>::default()),
                Box::new(
                    crate::headless::HeadlessPlugin::new(false)
                        .preserve_tile_sources()
                        .retain_supplied_tiles(),
                ),
            ],
        )
        .expect("headless map");
        let coords = map.required_tile_coords().expect("view tiles");
        let raster = coords
            .into_iter()
            .map(|c| AvailableRasterLayerData {
                coords: c,
                source: "ras".into(),
                image: RgbaImage::from_pixel(16, 16, Rgba([128, 255, 128, 255])),
            })
            .collect();
        map.render_frames_with_terrain(ProcessedLayers::default(), raster, Vec::new(), 4)
            .expect("frames");
        let got = center_pixel(&read_blocking(&map));
        assert!(
            got[0].abs_diff(100) <= 3 && got[1].abs_diff(100) <= 3 && got[2].abs_diff(25) <= 3,
            "expected raster multiply ~(100, 100, 25), got {got:?}"
        );
    });
}

#[test]
fn normal_style_allocates_zero_layer_composite_targets() {
    let polygon = serde_json::json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "properties": {},
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[0.015, 0.015], [0.073, 0.015], [0.073, 0.073], [0.015, 0.073], [0.015, 0.015]]]
            }
        }]
    });
    futures::executor::block_on(async {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "sources": { "shapes": { "type": "vector", "tiles": ["offline://shapes"] } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "rgb(64, 160, 224)" } },
                {
                    "id": "poly",
                    "type": "fill",
                    "source": "shapes",
                    "source-layer": "shapes",
                    "paint": { "fill-color": "rgb(204, 102, 51)" }
                }
            ]
        }))
        .expect("normal style");
        let map = render_geojson_blend_map(style, &polygon).await;
        let composite = map
            .map_context
            .world
            .resources
            .get::<crate::render::layer_composite::LayerCompositeResources>()
            .expect("LayerCompositeResources registered");
        assert!(
            !composite.has_allocated_targets(),
            "normal styles must not allocate offscreen layer-blend targets"
        );
    });
}
