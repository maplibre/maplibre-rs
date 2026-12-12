#![allow(clippy::expect_used, clippy::panic)]

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
fn install_drawn_pattern(
    world: &mut crate::tcs::world::World,
    device: &wgpu::Device,
    drawn: crate::coords::WorldTileCoords,
) {
    use crate::{
        coords::{ViewRegion, Zoom},
        io::tile_sources::TileKind,
        render::{
            eventually::Eventually,
            resource::BackingBufferDescriptor,
            tile_view_pattern::{ViewTileSources, WgpuTileViewPattern},
        },
        vector::VectorTilesDone,
    };

    crate::vector::install_pattern_hooks(world);
    world
        .resources
        .get_or_init_mut::<ViewTileSources>()
        .add::<VectorTilesDone>(TileKind::Vector);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pattern"),
        size: 4096,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut pattern = WgpuTileViewPattern::new(BackingBufferDescriptor::new(buffer, 4096));
    let region = ViewRegion::from_tiles(vec![drawn], drawn.z, 1);
    let view_tiles = {
        let sources = world.resources.get::<ViewTileSources>().expect("sources");
        pattern.generate_pattern(&region, sources, &[], Zoom::new(14.0), world)
    };
    pattern.update_pattern(view_tiles);
    world.resources.insert(Eventually::Initialized(pattern));
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
#[tokio::test]
async fn retention_does_not_reuse_stale_before_upload_in_use_after_drawn_tiles_change() {
    use std::collections::HashSet;

    use super::{insert_gpu_layer, spawn_vector};
    use crate::{
        context::MapContext,
        coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
        headless::create_headless_renderer,
        io::tile_retry::{self, RequestKind},
        render::{
            eventually::Eventually, settings::BufferPoolSizes,
            tile_view_pattern::WgpuTileViewPattern, view_state::ViewState,
        },
        tcs::world::World,
        vector::VectorBufferPool,
        window::PhysicalSize,
    };

    let (_kernel, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let sizes = BufferPoolSizes {
        vertices: 64,
        indices: 64,
        feature_metadata: 64,
        layer_metadata: 8,
    };
    let mut vectors = VectorBufferPool::from_device_with_sizes(&renderer.device, sizes);
    let mut world = World::default();
    let old_coords = WorldTileCoords {
        x: 8192,
        y: 8192,
        z: ZoomLevel::new(14),
    };
    let new_coords = WorldTileCoords {
        x: 15800,
        y: 8192,
        z: ZoomLevel::new(14),
    };
    spawn_vector(&mut world, old_coords, false);
    insert_gpu_layer(&mut vectors, &renderer.queue, old_coords);
    let attempt = tile_retry::next_attempt(&mut world);
    tile_retry::started(&mut world, old_coords, RequestKind::Vector, attempt, None);
    tile_retry::want(
        &mut world,
        RequestKind::Vector,
        &HashSet::from([new_coords]),
    );

    world.resources.insert(Eventually::Initialized(vectors));
    install_drawn_pattern(&mut world, &renderer.device, old_coords);

    let style = crate::style::Style::default();
    let view_state = ViewState::new(
        PhysicalSize::new(512, 512).expect("size"),
        WorldCoords::from_lat_lon(LatLon::new(0.0, 168.0), Zoom::new(14.0)),
        Zoom::new(14.0),
        cgmath::Deg(0.0),
        cgmath::Deg(0.0),
    );
    super::super::evict_before_upload(&mut world, &style, &view_state, &renderer.queue, true, &[]);
    assert!(tile_retry::is_pending(
        &world,
        old_coords,
        RequestKind::Vector
    ));

    let Some(Eventually::Initialized(pattern)) =
        world.resources.get_mut::<Eventually<WgpuTileViewPattern>>()
    else {
        panic!("pattern");
    };
    pattern.update_pattern(Vec::new());

    let mut ctx = MapContext {
        style,
        world,
        view_state,
        renderer,
    };
    super::super::retention_system(&mut ctx).expect("retention");
    assert!(
        !tile_retry::is_pending(&ctx.world, old_coords, RequestKind::Vector),
        "leaving drawn_tiles on the same host_frame must invalidate before_upload cache and cancel old_coords"
    );
    assert!(!ctx.world.tiles.exists(old_coords));
}

#[test]
fn tighten_bytes_for_gpu_cap_enforces_wasm_soft_cap() {
    use super::super::policy::{tighten_bytes_for_gpu_cap, WASM_TOTAL_GPU_BUFFER_SOFT_CAP};

    let budget = 24 << 20;
    let kept = 20 << 20;
    assert_eq!(
        tighten_bytes_for_gpu_cap(budget, kept, WASM_TOTAL_GPU_BUFFER_SOFT_CAP, true),
        budget
    );
    assert_eq!(
        tighten_bytes_for_gpu_cap(
            budget,
            kept,
            WASM_TOTAL_GPU_BUFFER_SOFT_CAP + (6 << 20),
            true
        ),
        14 << 20
    );
    assert_eq!(
        tighten_bytes_for_gpu_cap(
            budget,
            kept,
            WASM_TOTAL_GPU_BUFFER_SOFT_CAP + (6 << 20),
            false
        ),
        budget
    );
    assert_eq!(
        tighten_bytes_for_gpu_cap(
            usize::MAX,
            kept,
            WASM_TOTAL_GPU_BUFFER_SOFT_CAP + (6 << 20),
            true
        ),
        usize::MAX
    );
}
