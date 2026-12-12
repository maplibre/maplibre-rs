use smallvec::SmallVec;

use crate::{
    render::{
        pass_refs::{initialized, DomainPassSlot, PassFrameRefs},
        projection::ProjectionGpuResources,
        render_phase::{
            ProjectionBinding, RenderCommand, RenderCommandResult, TranslucentItem,
            UNSET_ENTRY_SLOT,
        },
        resource::{IndexEntry, SlabBindCache},
        tracked_pass::TrackedRenderPass,
    },
    sdf::{
        collision_system::SymbolDrawRuns, textures::SymbolTextures, SymbolBufferPool,
        SymbolModePipelines, SymbolPipeline,
    },
    tcs::world::World,
};

struct SymbolPassResources<'w> {
    mode: &'w SymbolModePipelines,
    projection: &'w ProjectionGpuResources,
    depth: &'w crate::sdf::depth::SymbolDepth,
    pool: &'w SymbolBufferPool,
    covering: &'w crate::sdf::covering::SymbolCovering,
    textures: &'w SymbolTextures,
    draw_runs: Option<&'w SymbolDrawRuns>,
}

fn resolve_symbol_resources<'w>(
    pass: &TrackedRenderPass<'w>,
    world: &'w World,
) -> Option<SymbolPassResources<'w>> {
    let refs = pass.as_ref().as_ref();
    let symbol_pipeline = PassFrameRefs::resolve_slot::<SymbolPipeline>(
        refs,
        DomainPassSlot::SymbolPipeline,
        || initialized(world),
    )?;
    let projection = PassFrameRefs::resolve_projection(refs, world)?;
    let depth = PassFrameRefs::resolve_slot::<crate::sdf::depth::SymbolDepth>(
        refs,
        DomainPassSlot::SymbolDepth,
        || initialized(world),
    )?;
    let pool = PassFrameRefs::resolve_symbol_pool(refs, world)?;
    let covering = PassFrameRefs::resolve_slot::<crate::sdf::covering::SymbolCovering>(
        refs,
        DomainPassSlot::SymbolCovering,
        || {
            world
                .resources
                .get::<crate::sdf::covering::SymbolCovering>()
        },
    )?;
    let textures = PassFrameRefs::resolve_slot::<SymbolTextures>(
        refs,
        DomainPassSlot::SymbolTextures,
        || world.resources.get::<SymbolTextures>(),
    )?;
    let mode = symbol_pipeline.for_globe(projection.is_globe_active(ProjectionBinding::View))?;
    let draw_runs = world.resources.get::<SymbolDrawRuns>();
    Some(SymbolPassResources {
        mode,
        projection,
        depth,
        pool,
        covering,
        textures,
        draw_runs,
    })
}

#[inline]
fn tile_dynamic_offset(item: &TranslucentItem) -> Option<u32> {
    let range = item.source_shape.buffer_range()?;
    u32::try_from(range.start).ok()
}

fn draw_entry_quads<'w>(
    res: &SymbolPassResources<'w>,
    item: &TranslucentItem,
    entry: &'w IndexEntry,
    pass: &mut TrackedRenderPass<'w>,
    whole: bool,
    slabs: &mut SlabBindCache,
) {
    let quad_count = entry.indices_range().len() as u32;
    if quad_count == 0 {
        return;
    }
    let runs = res
        .draw_runs
        .and_then(|r| r.get(item.tile.coords, item.style_layer, entry.allocation_id()));
    if let Some(runs) = runs {
        if whole {
            let first = res
                .pool
                .bind_instanced_layer_cached(pass, entry, (1, true), slabs);
            for run in runs {
                pass.draw(0..6, first + run.start..first + run.end);
            }
        } else {
            slabs.reset();
            for run in runs {
                res.pool
                    .bind_instanced_slice(pass, entry, 1, run.start..run.end);
                pass.draw(0..6, 0..run.end - run.start);
            }
        }
    } else {
        let first = res
            .pool
            .bind_instanced_layer_cached(pass, entry, (1, whole), slabs);
        pass.draw(0..6, first..first + quad_count);
    }
}

struct DeferredSymbolFill<'a, 'w> {
    item: &'a TranslucentItem,
    entry: &'w IndexEntry,
    bind_group: &'w wgpu::BindGroup,
    tile_offset: u32,
}

fn draw_symbol_halo_pass<'a, 'w>(
    res: &SymbolPassResources<'w>,
    items: &'a [TranslucentItem],
    pass: &mut TrackedRenderPass<'w>,
    whole: bool,
    slabs: &mut SlabBindCache,
    deferred: &mut SmallVec<[DeferredSymbolFill<'a, 'w>; 16]>,
) {
    let mut last_pipeline: Option<*const wgpu::RenderPipeline> = None;
    for item in items {
        let Some(entry) =
            res.pool
                .as_ref()
                .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)
        else {
            continue;
        };
        let Some(binding) = res
            .textures
            .binding_by_id(item.tile.coords, item.style_layer)
        else {
            continue;
        };
        if entry.vertices_buffer_range().is_empty() || entry.indices_range().is_empty() {
            tracing::error!("Tried to draw a symbol tile without any quads");
            continue;
        }
        let pipeline = if binding.separate_halo {
            if res.mode.fill.is_none() {
                continue;
            }
            let Some(halo) = res.mode.halo.as_ref() else {
                continue;
            };
            halo
        } else {
            let Some(combined) = res.mode.combined.as_ref() else {
                continue;
            };
            combined
        };
        let Some(tile_offset) = tile_dynamic_offset(item) else {
            continue;
        };
        if binding.separate_halo {
            deferred.push(DeferredSymbolFill {
                item,
                entry,
                bind_group: &binding.group,
                tile_offset,
            });
        }
        if !last_pipeline.is_some_and(|prev| std::ptr::eq(prev, pipeline)) {
            pass.set_pipeline(pipeline);
            last_pipeline = Some(pipeline);
        }
        pass.set_bind_group(1, &binding.group, &[]);
        pass.set_bind_group(3, &res.covering.bind_group, &[tile_offset]);
        draw_entry_quads(res, item, entry, pass, whole, slabs);
    }
}

fn draw_symbol_fill_pass<'w>(
    res: &SymbolPassResources<'w>,
    deferred: &[DeferredSymbolFill<'_, 'w>],
    pass: &mut TrackedRenderPass<'w>,
    whole: bool,
    slabs: &mut SlabBindCache,
) {
    let Some(fill) = res.mode.fill.as_ref() else {
        return;
    };
    pass.set_pipeline(fill);
    for entry_fill in deferred {
        pass.set_bind_group(1, entry_fill.bind_group, &[]);
        pass.set_bind_group(3, &res.covering.bind_group, &[entry_fill.tile_offset]);
        draw_entry_quads(res, entry_fill.item, entry_fill.entry, pass, whole, slabs);
    }
}

/// Batches contiguous same-layer symbol items so all glyph halos draw before any fill across tiles.
pub(crate) fn try_draw_symbol_group<'w>(
    world: &'w World,
    items: &[TranslucentItem],
    pass: &mut TrackedRenderPass<'w>,
) -> bool {
    let Some(first) = items.first() else {
        return false;
    };
    if first.entry_slot == UNSET_ENTRY_SLOT || items.len() <= 1 {
        return false;
    }
    let Some(res) = resolve_symbol_resources(pass, world) else {
        return false;
    };
    let whole = pass.base_vertex(world);
    pass.set_bind_group(
        0,
        res.projection.bind_group_for(ProjectionBinding::View),
        &[],
    );
    res.depth.bind(pass, 2);
    let mut slabs = SlabBindCache::default();
    let mut deferred = SmallVec::new();
    draw_symbol_halo_pass(&res, items, pass, whole, &mut slabs, &mut deferred);
    if !deferred.is_empty() {
        draw_symbol_fill_pass(&res, &deferred, pass, whole, &mut slabs);
    }
    true
}

/// Fused symbol render command binding projection, depth, atlas texture, tile uniform and drawing
/// instanced quads in one resource query.
pub struct DrawSymbols;

impl RenderCommand<TranslucentItem> for DrawSymbols {
    fn render<'w>(
        world: &'w World,
        item: &TranslucentItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let Some(res) = resolve_symbol_resources(pass, world) else {
            return RenderCommandResult::Failure;
        };
        let Some(entry) =
            res.pool
                .as_ref()
                .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)
        else {
            return RenderCommandResult::Failure;
        };
        let Some(binding) = res
            .textures
            .binding_by_id(item.tile.coords, item.style_layer)
        else {
            return RenderCommandResult::Failure;
        };
        if entry.vertices_buffer_range().is_empty() || entry.indices_range().is_empty() {
            tracing::error!("Tried to draw a symbol tile without any quads");
            return RenderCommandResult::Failure;
        }
        let Some(tile_offset) = tile_dynamic_offset(item) else {
            return RenderCommandResult::Failure;
        };
        let whole = pass.base_vertex(world);
        pass.set_bind_group(
            0,
            res.projection.bind_group_for(ProjectionBinding::View),
            &[],
        );
        pass.set_bind_group(1, &binding.group, &[]);
        res.depth.bind(pass, 2);
        pass.set_bind_group(3, &res.covering.bind_group, &[tile_offset]);
        let mut slabs = SlabBindCache::default();
        if binding.separate_halo {
            let (Some(halo), Some(fill)) = (&res.mode.halo, &res.mode.fill) else {
                return RenderCommandResult::Failure;
            };
            pass.set_pipeline(halo);
            draw_entry_quads(&res, item, entry, pass, whole, &mut slabs);
            pass.set_pipeline(fill);
            draw_entry_quads(&res, item, entry, pass, whole, &mut slabs);
        } else {
            let Some(combined) = &res.mode.combined else {
                return RenderCommandResult::Failure;
            };
            pass.set_pipeline(combined);
            draw_entry_quads(&res, item, entry, pass, whole, &mut slabs);
        }
        RenderCommandResult::Success
    }
}
