//! Shared isolated-pass, composite-quad, and frame-blit helpers for `*-layer-blend`.

use std::ops::Deref;

use wgpu::StoreOp;

use super::{
    gpu::{FrameCopyTargets, LayerCompositePipelines, LayerCompositeTargets},
    LayerCompositeResources,
};
use crate::{
    render::{
        graph::LayerPassHooks,
        pass_refs::PassFrameRefs,
        render_commands::stencil_groups::{
            apply_layer_masks, StencilState, EMPTY_STENCIL_REFERENCE,
        },
        render_phase::{LayerItem, TileMaskItem},
        resource::Texture,
        tracked_pass::TrackedRenderPass,
        PassHookPoint,
    },
    style::layer::LayerBlend,
    tcs::world::World,
};

pub(super) struct CompositePassCtx<'a> {
    pub(super) backing: &'a wgpu::TextureView,
    pub(super) multisampled: Option<&'a Texture>,
    pub(super) depth: &'a wgpu::TextureView,
    pub(super) pipelines: &'a LayerCompositePipelines,
    pub(super) targets: &'a LayerCompositeTargets,
    pub(super) composite: &'a LayerCompositeResources,
    pub(super) domains: Option<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct MaskAndHooks<'w> {
    pub(super) layer_hooks: Option<LayerPassHooks>,
    pub(super) masks: Option<&'w [TileMaskItem]>,
    pub(super) unique_stencils: bool,
}

pub(crate) fn has_active_blends(composite: &LayerCompositeResources, items: &[LayerItem]) -> bool {
    !composite.is_empty()
        && items
            .iter()
            .any(|item| !composite.blend_of(item.style_layer).is_normal())
}

pub(crate) fn frame_needs_backdrop_copy(
    composite: &LayerCompositeResources,
    items: &[LayerItem],
) -> bool {
    !composite.is_empty()
        && items
            .iter()
            .any(|item| composite.blend_of(item.style_layer).reads_backdrop())
}

pub(super) fn record_isolated_group<'w>(
    encoder: &mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    world: &'w World,
    env: MaskAndHooks<'w>,
    stencil_state: &mut StencilState<'w>,
    group: &'w [LayerItem],
    blend: LayerBlend,
) {
    if blend.reads_backdrop()
        && let Some(copy) = &ctx.targets.frame_copy
    {
        encoder.copy_texture_to_texture(
            copy.frame_color.as_ref().as_image_copy(),
            copy.backdrop_color.as_ref().as_image_copy(),
            copy.frame_color.extent(),
        );
    }
    let (view, resolve_target, store) = match &ctx.targets.layer_msaa {
        Some(msaa) => (
            msaa.deref(),
            Some(ctx.targets.layer_color.deref()),
            StoreOp::Discard,
        ),
        None => (ctx.targets.layer_color.deref(), None, StoreOp::Store),
    };
    let raw = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        multiview_mask: None,
        label: cfg!(debug_assertions).then_some("layer_blend_isolated"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            depth_slice: None,
            view,
            resolve_target,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: ctx.depth,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: StoreOp::Store,
            }),
            stencil_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: StoreOp::Store,
            }),
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
    });
    let mut pass = TrackedRenderPass::new(raw);
    if let Some(domains) = ctx.domains {
        pass = pass.with_frame_refs(PassFrameRefs::from_world_for(world, domains));
    }
    if let Some(masks) = env.masks {
        apply_layer_masks(
            &mut pass,
            world,
            masks,
            env.unique_stencils,
            stencil_state,
            group,
        );
    }
    if !env
        .layer_hooks
        .is_some_and(|hooks| hooks.dispatch_group(world, group, &mut pass))
    {
        for layer in group {
            layer.draw_function.draw(&mut pass, world, layer);
        }
    }
    pass.finish(world);
}

pub(super) fn open_frame_pass<'e, 'w: 'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    clear: bool,
    use_timer: bool,
    world: &'w World,
) -> TrackedRenderPass<'e> {
    let (view, resolve_target) = match ctx.multisampled {
        Some(msaa) => (msaa.deref(), Some(ctx.backing)),
        None => (ctx.backing, None),
    };
    let (color_load, depth_load, stencil_load) = if clear {
        (
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            wgpu::LoadOp::Clear(0.0),
            wgpu::LoadOp::Clear(EMPTY_STENCIL_REFERENCE),
        )
    } else {
        (wgpu::LoadOp::Load, wgpu::LoadOp::Load, wgpu::LoadOp::Load)
    };
    let timestamp_writes = use_timer
        .then(|| {
            world
                .resources
                .get::<crate::render::gpu_timer::GpuTimerSlot>()
                .and_then(|slot| slot.0.as_ref())
                .and_then(crate::render::gpu_timer::GpuTimer::pass_writes)
        })
        .flatten();
    let raw = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        multiview_mask: None,
        label: cfg!(debug_assertions).then_some("main_pass_blended"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            depth_slice: None,
            view,
            resolve_target,
            ops: wgpu::Operations {
                load: color_load,
                store: StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: ctx.depth,
            depth_ops: Some(wgpu::Operations {
                load: depth_load,
                store: StoreOp::Store,
            }),
            stencil_ops: Some(wgpu::Operations {
                load: stencil_load,
                store: StoreOp::Store,
            }),
        }),
        timestamp_writes,
        occlusion_query_set: None,
    });
    let mut pass = TrackedRenderPass::new(raw);
    if let Some(domains) = ctx.domains {
        pass = pass.with_frame_refs(PassFrameRefs::from_world_for(world, domains));
    }
    pass
}

pub(super) fn draw_composite_quad<'e>(
    pass: &mut TrackedRenderPass<'e>,
    ctx: &CompositePassCtx<'e>,
    blend: LayerBlend,
) {
    let offset = blend.shader_mode() * ctx.pipelines.mode_stride;
    pass.set_pipeline(ctx.pipelines.pipeline_for(blend));
    pass.set_bind_group(0, &ctx.targets.composite_bind_group, &[offset]);
    pass.draw(0..3, 0..1);
}

pub(super) fn blit_frame_to_target(
    encoder: &mut wgpu::CommandEncoder,
    pipelines: &LayerCompositePipelines,
    copy: &FrameCopyTargets,
    render_target: &wgpu::TextureView,
    world: &World,
) {
    let raw = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        multiview_mask: None,
        label: cfg!(debug_assertions).then_some("layer_composite_blit"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            depth_slice: None,
            view: render_target,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
    });
    let mut pass = TrackedRenderPass::new(raw);
    pipelines.draw_blit(&mut pass, &copy.blit_bind_group);
    pass.finish(world);
}

pub(super) fn run_hooks<'w>(
    pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    point: PassHookPoint,
) {
    if let Some(hooks) = world.resources.get::<crate::render::PassDrawHooks>() {
        for hook in hooks.hooks(point) {
            if hook.has_work(world) {
                hook.draw(pass, world);
            }
        }
    }
}
