use super::*;
use crate::{
    euclid::{Box2D, Point2D},
    render::resource::OverAlignedVertexBuffer,
    sdf::{Feature, ShaderSymbolVertex, SymbolFeatureData},
};

fn label(at: [f32; 2], indices: std::ops::Range<usize>) -> Feature {
    Feature {
        parts: [None, None, None],
        data: SymbolFeatureData {
            id: None,
            properties: Default::default(),
            sort_key: 0.0,
            geometry_type: crate::style::filter::GeometryType::Point,
            source_feature_index: None,
        },
        bbox: Box2D::zero(),
        indices,
        text_anchor: Point2D::new(at[0], at[1]),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: String::new(),
        line: None,
    }
}

#[test]
fn a_turned_map_draws_its_labels_by_their_rotated_height() {
    // Three labels of one quad (6 indices) each: low left, high left, low right.
    let layer = SymbolLayerData {
        atlas: None,
        coords: WorldTileCoords::default(),
        source_layer: "places".into(),
        style_layer_id: "labels".into(),
        buffer: OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
            vec![ShaderSymbolVertex::default(); 12],
            vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7, 8, 9, 10, 8, 10, 11],
            18,
        ),
        features: vec![
            label([0.0, 100.0], 0..6),
            label([0.0, 0.0], 6..12),
            label([100.0, 100.0], 12..18),
        ],
    };
    let unturned = quad_runs_in_order(&layer, 0.0).expect("non-canonical quad runs");
    assert_eq!(
        unturned,
        vec![1..3, 0..1],
        "the highest first, the later of two level labels before the earlier (coalesced 1..3)"
    );
    let turned = quad_runs_in_order(&layer, std::f64::consts::FRAC_PI_2).expect("quad runs");
    assert_eq!(
        turned,
        vec![2..3, 1..2, 0..1],
        "a quarter turn draws by the tile's x axis, right to left"
    );
}

#[test]
fn quantized_bearing_buckets_absorb_sub_degree_jitter_and_preserve_cardinal_angles() {
    assert_eq!(bearing_bucket(0.0), 0);
    assert_eq!(bearing_bucket(0.5_f64.to_radians()), 0);
    assert_eq!(bearing_bucket(-0.5_f64.to_radians()), 0);
    assert_eq!(bearing_bucket(std::f64::consts::FRAC_PI_2), 24);
    assert!(
        (bucket_angle_rad(24) - std::f64::consts::FRAC_PI_2).abs() < 1e-12,
        "90 degrees maps exactly to bucket 24"
    );
    assert_ne!(bearing_bucket(0.0), bearing_bucket(4.0_f64.to_radians()));
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
#[tokio::test]
async fn budgeted_follow_bearing_caps_buckets_per_frame_until_complete() {
    use std::time::Duration;

    use crate::{
        coords::ZoomLevel,
        headless::create_headless_renderer,
        render::{
            eventually::Eventually,
            settings::BufferPoolSizes,
            shaders::{GpuSymbolQuad, SDFShaderFeatureMetadata},
        },
        sdf::SymbolBufferPool,
        style::layer::{LayerPaint, StyleLayer},
        tcs::world::World,
    };

    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut pool = SymbolBufferPool::from_device_with_sizes(
        &renderer.device,
        BufferPoolSizes {
            vertices: 64,
            indices: 128,
            feature_metadata: 64,
            layer_metadata: 16,
        },
    );
    let style_layer: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "labels",
        "type": "symbol",
        "source": "openmaptiles",
        "source-layer": "places",
        "layout": {
            "text-field": "A",
            "symbol-z-order": "viewport-y",
            "text-allow-overlap": true
        }
    }))
    .expect("style layer");
    assert!(
        matches!(&style_layer.paint, Some(LayerPaint::Symbol(_))),
        "symbol paint"
    );
    let Some(LayerPaint::Symbol(paint)) = &style_layer.paint else {
        return;
    };

    let buckets: Vec<SymbolLayerData> = (0..5)
        .map(|x| {
            let coords = WorldTileCoords {
                x,
                y: 0,
                z: ZoomLevel::new(10),
            };
            let buffer = OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
                vec![ShaderSymbolVertex::default(); 8],
                vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7],
                12,
            );
            let packed = GpuSymbolQuad::pack_buffer(&buffer);
            pool.allocate_layer_geometry(
                &renderer.queue,
                coords,
                style_layer.clone(),
                &packed,
                crate::render::shaders::EmptyLayerMetadata([0; 0]),
                &[SDFShaderFeatureMetadata::default(); 2],
            )
            .expect("allocate");
            SymbolLayerData {
                atlas: None,
                coords,
                source_layer: "places".into(),
                style_layer_id: "labels".into(),
                buffer,
                features: vec![label([0.0, 100.0], 0..6), label([0.0, 0.0], 6..12)],
            }
        })
        .collect();

    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    let layers: Vec<(u32, &SymbolLayerData, &SymbolPaint)> =
        buckets.iter().map(|b| (0, b, paint)).collect();
    let target = (std::f64::consts::FRAC_PI_2, 14.0);
    let mut sort = DrawSort::default();

    let budget = Some((Duration::from_secs(1), 2));
    assert!(sort.needs_bearing_sort(&world, target, &layers));
    assert!(sort.follow_bearing(&world, target, &layers, budget));
    assert!(sort.needs_bearing_sort(&world, target, &layers));
    assert!(sort.follow_bearing(&world, target, &layers, budget));
    assert!(sort.needs_bearing_sort(&world, target, &layers));
    assert!(!sort.follow_bearing(&world, target, &layers, budget));
    assert!(!sort.needs_bearing_sort(&world, target, &layers));
    sort.flush_runs(&mut world);
}

#[test]
fn released_canonical_and_reordered_symbol_indices_preserve_metadata_and_draw_sort() {
    let mut canonical = OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
        vec![ShaderSymbolVertex::default(); 8],
        vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7],
        12,
    );
    canonical.release_uploaded_symbol_vertices();
    assert!(canonical.buffer.vertices.is_empty());
    assert!(canonical.buffer.indices.is_empty());
    assert_eq!(canonical.uploaded_quad_starts_bytes(), 0);
    assert!(canonical.has_symbol_indices());
    assert_eq!(canonical.symbol_index_count(), 12);
    assert_eq!(canonical.symbol_quad_first_vertex(0), Some(0));
    assert_eq!(canonical.symbol_quad_first_vertex(6), Some(4));

    let mut reordered = OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
        vec![ShaderSymbolVertex::default(); 8],
        vec![4, 5, 6, 4, 6, 7, 0, 1, 2, 0, 2, 3],
        12,
    );
    reordered.release_uploaded_symbol_vertices();
    assert!(reordered.buffer.indices.is_empty());
    assert!(reordered.uploaded_quad_starts_bytes() > 0);
    assert_eq!(reordered.symbol_quad_first_vertex(0), Some(4));
    assert_eq!(reordered.symbol_quad_first_vertex(6), Some(0));

    let layer = SymbolLayerData {
        atlas: None,
        coords: WorldTileCoords::default(),
        source_layer: "places".into(),
        style_layer_id: "labels".into(),
        buffer: reordered,
        features: vec![label([0.0, 100.0], 0..6), label([0.0, 0.0], 6..12)],
    };
    assert_eq!(
        quad_runs_in_order(&layer, 0.0),
        None,
        "reordered quads sort back to canonical 0..2"
    );
}
