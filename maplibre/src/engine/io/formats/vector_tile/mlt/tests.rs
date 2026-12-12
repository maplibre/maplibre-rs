use geo_types::{Coord, Geometry, MultiPoint, Point};
use mlt_core::{
    encoder::{EncoderConfig, Network, Profile, WireVersion},
    Decoder, HeightMode, MValue, MValueScope, Parser, PropKind, PropValue, TileLayer, ZAxis, ZStep,
};

use super::{
    mesh::MeshMValueScope,
    v2::{decode_mlt_layer, DecodedMltLayer},
};
use crate::{
    io::vector_tile::{mlt_index::visit_mlt_features, MeshHeightMode},
    style::{expression::Value, filter::GeometryType},
};

fn cfg_v2() -> EncoderConfig {
    EncoderConfig::from_profile(Profile::Native(Network::Cellular4G))
        .with_wire_version(WireVersion::V02)
}

fn encode_pyramid_and_wall_mesh_tile(mode: HeightMode, extent: u32) -> Vec<u8> {
    let mut b = TileLayer::builder("landmarks", extent).expect("builder");
    b.set_meshes(ZAxis {
        step: ZStep::new(-2).expect("1cm step"),
        mode,
    })
    .expect("set_meshes");
    let name_col = b.add_property("name", PropKind::Str).expect("name prop");
    let shade_col = b
        .add_scoped_m_value("shade", PropKind::U8, MValueScope::Vertex)
        .expect("shade mvalue");
    let part_col = b
        .add_scoped_m_value("part", PropKind::Str, MValueScope::Triangle)
        .expect("part mvalue");

    // Feature 0: pyramid roof (5 verts, 4 tris) with negative foundation z (-250 cm = -2.5 m)
    // and out-of-extent x coordinate (-200..4300) to verify unclipped handling.
    let f0_pts = MultiPoint::new(vec![
        Point::new(-200, 100),
        Point::new(4300, 100),
        Point::new(4300, 300),
        Point::new(-200, 300),
        Point::new(2050, 200),
    ]);
    let mut f0 = b.feature(Geometry::MultiPoint(f0_pts));
    f0.id(Some(42))
        .property(name_col, PropValue::Str(Some("Stadion".into())))
        .expect("f0 name")
        .z(vec![-250, -250, -250, -250, 1500])
        .expect("f0 z")
        .triangles(vec![[3, 2, 4], [2, 1, 4], [1, 0, 4], [0, 3, 4]])
        .expect("f0 tris")
        .m_value(shade_col, MValue::U8(Some(vec![200, 200, 200, 200, 255])))
        .expect("f0 shade")
        .m_value(
            part_col,
            MValue::Str(Some(vec![
                "roof".into(),
                "roof".into(),
                "roof".into(),
                "roof".into(),
            ])),
        )
        .expect("f0 part");
    f0.finish().expect("finish f0");

    // Feature 1: wall (4 verts, 2 tris), shade is null at feature level, part = "wall".
    let f1_pts = MultiPoint::new(vec![
        Point::new(500, 300),
        Point::new(700, 300),
        Point::new(700, 300),
        Point::new(500, 300),
    ]);
    let mut f1 = b.feature(Geometry::MultiPoint(f1_pts));
    f1.id(Some(99))
        .property(name_col, PropValue::Str(Some("Tower".into())))
        .expect("f1 name")
        .z(vec![0, 0, 1000, 1000])
        .expect("f1 z")
        .triangles(vec![[0, 1, 2], [0, 2, 3]])
        .expect("f1 tris")
        .m_value(
            part_col,
            MValue::Str(Some(vec!["wall".into(), "wall".into()])),
        )
        .expect("f1 part");
    f1.finish().expect("finish f1");

    // Feature 2: empty 0-vertex mesh feature (allowed by spec).
    let mut f2 = b.feature(Geometry::MultiPoint(MultiPoint::new(Vec::new())));
    f2.id(Some(100))
        .triangles(Vec::new())
        .expect("f2 empty tris");
    f2.finish().expect("finish f2");

    b.finish().encode(cfg_v2()).expect("encode v2 mesh")
}

#[test]
fn decodes_v2_meshes_with_z_axis_bbox_midpoint_and_scoped_m_values() {
    let bytes = encode_pyramid_and_wall_mesh_tile(HeightMode::RelativeToGround, 4096);
    assert!(super::is_valid_mlt(&bytes));

    let layers = Parser::default()
        .parse_layers(&bytes)
        .expect("parse layers");
    assert_eq!(layers.len(), 1);
    let mut decoder = Decoder::default();
    let decoded = decode_mlt_layer(layers.into_iter().next().expect("layer"), &mut decoder)
        .expect("decode v2")
        .expect("known tag");
    let DecodedMltLayer::Mesh(mesh) = decoded else {
        panic!("expected DecodedMltLayer::Mesh");
    };

    assert_eq!(mesh.name(), "landmarks");
    assert_eq!(mesh.height_mode(), MeshHeightMode::Ground);
    assert!((mesh.z_scale_meters() - 0.01).abs() < 1e-12);
    assert_eq!(mesh.feature_count(), 3);

    // Feature order may be reordered by the encoder; locate each feature by ID.
    let find_feat = |id: u64| {
        mesh.ids()
            .iter()
            .position(|&candidate| candidate == Some(id))
            .expect("feature id present")
    };
    let f0 = find_feat(42);
    let f1 = find_feat(99);
    let f2 = find_feat(100);

    // Feature 0: exact bbox midpoint of x in [-200, 4300], y in [100, 300] => (2050, 200).
    assert_eq!(mesh.feature_bbox_center(f0), Some([2050.0, 200.0]));
    assert_eq!(mesh.feature_triangles(f0).expect("f0 tris").len(), 4);
    assert_eq!(
        mesh.base_props()[f0].get("name"),
        Some(&Value::String("Stadion".to_owned()))
    );

    // Verify z scaling includes negative foundation (-2.5 m) and peak (+15.0 m).
    let v_range = mesh.vertex_range(f0).expect("f0 range");
    let zs: Vec<f32> = v_range
        .clone()
        .map(|idx| mesh.vertex_pos_meters(idx).expect("pos").1)
        .collect();
    assert!(zs.iter().any(|&z| (z - (-2.5)).abs() < 1e-4));
    assert!(zs.iter().any(|&z| (z - 15.0).abs() < 1e-4));

    // Verify vertex-scoped `shade` is present on feature 0 (5 values) and null on feature 1.
    let shade_idx = mesh
        .m_values()
        .iter()
        .position(|c| c.name() == "shade")
        .expect("shade column");
    assert_eq!(mesh.m_value_scope(shade_idx), Some(MeshMValueScope::Vertex));
    let f0_shade = mesh.m_value_span(shade_idx, f0).expect("f0 shade present");
    assert_eq!(f0_shade.len(), 5);
    assert!(mesh.m_value_span(shade_idx, f1).is_none());

    // Verify triangle-scoped `part` holds 4 "roof" entries for f0 and 2 "wall" entries for f1.
    let part_idx = mesh
        .m_values()
        .iter()
        .position(|c| c.name() == "part")
        .expect("part column");
    assert_eq!(
        mesh.m_value_scope(part_idx),
        Some(MeshMValueScope::Triangle)
    );
    let f0_part = mesh.m_value_span(part_idx, f0).expect("f0 part");
    assert_eq!(f0_part.len(), 4);
    for elem in f0_part {
        assert_eq!(
            mesh.m_value_atom_at(part_idx, elem)
                .expect("atom")
                .to_value(),
            Value::String("roof".to_owned())
        );
    }
    let f1_part = mesh.m_value_span(part_idx, f1).expect("f1 part");
    assert_eq!(f1_part.len(), 2);
    for elem in f1_part {
        assert_eq!(
            mesh.m_value_atom_at(part_idx, elem)
                .expect("atom")
                .to_value(),
            Value::String("wall".to_owned())
        );
    }

    // Empty feature has no bbox center and zero triangles.
    assert_eq!(mesh.feature_bbox_center(f2), None);
    assert_eq!(mesh.feature_triangles(f2).expect("f2 tris").len(), 0);
}

#[test]
fn decodes_absolute_height_mode_and_non_4096_extent_scaling() {
    let bytes = encode_pyramid_and_wall_mesh_tile(HeightMode::Absolute, 8192);
    let layers = Parser::default().parse_layers(&bytes).expect("parse");
    let mut decoder = Decoder::default();
    let DecodedMltLayer::Mesh(mesh) =
        decode_mlt_layer(layers.into_iter().next().expect("layer"), &mut decoder)
            .expect("decode")
            .expect("known")
    else {
        panic!("expected mesh");
    };
    assert_eq!(mesh.height_mode(), MeshHeightMode::Absolute);
    assert!((mesh.extent_scale() - 0.5).abs() < 1e-12);
    let f0 = mesh
        .ids()
        .iter()
        .position(|&id| id == Some(42))
        .expect("f0");
    // Extent 8192 scales [-200..4300] mid 2050 -> 1025.0 and [100..300] mid 200 -> 100.0.
    assert_eq!(mesh.feature_bbox_center(f0), Some([1025.0, 100.0]));
}

#[test]
fn visits_v2_mesh_features_with_mesh_geometry_type() {
    let bytes = encode_pyramid_and_wall_mesh_tile(HeightMode::RelativeToGround, 4096);
    let mut visited = Vec::new();
    visit_mlt_features(
        &bytes,
        |name| name == "landmarks",
        |layer, id, gtype, props| {
            visited.push((layer.to_owned(), id, gtype, props.get("name").cloned()));
        },
    );
    assert_eq!(visited.len(), 3);
    assert!(visited.iter().all(|(_, _, g, _)| *g == GeometryType::Mesh));
}

#[test]
fn decodes_v2_non_mesh_layer_through_columnar_vector_path() {
    let mut b = TileLayer::builder("roads", 4096).expect("builder");
    let class_col = b.add_property("class", PropKind::Str).expect("class");
    let mut f = b.feature(Geometry::LineString(geo_types::LineString::new(vec![
        Coord { x: 0, y: 0 },
        Coord { x: 1000, y: 1000 },
    ])));
    f.id(Some(7))
        .property(class_col, PropValue::Str(Some("primary".into())))
        .expect("prop");
    f.finish().expect("finish");
    let bytes = b.finish().encode(cfg_v2()).expect("encode v2 line");

    let layers = Parser::default().parse_layers(&bytes).expect("parse");
    let mut decoder = Decoder::default();
    let decoded = decode_mlt_layer(layers.into_iter().next().expect("layer"), &mut decoder)
        .expect("decode")
        .expect("known");
    let DecodedMltLayer::Vector(col) = decoded else {
        panic!("expected non-mesh Tag02 layer to route to DecodedMltLayer::Vector");
    };
    assert_eq!(col.parsed.name(), "roads");
    assert_eq!(col.ids, vec![Some(7)]);
    assert_eq!(col.geom_types, vec![GeometryType::LineString]);
    assert_eq!(
        col.base_props[0].get("class"),
        Some(&Value::String("primary".to_owned()))
    );
}
