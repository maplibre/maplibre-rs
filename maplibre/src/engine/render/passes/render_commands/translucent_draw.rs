//! Shared translucent phase drawing and symbol-depth copy helpers used across passes.

use crate::{
    render::{
        graph::{LayerPassHooks, RenderContext, SymbolPassHooks},
        render_commands::stencil_groups::{draw_group, same_layer, PassLayerState, StencilState},
        render_phase::{LayerItem, RenderPhase, TileMaskItem, TranslucentItem, UNSET_ENTRY_SLOT},
        tracked_pass::TrackedRenderPass,
        PassHookPoint,
    },
    tcs::world::World,
};

pub(crate) fn has_work(world: &World) -> bool {
    if world
        .resources
        .get::<RenderPhase<TranslucentItem>>()
        .is_some_and(|items| items.size() > 0)
    {
        return true;
    }
    world
        .resources
        .get::<crate::render::PassDrawHooks>()
        .is_some_and(|hooks| {
            hooks.has_active_work(PassHookPoint::TranslucentPassBegin, world)
                || hooks.has_active_work(PassHookPoint::TranslucentPassEnd, world)
        })
}

fn run_translucent_hooks<'w>(
    render_pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    point: PassHookPoint,
) {
    if let Some(hooks) = world.resources.get::<crate::render::PassDrawHooks>() {
        for hook in hooks.hooks(point) {
            if hook.has_work(world) {
                hook.draw(render_pass, world);
            }
        }
    }
}

#[inline]
fn same_translucent_chunk(a: &TranslucentItem, b: &TranslucentItem) -> bool {
    a.index == b.index
        && a.style_layer == b.style_layer
        && a.entry_slot != UNSET_ENTRY_SLOT
        && b.entry_slot != UNSET_ENTRY_SLOT
}

fn draw_translucent_chunk<'w>(
    render_pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    symbol_hooks: Option<SymbolPassHooks>,
    chunk: &'w [TranslucentItem],
) {
    if !symbol_hooks.is_some_and(|hooks| (hooks.try_draw_group)(world, chunk, render_pass)) {
        for item in chunk {
            item.draw_function.draw(render_pass, world, item);
        }
    }
}

type LayerGroups<'w> =
    std::iter::Peekable<std::slice::ChunkBy<'w, LayerItem, fn(&LayerItem, &LayerItem) -> bool>>;

fn draw_groups_before<'w>(
    render_pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    layer_hooks: Option<LayerPassHooks>,
    masks: (Option<&'w [TileMaskItem]>, bool),
    stencil_state: &mut StencilState<'w>,
    groups: &mut LayerGroups<'w>,
    before_index: Option<u32>,
) {
    while let Some(group) = groups.next_if(|group| {
        before_index.is_none_or(|limit| group.first().is_some_and(|first| first.index < limit))
    }) {
        draw_group(render_pass, world, layer_hooks, masks, stencil_state, group);
    }
}

fn draw_translucent_phase_items<'w>(
    render_pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    mask_items: &'w RenderPhase<TranslucentItem>,
    layer_state: PassLayerState<'w>,
) {
    log::trace!(
        "RenderPhase<TranslucentItem>::size() = {}",
        mask_items.size()
    );
    let masks = (layer_state.masks, layer_state.unique_stencils);
    let above = layer_state.above;
    let mut stencil_state = above
        .as_ref()
        .map_or(StencilState::Cleared, |above| above.stencil_state);
    let same: fn(&LayerItem, &LayerItem) -> bool = same_layer;
    let mut groups = above
        .as_ref()
        .map_or(&[][..], |above| above.items)
        .chunk_by(same)
        .peekable();
    let symbol_hooks = world.resources.get::<SymbolPassHooks>().copied();
    let layer_hooks = world.resources.get::<LayerPassHooks>().copied();
    let all_translucent = mask_items.into_iter().as_slice();
    for chunk in all_translucent.chunk_by(same_translucent_chunk) {
        let Some(first_item) = chunk.first() else {
            continue;
        };
        draw_groups_before(
            render_pass,
            world,
            layer_hooks,
            masks,
            &mut stencil_state,
            &mut groups,
            Some(first_item.index),
        );
        draw_translucent_chunk(render_pass, world, symbol_hooks, chunk);
    }
    draw_groups_before(
        render_pass,
        world,
        layer_hooks,
        masks,
        &mut stencil_state,
        &mut groups,
        None,
    );
}

pub(crate) fn draw_contents_inline<'w>(
    render_pass: &mut TrackedRenderPass<'w>,
    world: &'w World,
    layer_state: PassLayerState<'w>,
) {
    run_translucent_hooks(render_pass, world, PassHookPoint::TranslucentPassBegin);

    if let Some(mask_items) = world.resources.get::<RenderPhase<TranslucentItem>>() {
        draw_translucent_phase_items(render_pass, world, mask_items, layer_state);
    }

    run_translucent_hooks(render_pass, world, PassHookPoint::TranslucentPassEnd);
}

pub(crate) fn copy_symbol_depth_if_needed(
    render_context: &mut RenderContext,
    depth_texture: &wgpu::Texture,
    world: &World,
) {
    if !crate::render::graph::needs_symbol_depth_copy(world) {
        return;
    }
    if let Some(hooks) = world.resources.get::<SymbolPassHooks>() {
        (hooks.copy_depth)(render_context, depth_texture, world);
    }
}
