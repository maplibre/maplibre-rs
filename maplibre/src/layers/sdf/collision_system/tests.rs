#![allow(clippy::expect_used, clippy::panic)]

use super::canonical_tile;
use crate::coords::{WorldTileCoords, ZoomLevel};

#[test]
fn canonical_symbol_tile_wraps_antimeridian_copies() {
    let zoom = ZoomLevel::new(2);

    assert_eq!(
        canonical_tile(WorldTileCoords {
            x: -1,
            y: 1,
            z: zoom
        })
        .map(|tile| tile.x),
        Some(3)
    );
    assert_eq!(
        canonical_tile(WorldTileCoords {
            x: 4,
            y: 1,
            z: zoom
        })
        .map(|tile| tile.x),
        Some(0)
    );
}

#[test]
fn canonical_symbol_tile_rejects_polar_overflow() {
    let zoom = ZoomLevel::new(2);

    assert!(canonical_tile(WorldTileCoords {
        x: 0,
        y: -1,
        z: zoom
    })
    .is_none());
    assert!(canonical_tile(WorldTileCoords {
        x: 0,
        y: 4,
        z: zoom
    })
    .is_none());
}

#[test]
fn the_hosts_obstacles_are_in_the_grid_before_any_label() {
    let mut obstacles = crate::sdf::obstacles::LabelObstacles::default();
    obstacles.replace(vec![[100.0, 100.0, 140.0, 110.0]]);
    let grid = super::obstructed_grid(800.0, 600.0, Some(&obstacles));
    assert!(
        grid.overlaps([130.0, 105.0, 200.0, 120.0]),
        "a label over the obstacle"
    );
    assert!(
        grid.overlaps_non_cooperative([130.0, 105.0, 200.0, 120.0]),
        "even one that lets cooperative labels overlap it"
    );
    assert!(
        !grid.overlaps([150.0, 105.0, 200.0, 120.0]),
        "a label beside it"
    );
    assert!(!super::obstructed_grid(800.0, 600.0, None).overlaps([130.0, 105.0, 200.0, 120.0]));
}

#[test]
fn can_finish_initial_boot_blocks_on_pending_retry_upload_or_provided_image() {
    use crate::{
        io::tile_retry::{self, RequestDisposition, RequestKind, TileRequestOutcome},
        sdf::{
            provided::{self, ProvidedImagesReport, ProvidedImagesState},
            upload_system::SdfUploadPending,
        },
        tcs::world::World,
    };

    let mut world = World::default();
    assert!(super::active::can_finish_initial_boot(&world, 0));
    assert!(!super::active::can_finish_initial_boot(&world, 1));

    world.resources.insert(SdfUploadPending(true));
    assert!(!super::active::can_finish_initial_boot(&world, 0));
    world.resources.insert(SdfUploadPending(false));
    assert!(super::active::can_finish_initial_boot(&world, 0));

    let coords = WorldTileCoords::from((0, 0, ZoomLevel::new(4)));
    let attempt = tile_retry::next_attempt(&mut world);
    tile_retry::started(&mut world, coords, RequestKind::Vector, attempt, None);
    provided::apply(
        &mut world,
        ProvidedImagesReport {
            coords,
            attempt: Some(attempt),
            names: vec!["pin".to_owned()],
            sources: Vec::new(),
            partial: false,
            pixel_ratio: 1.0,
            state: ProvidedImagesState::Awaiting,
        },
    );
    assert!(!super::active::can_finish_initial_boot(&world, 0));

    provided::apply(
        &mut world,
        ProvidedImagesReport {
            coords,
            attempt: Some(attempt),
            names: vec!["pin".to_owned()],
            sources: Vec::new(),
            partial: false,
            pixel_ratio: 1.0,
            state: ProvidedImagesState::Settled,
        },
    );
    tile_retry::completed(
        &mut world,
        TileRequestOutcome {
            coords,
            kind: RequestKind::Vector,
            attempt: Some(attempt),
            disposition: RequestDisposition::Retry,
        },
    );
    assert!(!super::active::can_finish_initial_boot(&world, 0));

    let retry_attempt = tile_retry::next_attempt(&mut world);
    tile_retry::started(&mut world, coords, RequestKind::Vector, retry_attempt, None);
    tile_retry::completed(
        &mut world,
        TileRequestOutcome {
            coords,
            kind: RequestKind::Vector,
            attempt: Some(retry_attempt),
            disposition: RequestDisposition::Complete,
        },
    );
    assert!(super::active::can_finish_initial_boot(&world, 0));
}

#[test]
fn crossing_minzoom_fades_symbol_out_over_300ms_instead_of_snapping() {
    use rustc_hash::{FxHashMap, FxHashSet};

    use crate::{
        euclid::{Box2D, Point2D},
        render::resource::OverAlignedVertexBuffer,
        sdf::{Feature, SymbolFeatureData, SymbolLayerData, SymbolLayersDataComponent},
        style::{Style, StyleLayerId},
        tcs::world::World,
    };

    let style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{"v":{"type":"vector","tiles":["https://x/{z}/{x}/{y}.pbf"]}},
            "layers":[{"id":"poi","type":"symbol","source":"v","source-layer":"poi","minzoom":14,"layout":{"text-field":"{name}"}}]}"#,
    )
    .expect("style parses");
    let coords = WorldTileCoords::from((0, 0, ZoomLevel::new(14)));
    let feature = Feature {
        parts: [None; 3],
        data: SymbolFeatureData {
            id: Some(7),
            ..Default::default()
        },
        bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(10.0, 10.0)),
        indices: 0..0,
        text_anchor: Point2D::new(2048.0, 2048.0),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: "Cafe".to_owned(),
        line: None,
    };
    let layer_data = SymbolLayerData {
        atlas: None,
        coords,
        source_layer: "poi".to_owned(),
        style_layer_id: "poi".to_owned(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![feature],
    };
    let mut world = World::default();
    if let Some(mut tile) = world.tiles.spawn_mut(coords) {
        tile.insert(SymbolLayersDataComponent {
            layers: vec![layer_data],
            ..Default::default()
        });
    }
    let tile_comp = world
        .tiles
        .query::<&SymbolLayersDataComponent>(coords)
        .expect("tile");
    let layer_data = &tile_comp.layers[0];
    let feature = &layer_data.features[0];
    let seen = FxHashSet::from_iter([coords]);
    let layer_id = StyleLayerId::intern("poi");
    let uploaded = FxHashMap::default();
    let mut history = super::temporal::PlacementHistory::default();

    history.begin(std::time::Duration::ZERO);
    let in_layers = super::signatures::epoch_layers(
        &world,
        &style,
        (14.2, 0.0),
        &seen,
        &history,
        &uploaded,
        true,
    );
    assert!(in_layers.len() == 1 && in_layers[0].3);
    history.fade_ramps(layer_id, layer_data, feature, [true, false]);
    history.begin(std::time::Duration::from_millis(320));
    history.fade_ramps(layer_id, layer_data, feature, [true, false]);

    history.begin_with_duration(
        std::time::Duration::from_millis(350),
        std::time::Duration::from_millis(300),
    );
    let out_layers = super::signatures::epoch_layers(
        &world,
        &style,
        (13.8, 0.0),
        &seen,
        &history,
        &uploaded,
        true,
    );
    assert!(out_layers.len() == 1 && !out_layers[0].3);
    let ramps = history.fade_ramps(layer_id, layer_data, feature, [false, false]);
    assert!((ramps[0].start - 1.0).abs() < 1e-3 && ramps[0].target == 0.0);
    history.advance_clock(std::time::Duration::from_millis(500));
    assert!(history.is_fading());
    let mid = ramps[0].at(history.clock_ms(), 300.0);
    assert!(mid > 0.4 && mid < 0.6, "expected ~0.5 mid-fade, got {mid}");
    history.advance_clock(std::time::Duration::from_millis(700));
    assert!(!history.is_fading());
    assert!(super::signatures::epoch_layers(
        &world,
        &style,
        (13.8, 0.0),
        &seen,
        &history,
        &uploaded,
        false
    )
    .is_empty());
}

#[test]
fn sliced_epoch_commit_reanchors_pending_upload_timestamps() {
    use std::collections::VecDeque;

    use super::upload_flush::PendingMetadataUpload;
    use crate::render::shaders::{SDFShaderFeatureMetadata, SymbolPlacementMetadata};

    let coords = WorldTileCoords::from((0, 0, ZoomLevel::new(14)));
    let layer_id = crate::style::StyleLayerId::intern("places");
    let new_quad = SDFShaderFeatureMetadata::from_placement(SymbolPlacementMetadata {
        target_opacity: 1.0,
        elevation: 0.0,
        start_opacity: 0.0,
        start_time_ms: 0.0,
        shift: [0.0, 0.0],
        color: [1.0; 4],
        halo: [0.0; 4],
        params: [14.0, 0.0, 0.0, 1.0],
    });
    let mut pending = VecDeque::from([PendingMetadataUpload {
        layer_id,
        coords,
        allocation_id: 1,
        metadata: vec![new_quad],
    }]);
    super::upload_flush::reanchor_pending_uploads(&mut pending, 0.0, 120.0, 300.0);
    let updated = &pending[0].metadata[0];
    assert_eq!(updated.start_time_ms(), 120.0);
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
#[tokio::test]
async fn sliced_epoch_commits_all_pending_uploads_atomically_in_one_frame() {
    use std::time::Duration;

    use bytemuck::Zeroable;
    use cgmath::{Deg, Rad};
    use rustc_hash::FxHashMap;

    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        headless::create_headless_renderer,
        render::{
            eventually::Eventually, resource::OverAlignedVertexBuffer, settings::BufferPoolSizes,
            shaders::SDFShaderFeatureMetadata, view_state::ViewState,
        },
        sdf::SymbolBufferPool,
        style::{layer::StyleLayer, Style, StyleLayerId},
        tcs::world::World,
        window::PhysicalSize,
    };

    let (_, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let sizes = BufferPoolSizes {
        vertices: 16,
        indices: 32,
        feature_metadata: 16,
        layer_metadata: 4,
    };
    let mut pool = SymbolBufferPool::from_device_with_sizes(&renderer.device, sizes);
    let layer_id_str = "places";
    let layer_id = StyleLayerId::intern(layer_id_str);
    let coords_a = WorldTileCoords::from((0, 0, ZoomLevel::new(4)));
    let coords_b = WorldTileCoords::from((1, 0, ZoomLevel::new(4)));
    let style_layer = StyleLayer {
        id: layer_id_str.to_owned(),
        type_: "symbol".to_owned(),
        ..StyleLayer::default()
    };
    let geometry = OverAlignedVertexBuffer::from_vecs(
        vec![crate::render::shaders::GpuSymbolQuad::zeroed(); 1],
        Vec::new(),
        1,
    );
    for coords in [coords_a, coords_b] {
        pool.allocate_layer_geometry(
            &renderer.queue,
            coords,
            style_layer.clone(),
            &geometry,
            bytemuck::Zeroable::zeroed(),
            &[SDFShaderFeatureMetadata::zeroed(); 1],
        )
        .expect("symbol bucket fits");
    }
    let alloc_a = pool
        .as_ref()
        .get_layers(coords_a)
        .and_then(|layers| layers.iter().find(|e| e.style_layer_id == layer_id))
        .expect("coords_a entry")
        .allocation_id();
    let alloc_b = pool
        .as_ref()
        .get_layers(coords_b)
        .and_then(|layers| layers.iter().find(|e| e.style_layer_id == layer_id))
        .expect("coords_b entry")
        .allocation_id();
    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    let style: Style = serde_json::from_str(
        r#"{"version":8,"sources":{},"layers":[{"id":"follower","type":"symbol"}]}"#,
    )
    .expect("style");
    let size = PhysicalSize::new(64, 64).expect("size");
    let zoom = Zoom::new(12.0);
    let view = ViewState::new(
        size,
        WorldCoords::from_lat_lon(LatLon::default(), zoom),
        zoom,
        Deg(0.0),
        Rad(0.75),
    );
    let meta_a = vec![SDFShaderFeatureMetadata::from_placement(
        crate::render::shaders::SymbolPlacementMetadata {
            target_opacity: 1.0,
            elevation: 0.0,
            start_opacity: 1.0,
            start_time_ms: 0.0,
            shift: [0.0; 2],
            color: [1.0; 4],
            halo: [0.0; 4],
            params: [0.0; 4],
        },
    )];
    let meta_b = vec![SDFShaderFeatureMetadata::from_placement(
        crate::render::shaders::SymbolPlacementMetadata {
            target_opacity: 1.0,
            elevation: 0.0,
            start_opacity: 1.0,
            start_time_ms: 0.0,
            shift: [0.0; 2],
            color: [1.0; 4],
            halo: [0.0; 4],
            params: [0.0; 4],
        },
    )];
    let mut epoch = super::sliced::ActiveEpoch::for_atomic_upload_test(
        style.revision(),
        view,
        vec![
            super::upload_flush::PendingMetadataUpload {
                layer_id,
                coords: coords_a,
                allocation_id: alloc_a,
                metadata: meta_a,
            },
            super::upload_flush::PendingMetadataUpload {
                layer_id,
                coords: coords_b,
                allocation_id: alloc_b,
                metadata: meta_b,
            },
        ],
    );
    let mut history = super::temporal::PlacementHistory::default();
    let mut uploaded = FxHashMap::default();
    let mut scratch = super::upload_diff::MetadataScratchPool::default();

    // First step finishes mirrored work with Duration::ZERO: must defer BEFORE uploading either bucket.
    assert!(
        !epoch.step_with_budget(
            super::sliced::EpochStepContext {
                world: &world,
                style: &style,
                queue: &renderer.queue,
                history: &mut history,
                uploaded: &mut uploaded,
                scratch: &mut scratch,
                sliced: true,
            },
            Duration::ZERO,
        ),
        "must yield before committing pending_uploads once budget is spent"
    );
    assert!(
        uploaded.is_empty(),
        "zero buckets may commit prematurely on yield"
    );

    // Next step enters pending_uploads and must drain BOTH buckets atomically even with Duration::ZERO.
    assert!(epoch.step_with_budget(
        super::sliced::EpochStepContext {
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
    assert!(uploaded.contains_key(&(coords_a, layer_id)));
    assert!(uploaded.contains_key(&(coords_b, layer_id)));
}

#[test]
fn depth_occlusion_bypass_ramps_smoothly_and_settles_while_immediate_snaps() {
    let mut occlusion = super::upload_flush::DepthOcclusionState::default();
    assert_eq!(occlusion.advance(false, 0.0, 300.0), (1.0, false));

    let (start, active0) = occlusion.advance(true, 100.0, 300.0);
    assert_eq!(start, 1.0);
    assert!(active0);

    let (mid, active_mid) = occlusion.advance(true, 250.0, 300.0);
    assert!(
        (mid - 0.5).abs() < 1e-4,
        "expected 0.5 bypass at midpoint, got {mid}"
    );
    assert!(active_mid);

    assert_eq!(occlusion.advance(true, 400.0, 300.0), (0.0, false));

    let (back_start, active_back) = occlusion.advance(false, 500.0, 300.0);
    assert_eq!(back_start, 0.0);
    assert!(active_back);
    let (back_mid, active_back_mid) = occlusion.advance(false, 650.0, 300.0);
    assert!(
        (back_mid - 0.5).abs() < 1e-4,
        "expected 0.5 bypass return, got {back_mid}"
    );
    assert!(active_back_mid);
    assert_eq!(occlusion.advance(false, 800.0, 300.0), (1.0, false));

    assert_eq!(occlusion.advance(true, 900.0, 0.0), (0.0, false));
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
mod bucket_identity;
#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
mod bucket_identity_epoch;
#[cfg(not(target_arch = "wasm32"))]
mod proptests;
