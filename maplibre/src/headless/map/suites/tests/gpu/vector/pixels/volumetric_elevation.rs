//! GPU pixel tests for standard per-feature `fill-extrusion-opacity` and fragment
//! `["elevation"]` color ramps in `fill-extrusion-color`.

use super::read_blocking;
use crate::{
    headless::{
        create_headless_renderer,
        map::{HeadlessMap, ProcessedLayers},
    },
    map::RenderPlugin,
    projection::ProjectionType,
    style::Style,
};

const CENTER: [f64; 2] = [0.044, 0.044];

async fn build_extrusion_map(
    mut style: Style,
    geojson: &serde_json::Value,
    projection: ProjectionType,
) -> HeadlessMap {
    for (index, layer) in style.layers.iter_mut().enumerate() {
        layer.index = index as u32;
    }
    let vector_layers = style.layers[1..].to_vec();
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
                "buildings",
                vector_layers.clone(),
                coords,
                projection.clone(),
            )
            .expect("geojson tessellation");
        processed.append(&mut tile);
    }
    map.render_frames_with_terrain(processed, Vec::new(), Vec::new(), 16)
        .expect("frames");
    map
}

#[test]
fn standard_extrusion_per_feature_zero_opacity_does_not_occlude_behind_geometry() {
    futures::executor::block_on(async {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "pitch": 0.0,
            "sources": {
                "buildings": {"type": "vector", "tiles": ["offline://buildings"]}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "rgb(112, 0, 0)"}},
                {
                    "id": "ext",
                    "type": "fill-extrusion",
                    "source": "buildings",
                    "source-layer": "buildings",
                    "paint": {
                        "fill-extrusion-color": ["get", "color"],
                        "fill-extrusion-opacity": ["case", ["==", ["id"], 1], 0.0, 1.0],
                        "fill-extrusion-height": ["get", "height"],
                        "fill-extrusion-base": 0.0
                    }
                }
            ]
        }))
        .expect("style");
        let geojson = serde_json::json!({
            "type": "FeatureCollection",
            "features": [
                {
                    "type": "Feature",
                    "id": 1,
                    "properties": {"height": 80.0, "color": "rgb(255, 0, 0)"},
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[[0.020, 0.020], [0.068, 0.020], [0.068, 0.068], [0.020, 0.068], [0.020, 0.020]]]
                    }
                },
                {
                    "type": "Feature",
                    "id": 2,
                    "properties": {"height": 20.0, "color": "rgb(0, 255, 0)"},
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[[0.020, 0.020], [0.068, 0.020], [0.068, 0.068], [0.020, 0.068], [0.020, 0.020]]]
                    }
                }
            ]
        });
        let map = build_extrusion_map(style, &geojson, ProjectionType::Mercator).await;
        let pixels = read_blocking(&map);
        let red_count = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 160 && p[1] < 60)
            .count();
        let offset = (32 * 64 + 32) * 4;
        let center = [
            pixels.get(offset).copied().unwrap_or(0),
            pixels.get(offset + 1).copied().unwrap_or(0),
            pixels.get(offset + 2).copied().unwrap_or(0),
            pixels.get(offset + 3).copied().unwrap_or(0),
        ];
        assert!(
            center[1] > 160 && center[0] < 60 && red_count == 0,
            "zero-opacity tall extrusion must not occlude opaque green building behind it: center={center:?}, red={red_count}"
        );
    })
}

#[test]
fn elevation_color_extrusion_shades_wall_gradient_by_fragment_elevation() {
    futures::executor::block_on(async {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "center": CENTER,
            "zoom": 13.0,
            "pitch": 60.0,
            "sources": {
                "buildings": {"type": "vector", "tiles": ["offline://buildings"]}
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "rgb(0, 0, 0)"}},
                {
                    "id": "ext",
                    "type": "fill-extrusion",
                    "source": "buildings",
                    "source-layer": "buildings",
                    "paint": {
                        "fill-extrusion-color": [
                            "interpolate",
                            ["linear"],
                            ["elevation"],
                            0.0,
                            "rgb(0, 0, 255)",
                            80.0,
                            "rgb(255, 0, 0)"
                        ],
                        "fill-extrusion-height": 80.0,
                        "fill-extrusion-base": 0.0,
                        "fill-extrusion-vertical-gradient": false
                    }
                }
            ]
        }))
        .expect("style");
        let geojson = serde_json::json!({
            "type": "Feature",
            "properties": {},
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[0.038, 0.044], [0.050, 0.044], [0.050, 0.052], [0.038, 0.052], [0.038, 0.044]]]
            }
        });
        let map = build_extrusion_map(style, &geojson, ProjectionType::Mercator).await;
        let pixels = read_blocking(&map);
        let chunks = pixels.as_chunks::<4>().0;
        let blue_wall = chunks
            .iter()
            .filter(|p| p[2] > 100 && p[2] > p[0].saturating_add(70))
            .count();
        let red_top = chunks
            .iter()
            .filter(|p| p[0] > 100 && p[0] > p[2].saturating_add(70))
            .count();
        assert!(
            blue_wall > 10 && red_top > 10,
            "expected elevation ramp from blue bottom to red top on extruded wall: blue={blue_wall}, red={red_top}"
        );
    })
}
