use std::time::Duration;

use bytemuck::Zeroable;
use cgmath::{Deg, Rad};
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::{
    active::ActiveStepEnv,
    controller::PlacementTriggers,
    signatures,
    sliced::{ActiveEpoch, EpochStepContext},
    temporal::PlacementHistory,
    upload_diff::MetadataScratchPool,
    upload_flush::resolve_allocation_id,
    CollisionSystem,
};
use crate::{
    context::MapContext,
    coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
    euclid::{Box2D, Point2D},
    headless::create_headless_renderer,
    render::{
        eventually::Eventually, resource::OverAlignedVertexBuffer, settings::BufferPoolSizes,
        shaders::SDFShaderFeatureMetadata, upload_queue::UploadQueue, view_state::ViewState,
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

fn make_layer(coords: WorldTileCoords, id: &str) -> SymbolLayerData {
    let feature = Feature {
        parts: [None; 3],
        data: SymbolFeatureData {
            id: Some(1),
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
        str: "401".to_owned(),
        line: None,
    };
    SymbolLayerData {
        atlas: None,
        coords,
        source_layer: "poi".to_owned(),
        style_layer_id: id.to_owned(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![feature],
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

#[tokio::test]
async fn mirrored_group_skips_tile_when_leader_allocation_changed() {
    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let sizes = BufferPoolSizes {
        vertices: 256,
        indices: 512,
        feature_metadata: 256,
        layer_metadata: 32,
    };
    let mut pool = SymbolBufferPool::from_device_with_sizes(&renderer.device, sizes);
    let (view, coords_a) = test_view_and_tile();
    let coords_b = WorldTileCoords::from((1, 0, ZoomLevel::new(4)));
    let style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["https://x/{z}/{x}/{y}.pbf"]}},
            "layers":[
                {"id":"shield_leader","type":"symbol","source":"v","source-layer":"poi","layout":{"text-field":"{name}"}},
                {"id":"shield_follower","type":"symbol","source":"v","source-layer":"poi","layout":{"text-field":"{name}"}}
            ]}"#,
    )
    .expect("style");
    let leader_layer = style.layers[0].clone();
    let follower_layer = style.layers[1].clone();
    let follower_id = follower_layer.layer_id();
    for c in [coords_a, coords_b] {
        upsert_test_bucket(
            &mut pool,
            &renderer.queue,
            c,
            leader_layer.clone(),
            1,
            false,
        );
        upsert_test_bucket(
            &mut pool,
            &renderer.queue,
            c,
            follower_layer.clone(),
            1,
            false,
        );
    }

    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    for c in [coords_a, coords_b] {
        if let Some(mut tile) = world.tiles.spawn_mut(c) {
            tile.insert(SymbolLayersDataComponent {
                layers: vec![
                    make_layer(c, "shield_leader"),
                    make_layer(c, "shield_follower"),
                ],
                ..Default::default()
            });
        }
    }
    let mut history = PlacementHistory::default();
    let mut uploaded = FxHashMap::default();
    let mut scratch = MetadataScratchPool::default();
    let seen = FxHashSet::from_iter([coords_a, coords_b]);
    let projection =
        crate::render::projection::projection_data_for_view(&style, &view).expect("proj");
    let mut epoch = {
        let mut layers = signatures::epoch_layers(
            &world,
            &style,
            (12.0, 0.0),
            &seen,
            &history,
            &uploaded,
            true,
        );
        layers.sort_by_key(|(index, layer, _, _)| (*index, layer.coords.x, layer.coords.y));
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
    assert!(!epoch.step_with_budget(
        EpochStepContext {
            world: &world,
            style: &style,
            queue: &renderer.queue,
            history: &mut history,
            uploaded: &mut uploaded,
            scratch: &mut scratch,
            sliced: true,
        },
        Duration::ZERO,
    ));

    let Some(Eventually::Initialized(pool)) =
        world.resources.get_mut::<Eventually<SymbolBufferPool>>()
    else {
        panic!("pool");
    };
    upsert_test_bucket(pool, &renderer.queue, coords_a, leader_layer, 2, true);

    assert!(epoch.step_with_budget(
        EpochStepContext {
            world: &world,
            style: &style,
            queue: &renderer.queue,
            history: &mut history,
            uploaded: &mut uploaded,
            scratch: &mut scratch,
            sliced: true,
        },
        Duration::from_secs(1),
    ));
    assert!(!uploaded.contains_key(&(coords_a, follower_id)));
    assert!(uploaded.contains_key(&(coords_b, follower_id)));
    assert!(epoch.into_committed().saw_background_change);
}

#[tokio::test]
async fn active_epoch_aborts_immediately_on_style_revision_change() {
    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let (view, coords) = test_view_and_tile();
    let mut style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["https://x/{z}/{x}/{y}.pbf"]}},
            "layers":[{"id":"poi","type":"symbol","source":"v","source-layer":"poi","layout":{"text-field":"{name}"}}]}"#,
    )
    .expect("style");
    let world = World::default();
    let projection =
        crate::render::projection::projection_data_for_view(&style, &view).expect("proj");
    let mut system = CollisionSystem::default();
    system.set_active_epoch_for_test(ActiveEpoch::begin(
        &world,
        &style,
        &view,
        projection,
        Vec::new(),
        CollisionGrid::new(64.0, 64.0),
        0.0,
    ));
    assert!(system.has_active_epoch_for_test());
    style.bump_revision();

    let mut ctx = MapContext {
        style,
        view_state: view,
        world,
        renderer,
    };
    let res = system.handle_aborted_or_deferred_active_epoch(
        &mut ctx,
        &ActiveStepEnv {
            triggers: &PlacementTriggers::default(),
            zoom: 12.0,
            now: Duration::from_millis(16),
            in_flight: 0,
            moving_this_frame: true,
            caller_immediate: false,
            view_valid: true,
            fade_zero: false,
            earlier_stage_spent: Duration::ZERO,
        },
    );
    assert!(
        res.is_none(),
        "stale style revision must abort immediately so a fresh epoch starts"
    );
    assert!(!system.has_active_epoch_for_test());
    let _ = resolve_allocation_id(&ctx.world, coords, StyleLayerId::intern("poi"));
}
