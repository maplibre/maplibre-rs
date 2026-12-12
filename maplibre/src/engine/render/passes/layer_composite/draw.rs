//! Segment-based render-pass splitting for the main pass with `*-layer-blend`.

use std::ops::Deref;

use super::{
    pass_ops::{
        blit_frame_to_target, draw_composite_quad, frame_needs_backdrop_copy, has_active_blends,
        open_frame_pass, record_isolated_group, run_hooks, CompositePassCtx, MaskAndHooks,
    },
    LayerCompositeResources,
};
use crate::{
    render::{
        graph::{LayerPassHooks, RenderContext},
        render_commands::{
            stencil_groups::{
                draw_group, main_pass_ref_domains, resolve_pass_layer_state, same_layer,
                AboveSymbols, PassLayerState, StencilState,
            },
            translucent_draw::{draw_contents_inline, has_work as translucent_has_work},
        },
        render_phase::{LayerItem, RenderPhase},
        Eventually::Initialized,
        PassHookPoint, RenderResources,
    },
    style::layer::LayerBlend,
    tcs::world::World,
};

struct SegmentFlush<'a, 'w> {
    clear: bool,
    pending_composite: Option<LayerBlend>,
    segment: &'w [LayerItem],
    ground_pending: &'a mut bool,
    ground_cutoff: Option<u32>,
    inline_translucent: Option<PassLayerState<'w>>,
}

pub(crate) fn run_main_pass_with_blends(
    render_context: &mut RenderContext,
    state: &RenderResources,
    world: &World,
    composite: &LayerCompositeResources,
) {
    let (
        Initialized(render_target),
        Initialized(multisampling_texture),
        Initialized(depth_texture),
    ) = (
        &state.render_target,
        &state.multisampling_texture,
        &state.depth_texture,
    )
    else {
        return;
    };
    let (Some(pipelines), Some(targets)) = (&composite.pipelines, &composite.targets) else {
        return;
    };
    let all = world
        .resources
        .get::<RenderPhase<LayerItem>>()
        .map_or(&[][..], AsRef::as_ref);
    let inline_translucent = render_context.inline_translucent_pass && translucent_has_work(world);
    let layer_state = resolve_pass_layer_state(world);
    let drawn_end = all
        .len()
        .saturating_sub(layer_state.above.as_ref().map_or(0, |a| a.items.len()));
    let drawn_items = all.get(..drawn_end).unwrap_or(all);
    let above_items = layer_state.above.as_ref().map_or(&[][..], |a| a.items);
    let Some((backing, uses_frame_copy)) = resolve_main_backing(
        render_context,
        composite,
        targets,
        render_target.deref(),
        drawn_items,
        above_items,
    ) else {
        return;
    };
    let ctx = CompositePassCtx {
        backing,
        multisampled: multisampling_texture.as_ref(),
        depth: depth_texture.deref(),
        pipelines,
        targets,
        composite,
        domains: main_pass_ref_domains(world, inline_translucent),
    };
    let stencil_state = run_main_segments(
        &mut render_context.command_encoder,
        &ctx,
        world,
        drawn_items,
        &layer_state,
        inline_translucent,
    );
    if inline_translucent && has_active_blends(composite, above_items) {
        super::translucent::run_translucent_segments(
            &mut render_context.command_encoder,
            &ctx,
            world,
            &layer_state,
            stencil_state,
        );
    }
    if uses_frame_copy && let Some(copy) = &targets.frame_copy {
        blit_frame_to_target(
            &mut render_context.command_encoder,
            pipelines,
            copy,
            render_target.deref(),
            world,
        );
    }
}

fn run_main_segments<'w>(
    encoder: &mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    world: &'w World,
    drawn_items: &'w [LayerItem],
    layer_state: &PassLayerState<'w>,
    inline_translucent: bool,
) -> StencilState<'w> {
    let mut stencil_state = StencilState::Cleared;
    let mut ground_pending = world
        .resources
        .get::<crate::render::ground::FrameGround>()
        .is_some_and(|g| g.0.is_some());
    let env = MaskAndHooks {
        layer_hooks: world.resources.get::<LayerPassHooks>().copied(),
        masks: layer_state.masks,
        unique_stencils: layer_state.unique_stencils,
    };
    let mut cursor = 0_usize;
    let mut run_start = 0_usize;
    let mut frame_started = false;
    let mut pending_composite: Option<LayerBlend> = None;

    for group in drawn_items.chunk_by(same_layer) {
        let group_start = cursor;
        cursor += group.len();
        let Some(first) = group.first() else {
            continue;
        };
        let blend = ctx.composite.blend_of(first.style_layer);
        if blend.is_normal() {
            continue;
        }
        let mut flush = SegmentFlush {
            clear: !frame_started,
            pending_composite: pending_composite.take(),
            segment: drawn_items.get(run_start..group_start).unwrap_or(&[]),
            ground_pending: &mut ground_pending,
            ground_cutoff: Some(first.index),
            inline_translucent: None,
        };
        flush_main_segment(encoder, ctx, world, env, &mut stencil_state, &mut flush);
        frame_started = true;
        record_isolated_group(encoder, ctx, world, env, &mut stencil_state, group, blend);
        pending_composite = Some(blend);
        run_start = cursor;
    }

    let above_items = layer_state.above.as_ref().map_or(&[][..], |a| a.items);
    let simple_inline = inline_translucent && !has_active_blends(ctx.composite, above_items);
    let mut final_flush = SegmentFlush {
        clear: !frame_started,
        pending_composite: pending_composite.take(),
        segment: drawn_items.get(run_start..).unwrap_or(&[]),
        ground_pending: &mut ground_pending,
        ground_cutoff: None,
        inline_translucent: simple_inline.then(|| PassLayerState {
            masks: layer_state.masks,
            unique_stencils: layer_state.unique_stencils,
            above: layer_state.above.as_ref().map(|a| AboveSymbols {
                stencil_state: a.stencil_state,
                items: a.items,
            }),
        }),
    };
    flush_main_segment(
        encoder,
        ctx,
        world,
        env,
        &mut stencil_state,
        &mut final_flush,
    );
    stencil_state
}

fn flush_main_segment<'w>(
    encoder: &mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    world: &'w World,
    env: MaskAndHooks<'w>,
    stencil_state: &mut StencilState<'w>,
    flush: &mut SegmentFlush<'_, 'w>,
) {
    let ground = world
        .resources
        .get::<crate::render::ground::FrameGround>()
        .and_then(|g| g.0);
    let mut pass = open_frame_pass(encoder, ctx, flush.clear, flush.clear, world);
    if flush.clear {
        run_hooks(&mut pass, world, PassHookPoint::MainPassBegin);
    }
    if let Some(blend) = flush.pending_composite.take() {
        draw_composite_quad(&mut pass, ctx, blend);
    }
    for group in flush.segment.chunk_by(same_layer) {
        if *flush.ground_pending
            && let Some(surface) = ground
            && group
                .first()
                .is_some_and(|first| first.index > surface.draw_after_layer_index)
        {
            (surface.draw)(&mut pass, world);
            *flush.ground_pending = false;
        }
        draw_group(
            &mut pass,
            world,
            env.layer_hooks,
            (env.masks, env.unique_stencils),
            stencil_state,
            group,
        );
    }
    if *flush.ground_pending
        && let Some(surface) = ground
        && flush
            .ground_cutoff
            .is_none_or(|cutoff| cutoff > surface.draw_after_layer_index)
    {
        (surface.draw)(&mut pass, world);
        *flush.ground_pending = false;
    }
    if let Some(inline_state) = flush.inline_translucent.take() {
        draw_contents_inline(&mut pass, world, inline_state);
    }
    pass.finish(world);
}

fn resolve_main_backing<'a>(
    render_context: &RenderContext,
    composite: &LayerCompositeResources,
    targets: &'a super::gpu::LayerCompositeTargets,
    render_target: &'a wgpu::TextureView,
    drawn_items: &[LayerItem],
    above_items: &[LayerItem],
) -> Option<(&'a wgpu::TextureView, bool)> {
    let uses_frame_copy = frame_needs_backdrop_copy(composite, drawn_items)
        || (frame_needs_backdrop_copy(composite, above_items)
            && (render_context.inline_translucent_pass
                || !render_context.between_main_and_translucent_has_work));
    let backing = if uses_frame_copy {
        targets.frame_copy.as_ref().map(|c| c.frame_color.deref())
    } else {
        Some(render_target)
    }?;
    Some((backing, uses_frame_copy))
}
