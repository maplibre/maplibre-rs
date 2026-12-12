//! Segment-based pass splitting for translucent symbol passes interleaved with blended layers.

use std::ops::Deref;

use super::{
    pass_ops::{
        blit_frame_to_target, draw_composite_quad, frame_needs_backdrop_copy, open_frame_pass,
        record_isolated_group, run_hooks, CompositePassCtx, MaskAndHooks,
    },
    LayerCompositeResources,
};
use crate::{
    render::{
        graph::{LayerPassHooks, RenderContext, SymbolPassHooks},
        render_commands::stencil_groups::{draw_group, same_layer, PassLayerState, StencilState},
        render_phase::{LayerItem, RenderPhase, TranslucentItem, UNSET_ENTRY_SLOT},
        Eventually::Initialized,
        PassHookPoint, RenderResources,
    },
    style::layer::LayerBlend,
    tcs::world::World,
};

enum TranslucentOp<'w> {
    Symbol(&'w [TranslucentItem]),
    Layer(&'w [LayerItem]),
}

struct TranslucentFlush<'a, 'w> {
    pending_composite: Option<LayerBlend>,
    segment: &'a [TranslucentOp<'w>],
    run_begin_hooks: bool,
    run_end_hooks: bool,
}

pub(crate) fn run_translucent_pass_with_blends(
    render_context: &mut RenderContext,
    state: &RenderResources,
    world: &World,
    composite: &LayerCompositeResources,
    layer_state: PassLayerState<'_>,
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
    let above_items = layer_state.above.as_ref().map_or(&[][..], |a| a.items);
    let uses_frame_copy = frame_needs_backdrop_copy(composite, above_items)
        && !render_context.between_main_and_translucent_has_work
        && targets.frame_copy.is_some();
    let backing = match (uses_frame_copy, &targets.frame_copy) {
        (true, Some(copy)) => copy.frame_color.deref(),
        _ => render_target.deref(),
    };
    crate::render::render_commands::translucent_draw::copy_symbol_depth_if_needed(
        render_context,
        depth_texture.as_ref(),
        world,
    );
    let domains = Some(
        crate::render::render_commands::stencil_groups::layer_items_ref_domains(
            above_items,
            crate::render::pass_refs::PassFrameRefs::DOMAIN_SDF
                | crate::render::pass_refs::PassFrameRefs::DOMAIN_TERRAIN,
        ),
    );
    let ctx = CompositePassCtx {
        backing,
        multisampled: multisampling_texture.as_ref(),
        depth: depth_texture.deref(),
        pipelines,
        targets,
        composite,
        domains,
    };
    let stencil_state = layer_state
        .above
        .as_ref()
        .map_or(StencilState::Cleared, |above| above.stencil_state);
    run_translucent_segments(
        &mut render_context.command_encoder,
        &ctx,
        world,
        &layer_state,
        stencil_state,
    );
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

pub(super) fn run_translucent_segments<'w>(
    encoder: &mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    world: &'w World,
    layer_state: &PassLayerState<'w>,
    mut stencil_state: StencilState<'w>,
) {
    let ops = collect_translucent_ops(world, layer_state);
    let env = MaskAndHooks {
        layer_hooks: world.resources.get::<LayerPassHooks>().copied(),
        masks: layer_state.masks,
        unique_stencils: layer_state.unique_stencils,
    };
    let mut run_start = 0_usize;
    let mut pending_composite: Option<LayerBlend> = None;
    let mut first_segment = true;

    for (idx, op) in ops.iter().enumerate() {
        let TranslucentOp::Layer(group) = op else {
            continue;
        };
        let blend = group.first().map_or(LayerBlend::Normal, |f| {
            ctx.composite.blend_of(f.style_layer)
        });
        if blend.is_normal() {
            continue;
        }
        flush_translucent_segment(
            encoder,
            ctx,
            world,
            env,
            &mut stencil_state,
            TranslucentFlush {
                pending_composite: pending_composite.take(),
                segment: ops.get(run_start..idx).unwrap_or(&[]),
                run_begin_hooks: first_segment,
                run_end_hooks: false,
            },
        );
        first_segment = false;
        record_isolated_group(encoder, ctx, world, env, &mut stencil_state, group, blend);
        pending_composite = Some(blend);
        run_start = idx + 1;
    }

    flush_translucent_segment(
        encoder,
        ctx,
        world,
        env,
        &mut stencil_state,
        TranslucentFlush {
            pending_composite: pending_composite.take(),
            segment: ops.get(run_start..).unwrap_or(&[]),
            run_begin_hooks: first_segment,
            run_end_hooks: true,
        },
    );
}

fn collect_translucent_ops<'w>(
    world: &'w World,
    layer_state: &PassLayerState<'w>,
) -> Vec<TranslucentOp<'w>> {
    let mut ops = Vec::new();
    let mut groups = layer_state
        .above
        .as_ref()
        .map_or(&[][..], |above| above.items)
        .chunk_by(same_layer)
        .peekable();
    let mask_items = world
        .resources
        .get::<RenderPhase<TranslucentItem>>()
        .map_or(&[][..], |items| items.into_iter().as_slice());
    for chunk in mask_items.chunk_by(|a, b| {
        a.index == b.index
            && a.style_layer == b.style_layer
            && a.entry_slot != UNSET_ENTRY_SLOT
            && b.entry_slot != UNSET_ENTRY_SLOT
    }) {
        let Some(first_item) = chunk.first() else {
            continue;
        };
        while let Some(group) =
            groups.next_if(|group| group.first().is_some_and(|f| f.index < first_item.index))
        {
            ops.push(TranslucentOp::Layer(group));
        }
        ops.push(TranslucentOp::Symbol(chunk));
    }
    for group in groups {
        ops.push(TranslucentOp::Layer(group));
    }
    ops
}

fn flush_translucent_segment<'w>(
    encoder: &mut wgpu::CommandEncoder,
    ctx: &CompositePassCtx<'_>,
    world: &'w World,
    env: MaskAndHooks<'w>,
    stencil_state: &mut StencilState<'w>,
    flush: TranslucentFlush<'_, 'w>,
) {
    let symbol_hooks = world.resources.get::<SymbolPassHooks>().copied();
    let mut pass = open_frame_pass(encoder, ctx, false, false, world);
    if flush.run_begin_hooks {
        run_hooks(&mut pass, world, PassHookPoint::TranslucentPassBegin);
    }
    if let Some(blend) = flush.pending_composite {
        draw_composite_quad(&mut pass, ctx, blend);
    }
    for op in flush.segment {
        match op {
            TranslucentOp::Symbol(chunk) => {
                if !symbol_hooks
                    .is_some_and(|hooks| (hooks.try_draw_group)(world, chunk, &mut pass))
                {
                    for item in *chunk {
                        item.draw_function.draw(&mut pass, world, item);
                    }
                }
            }
            TranslucentOp::Layer(group) => {
                draw_group(
                    &mut pass,
                    world,
                    env.layer_hooks,
                    (env.masks, env.unique_stencils),
                    stencil_state,
                    group,
                );
            }
        }
    }
    if flush.run_end_hooks {
        run_hooks(&mut pass, world, PassHookPoint::TranslucentPassEnd);
    }
    pass.finish(world);
}
