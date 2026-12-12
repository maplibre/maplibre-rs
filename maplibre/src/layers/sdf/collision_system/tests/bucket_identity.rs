use std::{collections::VecDeque, time::Duration};

use bytemuck::Zeroable;
use cgmath::{Deg, Rad};
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::{
    signatures,
    sliced::{ActiveEpoch, EpochStepContext},
    temporal::PlacementHistory,
    upload_diff::MetadataScratchPool,
    upload_flush::{flush_pending_uploads, PendingMetadataUpload},
};
use crate::{
    coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
    euclid::{Box2D, Point2D},
    headless::create_headless_renderer,
    render::{
        eventually::Eventually,
        resource::OverAlignedVertexBuffer,
        settings::BufferPoolSizes,
        shaders::{SDFShaderFeatureMetadata, SymbolPlacementMetadata},
        upload_queue::UploadQueue,
        view_state::ViewState,
    },
    sdf::{
        collision_grid::CollisionGrid, Feature, SymbolBufferPool, SymbolFeatureData,
        SymbolLayerData, SymbolLayersDataComponent,
    },
    style::{layer::StyleLayer, Style, StyleLayerId},
    tcs::world::World,
    window::PhysicalSize,
};

fn test_view_and_tile() -> (ViewState, WorldTileCoords) {
    let size = PhysicalSize::new(64, 64).expect("size");
    let zoom = Zoom::new(12.0);
    let view = ViewState::new(
        size,
        WorldCoords::from_lat_lon(LatLon::default(), zoom),
        zoom,
        Deg(0.0),
        Rad(0.75),
    );
    (view, WorldTileCoords::from((0, 0, ZoomLevel::new(4))))
}

fn make_feature(id: u64, label: &str) -> Feature {
    Feature {
        parts: [None; 3],
        data: SymbolFeatureData {
            id: Some(id),
            ..Default::default()
        },
        bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(10.0, 10.0)),
        indices: 0..6,
        text_anchor: Point2D::new(2048.0, 2048.0),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: label.to_owned(),
        line: None,
    }
}

fn upsert_test_bucket(
    pool: &mut SymbolBufferPool,
    queue: &UploadQueue,
    coords: WorldTileCoords,
    style_layer: StyleLayer,
    quads: usize,
    replace: bool,
) -> u64 {
    let geometry = OverAlignedVertexBuffer::from_vecs(
        vec![crate::render::shaders::GpuSymbolQuad::zeroed(); quads],
        Vec::new(),
        quads as u32,
    );
    let meta = vec![SDFShaderFeatureMetadata::zeroed(); quads];
    let layer_id = style_layer.layer_id();
    if replace {
        pool.replace_layer_geometry(
            queue,
            coords,
            style_layer,
            &geometry,
            bytemuck::Zeroable::zeroed(),
            &meta,
        )
        .expect("replacement fits");
    } else {
        pool.allocate_layer_geometry(
            queue,
            coords,
            style_layer,
            &geometry,
            bytemuck::Zeroable::zeroed(),
            &meta,
        )
        .expect("bucket fits");
    }
    pool.as_ref()
        .get_layers(coords)
        .and_then(|entries| entries.iter().find(|e| e.style_layer_id == layer_id))
        .expect("entry allocated")
        .allocation_id()
}

fn step_epoch(
    epoch: &mut ActiveEpoch,
    world: &World,
    style: &Style,
    queue: &UploadQueue,
    state: (
        &mut PlacementHistory,
        &mut FxHashMap<
            (WorldTileCoords, StyleLayerId),
            super::super::upload_diff::CachedBucketMetadata,
        >,
        &mut MetadataScratchPool,
    ),
    budget: Duration,
) -> bool {
    epoch.step_with_budget(
        EpochStepContext {
            world,
            style,
            queue,
            history: state.0,
            uploaded: state.1,
            scratch: state.2,
            sliced: true,
        },
        budget,
    )
}

#[tokio::test]
async fn flush_skips_stale_allocation_recycles_buffer_and_requests_followup() {
    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let sizes = BufferPoolSizes {
        vertices: 64,
        indices: 128,
        feature_metadata: 64,
        layer_metadata: 16,
    };
    let mut pool = SymbolBufferPool::from_device_with_sizes(&renderer.device, sizes);
    let coords_a = WorldTileCoords::from((0, 0, ZoomLevel::new(4)));
    let coords_b = WorldTileCoords::from((1, 0, ZoomLevel::new(4)));
    let style_layer = StyleLayer {
        id: "places".to_owned(),
        type_: "symbol".to_owned(),
        ..StyleLayer::default()
    };
    let layer_id = style_layer.layer_id();
    let alloc_a_old = upsert_test_bucket(
        &mut pool,
        &renderer.queue,
        coords_a,
        style_layer.clone(),
        1,
        false,
    );
    let alloc_b = upsert_test_bucket(
        &mut pool,
        &renderer.queue,
        coords_b,
        style_layer.clone(),
        1,
        false,
    );
    let alloc_a_new =
        upsert_test_bucket(&mut pool, &renderer.queue, coords_a, style_layer, 2, true);
    assert_ne!(alloc_a_old, alloc_a_new);

    let quad = SDFShaderFeatureMetadata::from_placement(SymbolPlacementMetadata {
        target_opacity: 1.0,
        elevation: 0.0,
        start_opacity: 1.0,
        start_time_ms: 0.0,
        shift: [0.0; 2],
        color: [1.0; 4],
        halo: [0.0; 4],
        params: [0.0; 4],
    });
    let mut uploaded = FxHashMap::default();
    let mut scratch = MetadataScratchPool::default();
    let mut pending = VecDeque::from([PendingMetadataUpload {
        layer_id,
        coords: coords_a,
        allocation_id: alloc_a_old,
        metadata: vec![quad],
    }]);
    assert!(flush_pending_uploads(
        &pool,
        &mut pending,
        &renderer.queue,
        &mut uploaded,
        &mut scratch,
    ));
    assert!(uploaded.is_empty());

    let (view, _) = test_view_and_tile();
    let style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{},"layers":[{"id":"follower","type":"symbol"}]}"#,
    )
    .expect("style");
    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    let mut epoch = ActiveEpoch::for_atomic_upload_test(
        style.revision(),
        view,
        vec![
            PendingMetadataUpload {
                layer_id,
                coords: coords_a,
                allocation_id: alloc_a_old,
                metadata: vec![quad],
            },
            PendingMetadataUpload {
                layer_id,
                coords: coords_b,
                allocation_id: alloc_b,
                metadata: vec![quad],
            },
        ],
    );
    let mut history = PlacementHistory::default();
    assert!(!step_epoch(
        &mut epoch,
        &world,
        &style,
        &renderer.queue,
        (&mut history, &mut uploaded, &mut scratch),
        Duration::ZERO
    ));
    assert!(step_epoch(
        &mut epoch,
        &world,
        &style,
        &renderer.queue,
        (&mut history, &mut uploaded, &mut scratch),
        Duration::ZERO
    ));
    assert!(!uploaded.contains_key(&(coords_a, layer_id)));
    assert_eq!(
        uploaded.get(&(coords_b, layer_id)).map(|c| c.allocation_id),
        Some(alloc_b)
    );
    assert!(epoch.into_committed().saw_background_change);
}

#[tokio::test]
async fn mid_epoch_bucket_replacement_skips_stale_tile_and_sets_followup() {
    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let sizes = BufferPoolSizes {
        vertices: 512,
        indices: 1024,
        feature_metadata: 512,
        layer_metadata: 16,
    };
    let mut pool = SymbolBufferPool::from_device_with_sizes(&renderer.device, sizes);
    let (view, coords) = test_view_and_tile();
    let style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["https://x/{z}/{x}/{y}.pbf"]}},
            "layers":[{"id":"poi","type":"symbol","source":"v","source-layer":"poi","layout":{"text-field":"{name}"}}]}"#,
    )
    .expect("style");
    let style_layer = style.layers[0].clone();
    let layer_id = style_layer.layer_id();
    let alloc_a = upsert_test_bucket(
        &mut pool,
        &renderer.queue,
        coords,
        style_layer.clone(),
        40,
        false,
    );

    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    let features: Vec<Feature> = (1..=40).map(|i| make_feature(i, "A")).collect();
    if let Some(mut tile) = world.tiles.spawn_mut(coords) {
        tile.insert(SymbolLayersDataComponent {
            layers: vec![SymbolLayerData {
                atlas: None,
                coords,
                source_layer: "poi".to_owned(),
                style_layer_id: "poi".to_owned(),
                buffer: OverAlignedVertexBuffer::empty(),
                features,
            }],
            ..Default::default()
        });
    }
    let mut history = PlacementHistory::default();
    let mut uploaded = FxHashMap::default();
    let mut scratch = MetadataScratchPool::default();
    let seen = FxHashSet::from_iter([coords]);
    let projection =
        crate::render::projection::projection_data_for_view(&style, &view).expect("proj");
    let mut epoch = {
        let layers = signatures::epoch_layers(
            &world,
            &style,
            (12.0, 0.0),
            &seen,
            &history,
            &uploaded,
            true,
        );
        ActiveEpoch::begin(
            &world,
            &style,
            &view,
            projection,
            layers,
            CollisionGrid::new(64.0, 64.0),
            0.0,
        )
    };
    assert!(!step_epoch(
        &mut epoch,
        &world,
        &style,
        &renderer.queue,
        (&mut history, &mut uploaded, &mut scratch),
        Duration::ZERO
    ));

    let Some(Eventually::Initialized(pool)) =
        world.resources.get_mut::<Eventually<SymbolBufferPool>>()
    else {
        panic!("pool");
    };
    let alloc_b = upsert_test_bucket(pool, &renderer.queue, coords, style_layer, 1, true);
    assert_ne!(alloc_a, alloc_b);
    if let Some(comp) = world
        .tiles
        .query_mut::<&mut SymbolLayersDataComponent>(coords)
    {
        comp.layers[0].features.truncate(1);
    }

    assert!(step_epoch(
        &mut epoch,
        &world,
        &style,
        &renderer.queue,
        (&mut history, &mut uploaded, &mut scratch),
        Duration::from_secs(1)
    ));
    assert!(!uploaded.contains_key(&(coords, layer_id)));
    assert!(epoch.into_committed().saw_background_change);
}
