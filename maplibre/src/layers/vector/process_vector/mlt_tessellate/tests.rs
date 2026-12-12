//! Unit tests for MLT v2 tessellation empty-payload semantics (M2) and malformed Tag02 skipping (M4).
#![allow(clippy::expect_used, clippy::panic)]

use std::{cell::RefCell, rc::Rc};

use geo_types::{Geometry, LineString, MultiPoint, Point, Polygon};
use mlt_core::{
    encoder::{EncoderConfig, Network, Profile, WireVersion},
    Decoder, HeightMode, Layer, MValue, MValueScope, Parser, PropKind, TileLayer, ZAxis, ZStep,
};

use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::apc::{Context, IntoMessage, Message, SendError},
    mesh::{DefaultMeshLayerTessellated, MeshLayerTessellated},
    projection::ProjectionType,
    style::layer::StyleLayer,
    vector::{
        mlt::v2::decode_mlt_layer,
        process_vector::{
            process_vector_tile_with_assets, ProcessVectorContext, VectorTileRequest,
        },
        transferables::{DefaultLayerTessellated, LayerTessellated},
        DefaultVectorTransferables,
    },
};

#[derive(Default)]
struct CollectingContext(Rc<RefCell<Vec<Message>>>);

impl Context for CollectingContext {
    fn send_back<T: IntoMessage>(&self, message: T) -> Result<(), SendError> {
        self.0.borrow_mut().push(message.into());
        Ok(())
    }
}

fn encode_tag01_parks() -> Vec<u8> {
    let mut builder = TileLayer::builder("parks", 4096).expect("parks builder");
    let ring = LineString::from(vec![
        (100_i32, 100),
        (500, 100),
        (500, 500),
        (100, 500),
        (100, 100),
    ]);
    let mut f = builder.feature(Geometry::Polygon(Polygon::new(ring, vec![])));
    f.id(Some(1));
    f.finish().expect("finish polygon");
    let cfg = EncoderConfig::from_profile(Profile::Native(Network::Cellular4G))
        .with_wire_version(WireVersion::V01);
    builder.finish().encode(cfg).expect("encode Tag01")
}

fn encode_tag02_mesh() -> Vec<u8> {
    let mut builder = TileLayer::builder("landmarks", 4096).expect("mesh builder");
    builder
        .set_meshes(ZAxis {
            step: ZStep::new(0).expect("1m"),
            mode: HeightMode::Absolute,
        })
        .expect("set_meshes");
    let part_col = builder
        .add_scoped_m_value("part", PropKind::Str, MValueScope::Triangle)
        .expect("part");
    let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(1000_i32, 2000),
        Point::new(2000, 2000),
        Point::new(2000, 1000),
        Point::new(1000, 1000),
    ])));
    f.z(vec![10, 10, 40, 40])
        .expect("z")
        .triangles(vec![[0, 1, 2], [0, 2, 3]])
        .expect("tris")
        .m_value(
            part_col,
            MValue::Str(Some(vec!["roof".into(), "wall".into()])),
        )
        .expect("part");
    f.finish().expect("finish mesh");
    let cfg = EncoderConfig::from_profile(Profile::Native(Network::Cellular4G))
        .with_wire_version(WireVersion::V02);
    builder.finish().encode(cfg).expect("encode Tag02")
}

/// Byte-patches one stream payload byte of a valid encoded Tag02 mesh layer so envelope parsing
/// (`Parser::parse_layers`) still yields `Layer::Tag02("landmarks")`, while `decode_mlt_layer` fails.
fn corrupt_tag02_mesh_stream(valid_tag02: &[u8]) -> Vec<u8> {
    for pos in (4..valid_tag02.len()).rev() {
        let mut patched = valid_tag02.to_vec();
        patched[pos] = 0xff;
        let Ok(parsed) = Parser::default().parse_layers(&patched) else {
            continue;
        };
        if parsed.len() != 1 {
            continue;
        }
        let Some(Layer::Tag02(layer02)) = parsed.into_iter().next() else {
            continue;
        };
        if layer02.layer().name() != "landmarks" {
            continue;
        }
        let mut dec = Decoder::default();
        if decode_mlt_layer(Layer::Tag02(layer02), &mut dec).is_err() {
            return patched;
        }
    }
    panic!("could not find a byte patch that preserves Tag02 framing while failing stream decode");
}

#[test]
fn valid_tag01_tessellates_and_corrupted_tag02_mesh_sends_empty_payload() {
    let mut tile_bytes = encode_tag01_parks();
    let corrupted_mesh = corrupt_tag02_mesh_stream(&encode_tag02_mesh());
    tile_bytes.extend_from_slice(&corrupted_mesh);

    let fill_style: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "parks-fill",
        "type": "fill",
        "source": "v",
        "source-layer": "parks",
        "paint": { "fill-color": "#00aa44" }
    }))
    .expect("fill style");
    let mesh_style: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "landmarks-3d",
        "type": "mesh",
        "source": "v",
        "source-layer": "landmarks",
        "paint": { "mesh-color": "#ff4400" }
    }))
    .expect("mesh style");

    let coords = WorldTileCoords::from((16384, 16384, ZoomLevel::new(15)));
    let collected = Rc::new(RefCell::new(Vec::new()));
    let mut processor = ProcessVectorContext::<DefaultVectorTransferables, CollectingContext>::new(
        CollectingContext(Rc::clone(&collected)),
    );
    process_vector_tile_with_assets(
        &tile_bytes,
        VectorTileRequest {
            coords,
            layers: [fill_style, mesh_style].into_iter().collect(),
            projection: ProjectionType::Mercator,
            overscaled_zoom: 0,
        },
        &mut processor,
        crate::sdf::assets::fallback_atlas(),
    )
    .expect("corrupted Tag02 layer must not fail the tile");

    let messages = collected.take();
    let mut saw_fill_geometry = false;
    let mut mesh_payloads = Vec::new();
    for msg in messages {
        if msg.has_tag(DefaultLayerTessellated::message_tag()) {
            let layer = msg
                .into_transferable::<DefaultLayerTessellated>()
                .expect("vector layer");
            if layer.style_layer_id == "parks-fill" && layer.buffer.has_drawable_geometry() {
                saw_fill_geometry = true;
            }
        } else if msg.has_tag(DefaultMeshLayerTessellated::message_tag()) {
            mesh_payloads.push(
                msg.into_transferable::<DefaultMeshLayerTessellated>()
                    .expect("mesh layer"),
            );
        }
    }

    assert!(
        saw_fill_geometry,
        "valid Tag01 parks layer must still tessellate"
    );
    assert_eq!(
        mesh_payloads.len(),
        1,
        "skipped mesh style layer must emit an empty mesh payload"
    );
    assert_eq!(mesh_payloads[0].style_layer_id(), "landmarks-3d");
    assert!(
        mesh_payloads[0].is_empty(),
        "corrupted Tag02 mesh layer must produce an empty mesh payload"
    );
}
