#![allow(clippy::expect_used, clippy::panic)]

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
mod headless {
    use super::super::*;
    use crate::{
        coords::{LatLon, WorldCoords, Zoom, ZoomLevel},
        headless::create_headless_renderer,
        render::{eventually::Eventually, ShaderVertex},
        tcs::tiles::Tiles,
        vector::{
            tessellation::OverAlignedVertexBuffer, AvailableVectorLayerBucket, VectorBufferPool,
            VectorLayerBucket, VectorLayerBucketComponent,
        },
        window::PhysicalSize,
    };

    fn seed_uploaded_tile(
        world: &mut World,
        pool: &mut VectorBufferPool,
        queue: &crate::render::upload_queue::UploadQueue,
        coords: WorldTileCoords,
    ) {
        let geometry = OverAlignedVertexBuffer::from_iters(
            [ShaderVertex::default(); 4],
            [0, 1, 2, 2, 1, 3],
            6,
        );
        let style_layer = crate::style::layer::StyleLayer {
            id: "land".into(),
            type_: "fill".into(),
            ..Default::default()
        };
        pool.allocate_layer_geometry(
            queue,
            coords,
            style_layer,
            &geometry,
            crate::render::shaders::ShaderLayerMetadata::new(0.0, 0.0, [0.0; 2]),
            &[crate::render::shaders::FillShaderFeatureMetadata::default(); 4],
        )
        .expect("fits");
        let bucket = AvailableVectorLayerBucket {
            coords,
            source_layer: "land".into(),
            style_layer_id: "land".into(),
            buffer: geometry,
            feature_indices: vec![4],
            feature_colors: Vec::new(),
            feature_sort_keys: Vec::new(),
        };
        world
            .tiles
            .spawn_mut(coords)
            .expect("valid")
            .insert(VectorLayerBucketComponent {
                done: true,
                layers: vec![VectorLayerBucket::AvailableLayer(bucket)],
                ..Default::default()
            });
    }

    #[tokio::test]
    async fn empty_children_do_not_hide_uncovered_tiles_and_depth_six_children_count_as_stand_in() {
        let (_, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("renderer");
        let mut world = World::default();
        world
            .resources
            .get_or_init_mut::<ViewTileSources>()
            .add::<crate::vector::VectorTilesDone>(TileKind::Vector);
        let pool = VectorBufferPool::from_device(&renderer.device);
        world.resources.insert(Eventually::Initialized(pool));
        world.tiles = Tiles::default();

        let style = crate::style::Style::default();
        let view_z8 = ViewState::new(
            PhysicalSize::new(256, 256).expect("size"),
            WorldCoords::from_lat_lon(LatLon::new(35.6812, 139.7671), Zoom::new(8.0)),
            Zoom::new(8.0),
            cgmath::Deg(0.0),
            cgmath::Deg(45.0),
        );
        let (_, _, uncovered_empty) =
            frame_sources_and_painted(&world, &style, &view_z8).expect("sources");
        assert!(
            !uncovered_empty.is_empty(),
            "empty get_available_children must not mark missing tiles as covered"
        );

        let center_z8 = *uncovered_empty.iter().next().expect("center z8");
        let descendant_z14 = WorldTileCoords {
            x: center_z8.x << 6,
            y: center_z8.y << 6,
            z: ZoomLevel::new(14),
        };
        let Some(Eventually::Initialized(mut pool)) =
            world.resources.remove::<Eventually<VectorBufferPool>>()
        else {
            panic!("pool");
        };
        seed_uploaded_tile(&mut world, &mut pool, &renderer.queue, descendant_z14);
        world.resources.insert(Eventually::Initialized(pool));

        let (_, painted, uncovered_with_z14) =
            frame_sources_and_painted(&world, &style, &view_z8).expect("sources");
        assert!(
            !uncovered_with_z14.contains(&center_z8),
            "z8 target with resident z14 descendant at depth 6 is covered by stand-in"
        );
        assert!(
            painted.contains(&descendant_z14),
            "depth-6 z14 stand-in must be included in painted_tiles"
        );
    }

    #[tokio::test]
    async fn ready_coarse_fallback_covering_uncovered_target_is_prioritized_first() {
        let (_, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("renderer");
        let mut world = World::default();
        world
            .resources
            .get_or_init_mut::<ViewTileSources>()
            .add::<crate::vector::VectorTilesDone>(TileKind::Vector);
        let pool = VectorBufferPool::from_device(&renderer.device);
        world.resources.insert(Eventually::Initialized(pool));
        world.tiles = Tiles::default();

        let style = crate::style::Style::default();
        let view_z14 = ViewState::new(
            PhysicalSize::new(256, 256).expect("size"),
            WorldCoords::from_lat_lon(LatLon::new(35.6812, 139.7671), Zoom::new(14.0)),
            Zoom::new(14.0),
            cgmath::Deg(0.0),
            cgmath::Deg(45.0),
        );
        let (_, _, uncovered_initial) =
            frame_sources_and_painted(&world, &style, &view_z14).expect("sources");
        let target_z14 = *uncovered_initial.iter().next().expect("z14 target");
        let coarse_z11 = WorldTileCoords {
            x: target_z14.x >> 3,
            y: target_z14.y >> 3,
            z: ZoomLevel::new(11),
        };
        let unrelated_z11 = WorldTileCoords {
            x: coarse_z11.x.saturating_add(5),
            ..coarse_z11
        };

        // CPU-ready (not yet on GPU) coarse fallback ancestor registered in `VectorFallbackTiles`.
        let bucket = AvailableVectorLayerBucket {
            coords: coarse_z11,
            source_layer: "land".into(),
            style_layer_id: "land".into(),
            buffer: OverAlignedVertexBuffer::from_iters(
                [ShaderVertex::default(); 4],
                [0, 1, 2, 2, 1, 3],
                6,
            ),
            feature_indices: vec![4],
            feature_colors: Vec::new(),
            feature_sort_keys: Vec::new(),
        };
        world
            .tiles
            .spawn_mut(coarse_z11)
            .expect("valid")
            .insert(VectorLayerBucketComponent {
                done: true,
                layers: vec![VectorLayerBucket::AvailableLayer(bucket)],
                ..Default::default()
            });
        world
            .resources
            .insert(VectorFallbackTiles(vec![unrelated_z11, coarse_z11]));

        let resolved = frame_upload_sources(&world, &style, &view_z14).expect("sources");
        assert_eq!(resolved.source_tiles.first(), Some(&coarse_z11));
        assert!(resolved.uncovered.contains(&coarse_z11));
        assert!(resolved.painted_tiles.contains(&coarse_z11));
        assert!(resolved.active_painted_tiles.contains(&coarse_z11));
        assert!(resolved.painted_tiles.contains(&unrelated_z11));
        assert!(!resolved.active_painted_tiles.contains(&unrelated_z11));
        assert!(!resolved.uncovered.contains(&unrelated_z11));
    }

    #[tokio::test]
    async fn coarse_ancestor_marks_target_uncovered_while_direct_parent_is_covered_and_retained() {
        let (_, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("renderer");
        let mut world = World::default();
        world
            .resources
            .get_or_init_mut::<ViewTileSources>()
            .add::<crate::vector::VectorTilesDone>(TileKind::Vector);
        let mut pool = VectorBufferPool::from_device(&renderer.device);
        let style = crate::style::Style::default();
        let view_z14 = ViewState::new(
            PhysicalSize::new(256, 256).expect("size"),
            WorldCoords::from_lat_lon(LatLon::new(52.3676, 4.9041), Zoom::new(14.0)),
            Zoom::new(14.0),
            cgmath::Deg(0.0),
            cgmath::Deg(45.0),
        );
        let (_, _, initial_uncovered) =
            frame_sources_and_painted(&world, &style, &view_z14).expect("sources");
        let target_z14 = *initial_uncovered.iter().next().expect("z14 target");
        let coarse_z12 = WorldTileCoords {
            x: target_z14.x >> 2,
            y: target_z14.y >> 2,
            z: ZoomLevel::new(12),
        };
        let parent_z13 = WorldTileCoords {
            x: target_z14.x >> 1,
            y: target_z14.y >> 1,
            z: ZoomLevel::new(13),
        };

        // `Δz == 2` coarse ancestor on GPU: keeps target in `uncovered` fast lane while retained.
        seed_uploaded_tile(&mut world, &mut pool, &renderer.queue, coarse_z12);
        world.resources.insert(Eventually::Initialized(pool));
        let res_coarse = frame_upload_sources(&world, &style, &view_z14).expect("sources");
        assert!(res_coarse.uncovered.contains(&target_z14));
        assert!(res_coarse.painted_tiles.contains(&coarse_z12));

        // Adding direct `Δz == 1` parent moves target to `covered` and retains `z13` parent.
        let Some(Eventually::Initialized(mut pool)) =
            world.resources.remove::<Eventually<VectorBufferPool>>()
        else {
            panic!("pool");
        };
        seed_uploaded_tile(&mut world, &mut pool, &renderer.queue, parent_z13);
        world.resources.insert(Eventually::Initialized(pool));
        let res_near = frame_upload_sources(&world, &style, &view_z14).expect("sources");
        assert!(!res_near.uncovered.contains(&target_z14));
        assert!(res_near.painted_tiles.contains(&parent_z13));
    }

    fn seed_cpu_tile(world: &mut World, coords: WorldTileCoords) {
        let bucket = AvailableVectorLayerBucket {
            coords,
            source_layer: "land".into(),
            style_layer_id: "land".into(),
            buffer: OverAlignedVertexBuffer::from_iters(
                [ShaderVertex::default(); 4],
                [0, 1, 2, 2, 1, 3],
                6,
            ),
            feature_indices: vec![4],
            feature_colors: Vec::new(),
            feature_sort_keys: Vec::new(),
        };
        world
            .tiles
            .spawn_mut(coords)
            .expect("valid")
            .insert(VectorLayerBucketComponent {
                done: true,
                layers: vec![VectorLayerBucket::AvailableLayer(bucket)],
                ..Default::default()
            });
    }

    #[tokio::test]
    async fn cpu_ready_target_uploads_ahead_of_coarse_fallback_and_demotes_when_all_ready() {
        let (_, renderer) = create_headless_renderer(64, 64, None)
            .await
            .expect("renderer");
        let mut world = World::default();
        world
            .resources
            .get_or_init_mut::<ViewTileSources>()
            .add::<crate::vector::VectorTilesDone>(TileKind::Vector);
        world
            .resources
            .insert(Eventually::Initialized(VectorBufferPool::from_device(
                &renderer.device,
            )));
        world.tiles = Tiles::default();

        let style = crate::style::Style::default();
        let view_z14 = ViewState::new(
            PhysicalSize::new(512, 512).expect("size"),
            WorldCoords::from_lat_lon(LatLon::new(35.6812, 139.7671), Zoom::new(14.0)),
            Zoom::new(14.0),
            cgmath::Deg(0.0),
            cgmath::Deg(45.0),
        );
        let (_, _, uncovered_initial) =
            frame_sources_and_painted(&world, &style, &view_z14).expect("sources");
        let first_target = *uncovered_initial.iter().next().expect("z14 target");
        let coarse_z11 = WorldTileCoords {
            x: first_target.x >> 3,
            y: first_target.y >> 3,
            z: ZoomLevel::new(11),
        };
        let matching_targets: Vec<_> = uncovered_initial
            .iter()
            .copied()
            .filter(|t| t.x >> 3 == coarse_z11.x && t.y >> 3 == coarse_z11.y)
            .collect();
        assert!(
            matching_targets.len() >= 2,
            "need at least 2 sibling z14 targets"
        );

        seed_cpu_tile(&mut world, coarse_z11);
        seed_cpu_tile(&mut world, matching_targets[0]);
        world
            .resources
            .insert(VectorFallbackTiles(vec![coarse_z11]));

        let partial = frame_upload_sources(&world, &style, &view_z14).expect("partial");
        let target_pos = partial
            .source_tiles
            .iter()
            .position(|&c| c == matching_targets[0])
            .expect("ready target scheduled");
        let coarse_pos = partial
            .source_tiles
            .iter()
            .position(|&c| c == coarse_z11)
            .expect("coarse fallback scheduled for remaining pending target");
        assert!(
            target_pos < coarse_pos,
            "ready target must upload before coarse fallback"
        );
        assert!(partial.uncovered.contains(&coarse_z11));

        for &target in &matching_targets[1..] {
            seed_cpu_tile(&mut world, target);
        }
        let all_ready = frame_upload_sources(&world, &style, &view_z14).expect("all ready");
        assert!(!all_ready.uncovered.contains(&coarse_z11));
        assert!(all_ready.painted_tiles.contains(&coarse_z11));
    }
}

#[test]
fn center_out_sorting_orders_tiles_closest_to_camera_center_first() {
    use crate::{
        coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
        render::view_state::ViewState,
        window::PhysicalSize,
    };

    let center = LatLon::new(52.3676, 4.9041);
    let zoom = Zoom::new(14.0);
    let view = ViewState::new(
        PhysicalSize::new(512, 512).expect("size"),
        WorldCoords::from_lat_lon(center, zoom),
        zoom,
        cgmath::Deg(0.0),
        cgmath::Deg(0.0),
    );
    let center_tile = view.camera().position();
    let scale_z14 = zoom.scale_to_zoom_level(ZoomLevel::new(14))
        / crate::render::tile_view_pattern::DEFAULT_TILE_SIZE;
    let cx = (center_tile.x * scale_z14).floor() as i32;
    let cy = (center_tile.y * scale_z14).floor() as i32;

    let mut tiles = Vec::new();
    for x in (cx - 2)..=(cx + 2) {
        for y in (cy - 2)..=(cy + 2) {
            tiles.push(WorldTileCoords {
                x,
                y,
                z: ZoomLevel::new(14),
            });
        }
    }
    super::cache::sort_tiles_center_out(&mut tiles, &view);
    assert_eq!(
        tiles[0],
        WorldTileCoords {
            x: cx,
            y: cy,
            z: ZoomLevel::new(14),
        }
    );
    let center_x_t = center_tile.x * scale_z14;
    let center_y_t = center_tile.y * scale_z14;
    let dist_sq = |c: WorldTileCoords| {
        let dx = (f64::from(c.x) + 0.5) - center_x_t;
        let dy = (f64::from(c.y) + 0.5) - center_y_t;
        dx * dx + dy * dy
    };
    assert!(tiles
        .windows(2)
        .all(|w| dist_sq(w[0]) <= dist_sq(w[1]) + 1e-12));
}

#[test]
fn a_covering_digest_ignores_order_but_not_membership() {
    use super::cache::hash_coord_set;
    use crate::coords::{WorldTileCoords, ZoomLevel};
    let tile = |x, y| WorldTileCoords {
        x,
        y,
        z: ZoomLevel::new(3),
    };
    let digest = hash_coord_set(&[tile(1, 2), tile(2, 2), tile(3, 2)]);
    assert_eq!(
        digest,
        hash_coord_set(&[tile(3, 2), tile(1, 2), tile(2, 2)])
    );
    assert_ne!(
        digest,
        hash_coord_set(&[tile(1, 2), tile(2, 2), tile(4, 2)])
    );
    assert_ne!(digest, hash_coord_set(&[tile(1, 2), tile(2, 2)]));
}
