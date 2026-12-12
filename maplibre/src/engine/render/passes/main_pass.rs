//! Draws ordered style layers and the ground surface with each layer's own tile clipping masks.

use std::{ops::Deref, sync::Mutex};

use wgpu::StoreOp;

pub(crate) use crate::render::render_commands::stencil_groups::{
    apply_layer_masks, unique_vector_stencils, StencilState, EMPTY_STENCIL_REFERENCE, STENCIL_MARK,
};
use crate::{
    render::{
        graph::{LayerPassHooks, Node, RenderContext},
        pass_refs::{HandleId, PassFrameRefs},
        render_bundle::{
            hash_layer_run, is_bundle_eligible_item, BundleRecorder, CachedBundleEntry,
            LayerRunSignature, MainPassBundleCache, RenderBundleCache, RenderBundleFrameBaseKey,
            RenderBundleGenerationHook, RenderBundleGenerations, RenderBundleKey,
            RenderBundleSupport, RenderBundleTargetFormat,
        },
        render_commands::stencil_groups::{resolve_pass_layer_state, same_layer, PassLayerState},
        render_phase::{LayerItem, ProjectionBinding, RenderPhase},
        resource::Texture,
        tracked_pass::{BundlePassFinish, TrackedRenderPass},
        Eventually::Initialized,
        RenderResources,
    },
    tcs::world::World,
};

pub struct MainPassNode {}

impl MainPassNode {
    pub fn new() -> Self {
        Self {}
    }
}

impl Node for MainPassNode {
    fn writes_custom_scene_depth(&self) -> bool {
        false
    }

    fn run(&self, render_context: &mut RenderContext, state: &RenderResources, world: &World) {
        if try_run_blended_main_pass(render_context, state, world) {
            clear_main_pass_bundle_cache(world);
            return;
        }
        let Initialized(render_target) = &state.render_target else {
            return;
        };
        let Initialized(multisampling_texture) = &state.multisampling_texture else {
            return;
        };
        let Initialized(depth_texture) = &state.depth_texture else {
            return;
        };
        let translucent_has_work =
            crate::render::render_commands::translucent_draw::has_work(world);
        let inline_translucent = render_context.inline_translucent_pass;
        let translucent_runs_separately = !inline_translucent && translucent_has_work;
        let downstream_loads_attachments =
            translucent_runs_separately || render_context.between_main_and_translucent_has_work;
        let keep_depth_stencil = downstream_loads_attachments
            || state.eye_depth_target.is_some()
            || matches!(state.depth_readout_texture, Initialized(_));
        let depth_stencil_store = if keep_depth_stencil {
            StoreOp::Store
        } else {
            StoreOp::Discard
        };
        let device = render_context.device;
        let target_format = RenderBundleTargetFormat {
            color_format: state.surface.surface_format(),
            depth_stencil_format: depth_texture.as_ref().format(),
            sample_count: multisampling_texture
                .as_ref()
                .map_or(1, |texture| texture.as_ref().sample_count()),
        };
        let color = color_attachment(
            render_target.deref(),
            multisampling_texture.as_ref(),
            downstream_loads_attachments,
        );
        let pass = begin_main_render_pass(
            &mut render_context.command_encoder,
            color,
            depth_texture,
            depth_stencil_store,
            world,
        );
        let mut pass = TrackedRenderPass::new(pass);
        let ref_domains = crate::render::render_commands::stencil_groups::main_pass_ref_domains(
            world,
            inline_translucent && translucent_has_work,
        );
        if let Some(domains) = ref_domains {
            pass = pass.with_frame_refs(PassFrameRefs::from_world_for(world, domains));
        }
        let bundle_ctx = world
            .resources
            .get::<MainPassBundleCache>()
            .and_then(|cache| {
                build_bundle_frame_base_key(world, target_format, pass.base_vertex(world)).map(
                    |base| BundleDrawCtx {
                        cache: &cache.0,
                        device,
                        base,
                    },
                )
            });
        if bundle_ctx.is_none() {
            clear_main_pass_bundle_cache(world);
        }
        let inline_ctx = draw_layers(&mut pass, world, bundle_ctx);
        if inline_translucent && translucent_has_work {
            crate::render::render_commands::translucent_draw::draw_contents_inline(
                &mut pass, world, inline_ctx,
            );
        }
        pass.finish(world);
    }
}

fn begin_main_render_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    color: wgpu::RenderPassColorAttachment<'a>,
    depth_texture: &'a Texture,
    depth_stencil_store: StoreOp,
    world: &'a World,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        multiview_mask: None,
        label: cfg!(debug_assertions).then_some("main_pass"),
        color_attachments: &[Some(color)],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth_texture,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(0.0),
                store: depth_stencil_store,
            }),
            stencil_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(EMPTY_STENCIL_REFERENCE),
                store: depth_stencil_store,
            }),
        }),
        timestamp_writes: world
            .resources
            .get::<crate::render::gpu_timer::GpuTimerSlot>()
            .and_then(|slot| slot.0.as_ref())
            .and_then(crate::render::gpu_timer::GpuTimer::pass_writes),
        occlusion_query_set: None,
    })
}

struct BundleDrawCtx<'a> {
    cache: &'a Mutex<RenderBundleCache>,
    device: &'a wgpu::Device,
    base: RenderBundleFrameBaseKey,
}

fn clear_main_pass_bundle_cache(world: &World) {
    if let Some(cache) = world.resources.get::<MainPassBundleCache>()
        && let Ok(mut guard) = cache.0.lock()
        && !guard.is_empty()
    {
        guard.clear();
    }
}

fn build_bundle_frame_base_key(
    world: &World,
    target: RenderBundleTargetFormat,
    base_vertex: bool,
) -> Option<RenderBundleFrameBaseKey> {
    if !world
        .resources
        .get::<RenderBundleSupport>()
        .is_some_and(|support| support.0)
    {
        return None;
    }
    if world
        .resources
        .get::<crate::terrain::TerrainFrame>()
        .is_some_and(|frame| frame.active)
    {
        return None;
    }
    let projection = PassFrameRefs::resolve_projection(None, world)?;
    let is_globe_active = projection.is_globe_active(ProjectionBinding::View);
    if is_globe_active {
        return None;
    }
    let tile_view_pattern = PassFrameRefs::resolve_tile_view_pattern(None, world)?;
    let vector_pool = PassFrameRefs::resolve_vector_pool(None, world)?;
    let generations = world
        .resources
        .get::<RenderBundleGenerationHook>()
        .map_or_else(
            || {
                world
                    .resources
                    .get::<RenderBundleGenerations>()
                    .copied()
                    .unwrap_or_default()
            },
            |hook| (hook.0)(world),
        );
    Some(RenderBundleFrameBaseKey {
        target,
        base_vertex,
        is_globe_active,
        projection_view_bg: HandleId::of(projection.bind_group_for(ProjectionBinding::View)),
        projection_flat_bg: HandleId::of(projection.bind_group_for(ProjectionBinding::Flat)),
        tvp_topology_gen: tile_view_pattern.topology_generation(),
        tvp_buffer: HandleId::of(tile_view_pattern.buffer()),
        pool_revision: vector_pool.revision(),
        pool_eviction_gen: vector_pool.eviction_generation(),
        pool_opacity_gen: vector_pool.opacity_generation(),
        pool_runs_gen: vector_pool.runs_generation(),
        generations,
    })
}

fn draw_groups_direct<'w>(
    pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    layer_hooks: Option<LayerPassHooks>,
    items: &[LayerItem],
) {
    for group in items.chunk_by(same_layer) {
        if !layer_hooks.is_some_and(|hooks| hooks.dispatch_group(world, group, pass)) {
            for layer in group {
                layer.draw_function.draw(pass, world, layer);
            }
        }
    }
}

fn draw_bundled_vector_run<'w>(
    ctx: &BundleDrawCtx<'_>,
    pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    layer_hooks: Option<LayerPassHooks>,
    run_items: &[LayerItem],
) {
    let digest = hash_layer_run(run_items);
    if let Ok(mut cache) = ctx.cache.lock() {
        if let Some(entry) = cache.get_for_items(ctx.base, digest, run_items) {
            match entry {
                CachedBundleEntry::Bundle {
                    stencil_reference,
                    bundle,
                    stats,
                } => {
                    pass.execute_bundle(*stencil_reference, bundle, *stats);
                    return;
                }
                CachedBundleEntry::DirectOnly => {
                    drop(cache);
                    draw_groups_direct(pass, world, layer_hooks, run_items);
                    return;
                }
            }
        }
    }
    let key = RenderBundleKey {
        base: ctx.base,
        run: LayerRunSignature::from_items(run_items),
    };
    let mut bundle_pass =
        TrackedRenderPass::new_bundle(BundleRecorder::new(ctx.device, ctx.base.target));
    if let Some(frame_refs) = *pass.as_ref() {
        bundle_pass = bundle_pass.with_frame_refs(frame_refs);
    }
    draw_groups_direct(&mut bundle_pass, world, layer_hooks, run_items);
    match bundle_pass.finish_bundle() {
        BundlePassFinish::Recorded(stencil_reference, bundle, stats) => {
            pass.execute_bundle(stencil_reference, &bundle, stats);
            if let Ok(mut cache) = ctx.cache.lock() {
                cache.insert(
                    key,
                    CachedBundleEntry::Bundle {
                        stencil_reference,
                        bundle,
                        stats,
                    },
                );
            }
        }
        BundlePassFinish::Empty => {}
        BundlePassFinish::Aborted => {
            draw_groups_direct(pass, world, layer_hooks, run_items);
            if let Ok(mut cache) = ctx.cache.lock() {
                cache.insert(key, CachedBundleEntry::DirectOnly);
            }
        }
    }
}

fn scan_bundle_run_end(slice: &[LayerItem], start: usize, ground_limit: Option<u32>) -> usize {
    let mut end = start;
    while let Some(item) = slice.get(end) {
        if !is_bundle_eligible_item(item) || ground_limit.is_some_and(|limit| item.index > limit) {
            break;
        }
        end += 1;
    }
    end
}

fn scan_same_layer_end(slice: &[LayerItem], start: usize) -> usize {
    let Some(first) = slice.get(start) else {
        return start;
    };
    let mut end = start + 1;
    while let Some(next) = slice.get(end) {
        if !same_layer(first, next) {
            break;
        }
        end += 1;
    }
    end
}

struct LayerSliceCtx<'a, 'w> {
    layer_hooks: Option<LayerPassHooks>,
    layer_state: &'a PassLayerState<'w>,
    bundle_ctx: Option<&'a BundleDrawCtx<'a>>,
    ground: Option<crate::render::ground::GroundSurface>,
}

fn draw_layer_slice<'w>(
    pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    ctx: &LayerSliceCtx<'_, 'w>,
    ground_pending: &mut bool,
    slice: &'w [LayerItem],
) {
    let mut stencil_state = StencilState::Cleared;
    let mut pos = 0;
    while pos < slice.len() {
        if *ground_pending
            && let Some(surface) = ctx.ground
            && slice
                .get(pos)
                .is_some_and(|first| first.index > surface.draw_after_layer_index)
        {
            (surface.draw)(pass, world);
            *ground_pending = false;
        }
        if let Some(bundle_ctx) = ctx.bundle_ctx
            && slice.get(pos).is_some_and(is_bundle_eligible_item)
        {
            let ground_limit = (*ground_pending)
                .then_some(ctx.ground)
                .flatten()
                .map(|surface| surface.draw_after_layer_index);
            let end = scan_bundle_run_end(slice, pos, ground_limit);
            if end - pos >= 2 {
                if let Some(run_items) = slice.get(pos..end) {
                    draw_bundled_vector_run(bundle_ctx, pass, world, ctx.layer_hooks, run_items);
                }
                pos = end;
                continue;
            }
        }
        let end = scan_same_layer_end(slice, pos);
        if let Some(group) = slice.get(pos..end) {
            if let Some(masks) = ctx.layer_state.masks {
                apply_layer_masks(
                    pass,
                    world,
                    masks,
                    ctx.layer_state.unique_stencils,
                    &mut stencil_state,
                    group,
                );
            }
            if !ctx
                .layer_hooks
                .is_some_and(|hooks| hooks.dispatch_group(world, group, pass))
            {
                for layer in group {
                    layer.draw_function.draw(pass, world, layer);
                }
            }
        }
        pos = end;
    }
}

fn draw_layers<'w>(
    pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    bundle_ctx: Option<BundleDrawCtx<'_>>,
) -> PassLayerState<'w> {
    let ground = world
        .resources
        .get::<crate::render::ground::FrameGround>()
        .and_then(|ground| ground.0);
    let mut ground_pending = ground.is_some();
    if let Some(hooks) = world.resources.get::<crate::render::PassDrawHooks>() {
        for hook in hooks.hooks(crate::render::PassHookPoint::MainPassBegin) {
            if hook.has_work(world) {
                hook.draw(pass, world);
            }
        }
    }
    if let Some(ctx) = &bundle_ctx
        && let Ok(mut cache) = ctx.cache.lock()
    {
        cache.prepare_frame(ctx.base);
    }
    let layer_hooks = world.resources.get::<LayerPassHooks>().copied();
    let layer_state = resolve_pass_layer_state(world);
    if let Some(layers) = world.resources.get::<RenderPhase<LayerItem>>() {
        let all = layers.into_iter().as_slice();
        let drawn = all
            .len()
            .saturating_sub(layer_state.above.as_ref().map_or(0, |a| a.items.len()));
        let slice_ctx = LayerSliceCtx {
            layer_hooks,
            layer_state: &layer_state,
            bundle_ctx: bundle_ctx.as_ref(),
            ground,
        };
        draw_layer_slice(
            pass,
            world,
            &slice_ctx,
            &mut ground_pending,
            all.get(..drawn).unwrap_or(all),
        );
    }
    if let Some(surface) = ground.filter(|_| ground_pending) {
        (surface.draw)(pass, world);
    }
    layer_state
}

fn try_run_blended_main_pass(
    render_context: &mut RenderContext,
    state: &RenderResources,
    world: &World,
) -> bool {
    let Some(composite) = world
        .resources
        .get::<crate::render::layer_composite::LayerCompositeResources>()
        .filter(|composite| !composite.is_empty())
    else {
        return false;
    };
    let all = world
        .resources
        .get::<RenderPhase<LayerItem>>()
        .map_or(&[][..], AsRef::as_ref);
    let needs_copy = crate::render::layer_composite::frame_needs_backdrop_copy(composite, all);
    if !crate::render::layer_composite::has_active_blends(composite, all)
        || !composite.is_ready(needs_copy)
    {
        return false;
    }
    crate::render::layer_composite::draw::run_main_pass_with_blends(
        render_context,
        state,
        world,
        composite,
    );
    true
}

fn color_attachment<'a>(
    target: &'a wgpu::TextureView,
    multisampled: Option<&'a Texture>,
    keep_multisampled: bool,
) -> wgpu::RenderPassColorAttachment<'a> {
    let (view, resolve_target, store) = match multisampled {
        Some(texture) => (
            texture.deref(),
            Some(target),
            if keep_multisampled {
                StoreOp::Store
            } else {
                StoreOp::Discard
            },
        ),
        None => (target, None, StoreOp::Store),
    };
    wgpu::RenderPassColorAttachment {
        depth_slice: None,
        view,
        resolve_target,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            store,
        },
    }
}
