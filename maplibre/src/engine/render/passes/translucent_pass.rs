use std::ops::Deref;

use wgpu::StoreOp;

use crate::{
    render::{
        graph::{Node, RenderContext},
        render_commands::translucent_draw::{
            copy_symbol_depth_if_needed, draw_contents_inline, has_work,
        },
        Eventually::Initialized,
        RenderResources,
    },
    tcs::world::World,
};

pub struct TranslucentPassNode {}

impl TranslucentPassNode {
    pub fn new() -> Self {
        Self {}
    }
}

fn translucent_color_attachment<'a>(
    render_target: &'a crate::render::resource::TextureView,
    multisampling_texture: &'a Option<crate::render::resource::Texture>,
) -> wgpu::RenderPassColorAttachment<'a> {
    if let Some(texture) = multisampling_texture {
        wgpu::RenderPassColorAttachment {
            depth_slice: None,
            view: texture,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                // Resolved into `render_target`; discarding the transient MSAA surface avoids
                // writing multisampled tile memory back to DRAM on mobile TBDR GPUs.
                store: StoreOp::Discard,
            },
            resolve_target: Some(render_target.deref()),
        }
    } else {
        wgpu::RenderPassColorAttachment {
            depth_slice: None,
            view: render_target.deref(),
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: StoreOp::Store,
            },
            resolve_target: None,
        }
    }
}

fn translucent_depth_attachment(
    depth_view: &wgpu::TextureView,
    needs_depth_after_pass: bool,
) -> wgpu::RenderPassDepthStencilAttachment<'_> {
    let store = if needs_depth_after_pass {
        StoreOp::Store
    } else {
        StoreOp::Discard
    };
    wgpu::RenderPassDepthStencilAttachment {
        view: depth_view,
        depth_ops: Some(wgpu::Operations {
            load: wgpu::LoadOp::Load,
            store,
        }),
        stencil_ops: Some(wgpu::Operations {
            load: wgpu::LoadOp::Load,
            store,
        }),
    }
}

impl Node for TranslucentPassNode {
    fn writes_custom_scene_depth(&self) -> bool {
        false
    }

    fn has_active_work(&self, _state: &RenderResources, world: &World) -> bool {
        has_work(world)
    }

    fn run(&self, render_context: &mut RenderContext, state: &RenderResources, world: &World) {
        if render_context.inline_translucent_pass || !has_work(world) {
            return;
        }
        let layer_state =
            crate::render::render_commands::stencil_groups::resolve_pass_layer_state(world);
        let above_items = layer_state
            .above
            .as_ref()
            .map_or(&[][..], |above| above.items);
        if let Some(composite) = world
            .resources
            .get::<crate::render::layer_composite::LayerCompositeResources>()
            && crate::render::layer_composite::has_active_blends(composite, above_items)
        {
            let needs_copy =
                crate::render::layer_composite::frame_needs_backdrop_copy(composite, above_items)
                    && !render_context.between_main_and_translucent_has_work;
            if composite.is_ready(needs_copy) {
                crate::render::layer_composite::translucent::run_translucent_pass_with_blends(
                    render_context,
                    state,
                    world,
                    composite,
                    layer_state,
                );
                return;
            }
        }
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
        copy_symbol_depth_if_needed(render_context, depth_texture.as_ref(), world);
        let color_attachment = translucent_color_attachment(render_target, multisampling_texture);
        let needs_depth_after_pass = state.eye_depth_target.is_some()
            || matches!(state.depth_readout_texture, Initialized(_));
        let depth_stencil_attachment =
            translucent_depth_attachment(depth_texture, needs_depth_after_pass);
        let render_pass =
            render_context
                .command_encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    multiview_mask: None,
                    label: cfg!(debug_assertions).then_some("translucent_pass"),
                    color_attachments: &[Some(color_attachment)],
                    depth_stencil_attachment: Some(depth_stencil_attachment),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
        let domains = crate::render::render_commands::stencil_groups::layer_items_ref_domains(
            above_items,
            crate::render::pass_refs::PassFrameRefs::DOMAIN_SDF
                | crate::render::pass_refs::PassFrameRefs::DOMAIN_TERRAIN,
        );
        let frame_refs = crate::render::pass_refs::PassFrameRefs::from_world_for(world, domains);
        let mut render_pass = crate::render::tracked_pass::TrackedRenderPass::new(render_pass)
            .with_frame_refs(frame_refs);
        draw_contents_inline(&mut render_pass, world, layer_state);
        render_pass.finish(world);
    }
}
