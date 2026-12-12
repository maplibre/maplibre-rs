//! Stencil commands that stop a command tuple when required tile resources are unavailable.

#![deny(missing_docs)]
use crate::{
    render::{
        pass_refs::PassFrameRefs,
        render_phase::{PhaseItem, RenderCommand, RenderCommandResult, TileMaskItem},
        tile_mesh::{GlobeTileMeshCache, TileMeshUsage},
        tile_view_pattern::WgpuTileViewPattern,
    },
    tcs::world::World,
};

pub(crate) mod stencil_groups;
pub(crate) mod translucent_draw;

/// Binds the stencil pipeline and the phase item's view or flat projection uniform.
pub struct SetMaskPipeline;
impl<P: PhaseItem> RenderCommand<P> for SetMaskPipeline {
    fn render<'w>(
        world: &'w World,
        item: &P,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let refs = pass.as_ref().as_ref();
        let (Some(pipeline), Some(projection_resources)) = (
            PassFrameRefs::resolve_mask_pipeline(refs, world),
            PassFrameRefs::resolve_projection(refs, world),
        ) else {
            return RenderCommandResult::Failure;
        };
        let binding = item.projection_binding();
        let Some(mask) = pipeline.for_globe(projection_resources.is_globe_active(binding)) else {
            return RenderCommandResult::Failure;
        };
        pass.set_pipeline(mask);
        pass.set_bind_group(0, projection_resources.bind_group_for(binding), &[]);
        RenderCommandResult::Success
    }
}

/// Draws an indexed tile mask using its current metadata range and cached mesh.
pub struct DrawMask;
impl RenderCommand<TileMaskItem> for DrawMask {
    fn render<'w>(
        world: &'w World,
        item: &TileMaskItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        Self::render_with_reference(
            world,
            item,
            pass,
            u32::from(item.source_shape.stencil_reference()),
        )
    }
}

impl DrawMask {
    fn render_prepared<'w>(
        world: &'w World,
        tile_view_pattern: &'w WgpuTileViewPattern,
        tile_mesh_cache: &'w GlobeTileMeshCache,
        item: &TileMaskItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
        reference: u32,
    ) -> RenderCommandResult {
        let tile_mask = &item.source_shape;
        let Some(mesh) = tile_mesh_cache.get(
            tile_mask.coords(),
            TileMeshUsage::Stencil,
            item.generate_borders,
        ) else {
            return RenderCommandResult::Failure;
        };

        pass.set_stencil_reference(reference);

        let whole = pass.base_vertex(world);
        pass.set_vertex_buffer(0, mesh.vertex_buffer().slice(..));
        let instances = if whole {
            let Some(tile_instance) = tile_mask.instance_index() else {
                return RenderCommandResult::Failure;
            };
            pass.set_vertex_buffer(1, tile_view_pattern.buffer().slice(..));
            tile_instance..tile_instance + 1
        } else {
            let Some(tile_view_pattern_buffer) = tile_mask.buffer_range() else {
                return RenderCommandResult::Failure;
            };
            pass.set_vertex_buffer(
                1,
                tile_view_pattern.buffer().slice(tile_view_pattern_buffer),
            );
            0..1
        };
        pass.set_index_buffer(mesh.index_buffer().slice(..), mesh.index_format());
        pass.draw_indexed(0..mesh.index_count(), 0, instances);

        RenderCommandResult::Success
    }

    fn render_with_reference<'w>(
        world: &'w World,
        item: &TileMaskItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
        reference: u32,
    ) -> RenderCommandResult {
        let refs = pass.as_ref().as_ref();
        let (Some(tile_view_pattern), Some(tile_mesh_cache)) = (
            PassFrameRefs::resolve_tile_view_pattern(refs, world),
            PassFrameRefs::resolve_tile_mesh_cache(refs, world),
        ) else {
            return RenderCommandResult::Failure;
        };
        Self::render_prepared(
            world,
            tile_view_pattern,
            tile_mesh_cache,
            item,
            pass,
            reference,
        )
    }
}

/// Binds the stencil pipeline, then draws the mask if all required resources are ready.
pub type DrawMasks = (SetMaskPipeline, DrawMask);
