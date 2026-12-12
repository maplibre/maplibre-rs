use bytemuck::Zeroable;
use rustc_hash::FxHashMap;

use super::prune_inactive_symbol_draws;
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    layers::sdf::{
        collision_system::{temporal::PlacementHistory, upload_diff::CachedBucketMetadata},
        render_commands::DrawSymbols,
    },
    render::{
        eventually::Eventually,
        render_phase::{DrawState, RenderPhase, TranslucentItem},
        resource::OverAlignedVertexBuffer,
        settings::BufferPoolSizes,
        shaders::SDFShaderFeatureMetadata,
        tile_view_pattern::ShapeDrawData,
    },
    sdf::{covering::SymbolCovering, SymbolBufferPool},
    style::{layer::StyleLayer, StyleLayerId},
    tcs::{tiles::Tile, world::World},
};

fn build_phase(city_id: StyleLayerId, tiles: &[WorldTileCoords]) -> RenderPhase<TranslucentItem> {
    let mut phase = RenderPhase::<TranslucentItem>::default();
    for (idx, &tile) in tiles.iter().enumerate() {
        phase.add(TranslucentItem {
            draw_function: &DrawState::<TranslucentItem, DrawSymbols>::INSTANCE,
            index: 0,
            style_layer: city_id,
            entry_slot: 0,
            tile: Tile { coords: tile },
            source_shape: ShapeDrawData::from_buffer_range(
                tile,
                (idx as u64 * 64)..((idx as u64 + 1) * 64),
            ),
        });
    }
    phase
}

fn phase_tiles(world: &World) -> Vec<WorldTileCoords> {
    world
        .resources
        .get::<RenderPhase<TranslucentItem>>()
        .expect("phase")
        .into_iter()
        .map(|item| item.tile.coords)
        .collect()
}

fn placed_meta(allocation_id: u64) -> CachedBucketMetadata {
    CachedBucketMetadata {
        allocation_id,
        has_target_visible: true,
        latest_fade_start_ms: -1.0,
        quads: Vec::new(),
    }
}

#[tokio::test]
async fn prune_inactive_symbol_draws_keeps_held_tiles_until_overlapping_primary_commits() {
    let (_, renderer) = crate::headless::create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut pool = SymbolBufferPool::from_device_with_sizes(
        &renderer.device,
        BufferPoolSizes::default_symbols(),
    );
    let z12 = WorldTileCoords::from((2103, 1346, ZoomLevel::new(12)));
    let z10 = WorldTileCoords::from((525, 336, ZoomLevel::new(10)));
    let city: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "label_city",
        "type": "symbol",
        "source": "openmaptiles",
        "source-layer": "place"
    }))
    .expect("style layer");
    let city_id = StyleLayerId::intern("label_city");
    let geometry = OverAlignedVertexBuffer::from_vecs(
        vec![crate::render::shaders::GpuSymbolQuad::zeroed(); 1],
        Vec::new(),
        1,
    );
    let meta = [SDFShaderFeatureMetadata::zeroed(); 1];
    for tile in [z12, z10] {
        pool.allocate_layer_geometry(
            &renderer.queue,
            tile,
            city.clone(),
            &geometry,
            Zeroable::zeroed(),
            &meta,
        )
        .expect("alloc");
    }
    let z12_alloc = pool.as_ref().get_layers(z12).expect("z12")[0].allocation_id();
    let z10_alloc = pool.as_ref().get_layers(z10).expect("z10")[0].allocation_id();

    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(pool));
    world.resources.insert(SymbolCovering::for_test(
        &renderer.device,
        vec![z10],
        vec![z12],
        vec![city_id],
    ));
    world.resources.insert(build_phase(city_id, &[z10, z12]));

    let history = PlacementHistory::default();
    let mut uploaded: FxHashMap<(WorldTileCoords, StyleLayerId), CachedBucketMetadata> =
        FxHashMap::default();
    uploaded.insert((z12, city_id), placed_meta(z12_alloc));
    prune_inactive_symbol_draws(&mut world, &history, &uploaded);
    assert_eq!(phase_tiles(&world), vec![z12]);

    world.resources.insert(build_phase(city_id, &[z10, z12]));
    uploaded.insert((z10, city_id), placed_meta(z10_alloc));
    prune_inactive_symbol_draws(&mut world, &history, &uploaded);
    assert_eq!(phase_tiles(&world), vec![z10]);
}
