//! Draws a stable symbol covering independently of terrain texture readiness.
use crate::{
    context::MapContext,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        render_phase::{DrawState, RenderPhase, TranslucentItem},
        tile_view_pattern::ShapeDrawData,
    },
    schedule::system::{SystemError, SystemResult},
    sdf::{covering::SymbolCovering, render_commands::DrawSymbols, SymbolBufferPool},
    tcs::tiles::Tile,
};

pub fn queue_system(
    MapContext {
        world,
        style,
        view_state,
        renderer,
        ..
    }: &mut MapContext,
) -> SystemResult {
    if renderer.settings.symbol_pools.is_empty() {
        return Ok(());
    }
    if !crate::sdf::style_has_symbol_layers(style) && crate::sdf::symbol_pool_empty(world) {
        return Ok(());
    }
    crate::sdf::covering::update(world, style, view_state, &renderer.device, &renderer.queue);
    if world
        .resources
        .get::<SymbolCovering>()
        .is_none_or(|covering| covering.tiles.is_empty())
    {
        return if world
            .resources
            .get::<RenderPhase<TranslucentItem>>()
            .is_some()
            && matches!(
                world.resources.get::<Eventually<SymbolBufferPool>>(),
                Some(Initialized(_))
            ) {
            Ok(())
        } else {
            Err(SystemError::Dependencies)
        };
    }
    let Some((covering, phase, Initialized(pool))) = world.resources.query_mut::<(
        &mut SymbolCovering,
        &mut RenderPhase<TranslucentItem>,
        &Eventually<SymbolBufferPool>,
    )>() else {
        return Err(SystemError::Dependencies);
    };
    let stride = u64::from(covering.slot_stride);
    let SymbolCovering {
        tiles,
        held_tiles,
        tiles_version,
        visible_hash,
        phase_key,
        queue_scratch,
        ..
    } = covering;
    let pitch_rad = view_state.camera().get_pitch().0;
    let next_phase_key = (
        *tiles_version,
        style.revision(),
        *visible_hash,
        pool.revision(),
        pool.eviction_generation(),
        u64::from(pitch_rad > 0.175),
    );
    if *phase_key == Some(next_phase_key) {
        phase.extend_from_slice(queue_scratch);
        return Ok(());
    }
    queue_scratch.clear();
    let style_zoom = view_state.style_zoom().value();
    for (index, coords) in tiles.iter().chain(held_tiles.iter()).enumerate() {
        let start = index as u64 * stride;
        let shape = ShapeDrawData::from_buffer_range(*coords, start..start + stride);
        for (slot_idx, layer) in pool
            .as_ref()
            .get_layers(*coords)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if !layer.style_layer.symbol_visible_at(style_zoom, pitch_rad) {
                continue;
            }
            queue_scratch.push(TranslucentItem {
                draw_function: &DrawState::<TranslucentItem, DrawSymbols>::INSTANCE,
                index: layer.style_layer.index,
                style_layer: layer.style_layer_id,
                entry_slot: u16::try_from(slot_idx)
                    .unwrap_or(crate::render::render_phase::UNSET_ENTRY_SLOT),
                tile: Tile { coords: *coords },
                source_shape: shape,
            });
        }
    }
    if !queue_scratch.is_sorted_by_key(|item| item.index) {
        queue_scratch.sort_by_key(|item| item.index);
    }
    *phase_key = Some(next_phase_key);
    phase.extend_from_slice(queue_scratch);
    Ok(())
}

#[cfg(all(test, feature = "headless", feature = "thread-safe-futures"))]
mod tests {
    use bytemuck::Zeroable;

    use super::queue_system;
    use crate::{
        coords::{ViewRegion, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
        io::tile_sources::TileKind,
        render::{
            eventually::Eventually,
            render_phase::{RenderPhase, TranslucentItem},
            resource::{BackingBufferDescriptor, OverAlignedVertexBuffer},
            settings::BufferPoolSizes,
            shaders::SDFShaderFeatureMetadata,
            tile_view_pattern::{ViewTileSources, WgpuTileViewPattern},
            view_state::ViewState,
        },
        sdf::{SymbolBufferPool, SymbolLayersDataComponent},
        style::{Style, StyleLayerId},
        vector::{VectorLayerBucketComponent, VectorTilesDone},
        window::PhysicalSize,
    };

    fn insert_zoom_filter_world(
        renderer: &crate::render::Renderer,
        style: &Style,
        coords: WorldTileCoords,
    ) -> crate::tcs::world::World {
        let mut pool = SymbolBufferPool::from_device_with_sizes(
            &renderer.device,
            BufferPoolSizes::default_symbols(),
        );
        let geometry = OverAlignedVertexBuffer::from_vecs(
            vec![crate::render::shaders::GpuSymbolQuad::zeroed(); 1],
            Vec::new(),
            1,
        );
        let meta = [SDFShaderFeatureMetadata::zeroed(); 1];
        for layer in &style.layers {
            pool.allocate_layer_geometry(
                &renderer.queue,
                coords,
                layer.clone(),
                &geometry,
                Zeroable::zeroed(),
                &meta,
            )
            .expect("alloc symbol layer");
        }
        let mut world = crate::tcs::world::World::default();
        world
            .tiles
            .spawn_mut(coords)
            .expect("coords")
            .insert(SymbolLayersDataComponent {
                layers: Vec::new(),
                pending_assets: false,
                uploaded_stamp: None,
                atlas_zoom_q32: None,
            })
            .insert(VectorLayerBucketComponent {
                failed: false,
                done: true,
                layers: Vec::new(),
                overscaled_zoom: 14,
                uploaded_stamp: None,
            });
        world
            .resources
            .get_or_init_mut::<ViewTileSources>()
            .add::<VectorTilesDone>(TileKind::Vector);
        let pattern_buffer = renderer.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pattern"),
            size: 4096,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut pattern =
            WgpuTileViewPattern::new(BackingBufferDescriptor::new(pattern_buffer, 4096));
        let region = ViewRegion::from_tiles(vec![coords], ZoomLevel::new(14), 1);
        let view_tiles = {
            let sources = world.resources.get::<ViewTileSources>().expect("sources");
            pattern.generate_pattern(&region, sources, &[], Zoom::new(15.5), &world)
        };
        assert_eq!(view_tiles.len(), 1);
        pattern.update_pattern(view_tiles);
        world.resources.insert(Eventually::Initialized(pattern));
        world.resources.insert(Eventually::Initialized(pool));
        world
            .resources
            .insert(RenderPhase::<TranslucentItem>::default());
        world
    }

    #[tokio::test]
    async fn out_of_zoom_symbol_layers_never_queue_even_during_active_transitions() {
        let style: Style = serde_json::from_str(
            r#"{
                "version": 8,
                "sources": {},
                "layers": [
                    {
                        "id": "label_city",
                        "type": "symbol",
                        "source": "openmaptiles",
                        "source-layer": "place",
                        "minzoom": 4
                    },
                    {
                        "id": "poi_r20",
                        "type": "symbol",
                        "source": "openmaptiles",
                        "source-layer": "poi",
                        "minzoom": 17,
                        "paint": { "icon-opacity": 1.0 }
                    }
                ]
            }"#,
        )
        .expect("style parses");
        let (_, mut renderer) = crate::headless::create_headless_renderer(256, 256, None)
            .await
            .expect("renderer");
        renderer.settings.symbol_pools = BufferPoolSizes::default_symbols();
        let coords = WorldTileCoords::from((4825, 6156, ZoomLevel::new(14)));
        let world = insert_zoom_filter_world(&renderer, &style, coords);
        let view_state = ViewState::new(
            PhysicalSize::new(256, 256).expect("size"),
            WorldCoords::from((0.0, 0.0)),
            Zoom::new(15.5),
            cgmath::Deg(0.0),
            cgmath::Rad(0.64),
        );
        let mut ctx = crate::context::MapContext {
            world,
            style,
            view_state,
            renderer,
        };
        queue_system(&mut ctx).expect("queue_system");
        let phase = ctx
            .world
            .resources
            .get::<RenderPhase<TranslucentItem>>()
            .expect("phase");
        let queued: Vec<_> = phase.into_iter().map(|item| item.style_layer).collect();
        assert_eq!(
            queued,
            vec![StyleLayerId::intern("label_city")],
            "only in-zoom label_city may draw at z=15.5; poi_r20 (minzoom: 17) must be skipped"
        );
    }
}
