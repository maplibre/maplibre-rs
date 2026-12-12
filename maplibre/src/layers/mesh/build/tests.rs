//! Unit tests for MLT v2 3D landmark mesh normal computation, crease splitting, and m-value coloring.

use geo_types::{Geometry, MultiPoint, Point};
use mlt_core::{
    encoder::{EncoderConfig, Network, Profile, WireVersion},
    Decoder, HeightMode, MValue, MValueScope, Parser, PropKind, TileLayer, ZAxis, ZStep,
};

use super::build_mesh_layer;
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::vector_tile::mlt::v2::{decode_mlt_layer, DecodedMltLayer},
    render::resource::vertex_buffer::mesh_vertex::decode_octahedral_normal,
    style::layer::StyleLayer,
};

fn cfg_v2() -> EncoderConfig {
    EncoderConfig::from_profile(Profile::Native(Network::Cellular4G))
        .with_wire_version(WireVersion::V02)
}

fn decode_mesh(bytes: &[u8]) -> crate::io::vector_tile::mlt::mesh::DecodedMeshLayer<'_> {
    let layers = Parser::default().parse_layers(bytes).expect("parse layers");
    let mut decoder = Decoder::default();
    let Some(DecodedMltLayer::Mesh(mesh)) =
        decode_mlt_layer(layers.into_iter().next().expect("layer"), &mut decoder)
            .expect("decode mesh")
    else {
        panic!("expected mesh layer");
    };
    mesh
}

fn style_layer_from_json(json: serde_json::Value) -> StyleLayer {
    serde_json::from_value(json).expect("valid mesh style layer")
}

#[test]
fn sharp_box_splits_corners_and_matches_extrusion_light_map_axes() {
    let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
    builder
        .set_meshes(ZAxis {
            step: ZStep::new(0).expect("1m step"),
            mode: HeightMode::RelativeToGround,
        })
        .expect("set_meshes");
    let part_col = builder
        .add_scoped_m_value("part", PropKind::Str, MValueScope::Triangle)
        .expect("part mvalue");
    let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(1000_i32, 2000_i32), // 0: SW bottom
        Point::new(2000, 2000),         // 1: SE bottom
        Point::new(2000, 1000),         // 2: NE bottom
        Point::new(1000, 1000),         // 3: NW bottom
        Point::new(1000, 2000),         // 4: SW top
        Point::new(2000, 2000),         // 5: SE top
        Point::new(2000, 1000),         // 6: NE top
        Point::new(1000, 1000),         // 7: NW top
    ])));
    f.z(vec![0, 0, 0, 0, 100, 100, 100, 100])
        .expect("z")
        .triangles(vec![
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
        ])
        .expect("tris")
        .m_value(
            part_col,
            MValue::Str(Some(vec![
                "roof".into(),
                "roof".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
            ])),
        )
        .expect("part");
    f.finish().expect("finish");
    let bytes = builder.finish().encode(cfg_v2()).expect("encode");

    let decoded = decode_mesh(&bytes);
    let style = style_layer_from_json(serde_json::json!({
        "id": "landmarks-3d",
        "type": "mesh",
        "source": "v",
        "source-layer": "landmarks",
        "paint": {
            "mesh-color": [
                "match", ["get", "part"],
                "roof", "#ff0000",
                "wall", "#0000ff",
                "#888888"
            ]
        }
    }));
    let coords = WorldTileCoords {
        x: 16384,
        y: 10896,
        z: ZoomLevel::new(15),
    };
    let payload = build_mesh_layer(&decoded, coords, &style, 15.0, None)
        .expect("build ok")
        .expect("non-empty payload");

    assert_eq!(payload.features.len(), 1);
    assert_eq!(payload.buffer.usable_indices, 18);
    assert_eq!(payload.buffer.vertices.len(), 12);

    // Edgebreaker triangle trees may permute triangle order while permuting triangle m-values
    // in lockstep; classify all 6 emitted triangles by normal and verify exact face-to-color match.
    let (mut roof_tris, mut south_tris, mut east_tris) = (0_usize, 0_usize, 0_usize);
    for tri in payload.buffer.indices.as_chunks::<3>().0 {
        let v0 = tri[0] as usize;
        let n = decode_octahedral_normal(payload.buffer.vertices[v0].normal_oct);
        let c = payload.vertex_colors[v0].color;
        if n[2] > 0.99 {
            roof_tris += 1;
            assert_eq!(c, [255, 0, 0, 255], "roof triangles must stay red");
        } else if n[1] > 0.99 {
            south_tris += 1;
            assert_eq!(c, [0, 0, 255, 255], "south wall triangles must stay blue");
        } else if n[0] > 0.99 {
            east_tris += 1;
            assert_eq!(c, [0, 0, 255, 255], "east wall triangles must stay blue");
        } else {
            panic!("unexpected box face normal {n:?}");
        }
    }
    assert_eq!((roof_tris, south_tris, east_tris), (2, 2, 2));
}

#[test]
fn gentle_curve_below_crease_angle_shares_smooth_vertices() {
    let mut builder = TileLayer::builder("curved", 4096).expect("builder");
    builder
        .set_meshes(ZAxis {
            step: ZStep::new(0).expect("1m step"),
            mode: HeightMode::Absolute,
        })
        .expect("set_meshes");
    let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(1000_i32, 2000_i32),
        Point::new(2000, 2000),
        Point::new(2000, 1000),
        Point::new(1000, 1000),
        Point::new(3000, 2000),
        Point::new(3000, 1000),
    ])));
    f.z(vec![0, 40, 40, 0, 0, 0])
        .expect("z")
        .triangles(vec![[0, 1, 2], [0, 2, 3], [1, 4, 5], [1, 5, 2]])
        .expect("tris");
    f.finish().expect("finish");
    let bytes = builder.finish().encode(cfg_v2()).expect("encode");

    let decoded = decode_mesh(&bytes);
    let style = style_layer_from_json(serde_json::json!({
        "id": "curved-3d",
        "type": "mesh",
        "source": "v",
        "source-layer": "curved",
        "paint": { "mesh-color": "#ffffff" }
    }));
    let coords = WorldTileCoords {
        x: 16384,
        y: 16384,
        z: ZoomLevel::new(15),
    };
    let payload = build_mesh_layer(&decoded, coords, &style, 15.0, None)
        .expect("build ok")
        .expect("non-empty payload");

    assert_eq!(payload.buffer.vertices.len(), 6);
    let ridge_idx = payload.buffer.indices[1] as usize;
    let ridge_n = decode_octahedral_normal(payload.buffer.vertices[ridge_idx].normal_oct);
    assert!(
        ridge_n[2] > 0.995 && ridge_n[0].abs() < 0.05,
        "ridge normal should average smoothly to +Z, got {ridge_n:?}"
    );
}

#[test]
fn color_m_value_overrides_part_palette_with_coalesce() {
    let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
    builder
        .set_meshes(ZAxis {
            step: ZStep::new(0).expect("1m step"),
            mode: HeightMode::Absolute,
        })
        .expect("set_meshes");
    let part_col = builder
        .add_scoped_m_value("part", PropKind::Str, MValueScope::Triangle)
        .expect("part");
    let color_col = builder
        .add_scoped_m_value("color", PropKind::Str, MValueScope::Triangle)
        .expect("color");
    let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(1000_i32, 2000_i32),
        Point::new(2000, 2000),
        Point::new(2000, 1000),
        Point::new(1000, 1000),
    ])));
    f.z(vec![10, 10, 10, 10])
        .expect("z")
        .triangles(vec![[0, 1, 2], [0, 2, 3]])
        .expect("tris")
        .m_value(
            part_col,
            MValue::Str(Some(vec!["roof".into(), "roof".into()])),
        )
        .expect("part")
        .m_value(
            color_col,
            MValue::Str(Some(vec!["#00ff00".into(), "".into()])),
        )
        .expect("color");
    f.finish().expect("finish");
    let bytes = builder.finish().encode(cfg_v2()).expect("encode");

    let decoded = decode_mesh(&bytes);
    let style = style_layer_from_json(serde_json::json!({
        "id": "landmarks-3d",
        "type": "mesh",
        "source": "v",
        "source-layer": "landmarks",
        "paint": {
            "mesh-color": [
                "to-color",
                ["get", "color"],
                ["match", ["get", "part"], "roof", "#ff0000", "#cccccc"]
            ]
        }
    }));
    let payload = build_mesh_layer(
        &decoded,
        WorldTileCoords {
            x: 0,
            y: 0,
            z: ZoomLevel::new(0),
        },
        &style,
        14.0,
        None,
    )
    .expect("ok")
    .expect("payload");

    assert_eq!(payload.buffer.vertices.len(), 6);
    let mut colors: Vec<[u8; 4]> = payload
        .buffer
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|tri| payload.vertex_colors[tri[0] as usize].color)
        .collect();
    colors.sort_unstable();
    assert_eq!(colors, vec![[0, 255, 0, 255], [255, 0, 0, 255]]);
}

#[cfg(not(target_arch = "wasm32"))]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn prop_arbitrary_triangle_meshes_produce_finite_unit_normals_and_valid_indices(
            dx1 in 10_i32..1500,
            dy1 in -1500_i32..1500,
            dx2 in -1500_i32..1500,
            dy2 in 10_i32..1500,
            z0 in -50_i32..200,
            z1 in -50_i32..200,
            z2 in -50_i32..200,
            z3 in -50_i32..200,
        ) {
            // Skip near-collinear degenerate triangles so both triangles have nonzero area.
            let cross = i64::from(dx1) * i64::from(dy2) - i64::from(dy1) * i64::from(dx2);
            prop_assume!(cross.abs() > 100);

            let mut builder = TileLayer::builder("prop_mesh", 4096).expect("builder");
            builder
                .set_meshes(ZAxis {
                    step: ZStep::new(0).expect("1m"),
                    mode: HeightMode::Absolute,
                })
                .expect("meshes");
            let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
                Point::new(1000, 1000),
                Point::new(1000 + dx1, 1000 + dy1),
                Point::new(1000 + dx2, 1000 + dy2),
                Point::new(1000 + dx1 + dx2, 1000 + dy1 + dy2),
            ])));
            f.z(vec![z0, z1, z2, z3])
                .expect("z")
                .triangles(vec![[0, 1, 2], [1, 3, 2]])
                .expect("tris");
            f.finish().expect("finish");
            let bytes = builder.finish().encode(cfg_v2()).expect("encode");

            let decoded = decode_mesh(&bytes);
            let style = style_layer_from_json(serde_json::json!({
                "id": "prop-3d",
                "type": "mesh",
                "source": "v",
                "source-layer": "prop_mesh",
                "paint": { "mesh-color": "#4488cc" }
            }));
            let payload = build_mesh_layer(
                &decoded,
                WorldTileCoords { x: 16384, y: 16384, z: ZoomLevel::new(15) },
                &style,
                15.0,
                None,
            )
            .expect("build ok")
            .expect("non-empty payload");

            let v_len = payload.buffer.vertices.len();
            prop_assert_eq!(payload.vertex_colors.len(), v_len);
            prop_assert_eq!(payload.buffer.usable_indices, 6);
            for &idx in &payload.buffer.indices {
                prop_assert!((idx as usize) < v_len);
            }
            for v in &payload.buffer.vertices {
                prop_assert!(v.position[0].is_finite() && v.position[1].is_finite() && v.elevation.is_finite());
                let n = decode_octahedral_normal(v.normal_oct);
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                prop_assert!((len - 1.0).abs() < 0.01, "non-unit normal {n:?}");
            }
            prop_assert_eq!(payload.features.len(), 1);
            prop_assert_eq!(payload.features[0].index_range.clone(), 0..6);
        }
    }
}
