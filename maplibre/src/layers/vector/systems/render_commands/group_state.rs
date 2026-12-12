//! Shared batching state and geometry binding helpers for vector and extrusion layer groups.

use super::draw_vector_tile_runs;
use crate::{
    render::{
        projection::ProjectionGpuResources,
        render_phase::{LayerItem, ProjectionBinding},
        resource::SlabBindCache,
        tile_view_pattern::WgpuTileViewPattern,
        tracked_pass::TrackedRenderPass,
    },
    tcs::world::World,
    vector::{resource::IndexEntry, VectorBufferPool},
};

pub(super) struct VectorGroupResources<'w> {
    pub(super) world: &'w World,
    pub(super) projection_resources: &'w ProjectionGpuResources,
    pub(super) buffer_pool: &'w VectorBufferPool,
    pub(super) tile_view_pattern: &'w WgpuTileViewPattern,
    pub(super) whole: bool,
}

#[derive(Default)]
pub(super) struct VectorGroupState {
    last_pipeline: Option<*const wgpu::RenderPipeline>,
    last_proj: Option<ProjectionBinding>,
    last_stencil: Option<u32>,
    slabs: SlabBindCache,
}

impl VectorGroupState {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub(super) fn bind_pipeline_and_proj<'w>(
        &mut self,
        pass: &mut TrackedRenderPass<'w>,
        pipeline: &'w wgpu::RenderPipeline,
        proj: ProjectionBinding,
        proj_res: &'w ProjectionGpuResources,
    ) {
        let same_pipeline = self
            .last_pipeline
            .is_some_and(|prev| std::ptr::eq(prev, pipeline));
        if !same_pipeline {
            pass.set_pipeline(pipeline);
            self.last_pipeline = Some(pipeline);
        }
        if self.last_proj != Some(proj) {
            pass.set_bind_group(0, proj_res.bind_group_for(proj), &[]);
            self.last_proj = Some(proj);
        }
    }

    pub(super) fn draw_entry<'w>(
        &mut self,
        res: &VectorGroupResources<'w>,
        item: &LayerItem,
        entry: &'w IndexEntry,
        pass: &mut TrackedRenderPass<'w>,
        (feature_slot, runs): (Option<u32>, bool),
    ) -> bool {
        let Some(tvp_range) = item.source_shape.buffer_range() else {
            return false;
        };
        let skip_stencil = !res.projection_resources.is_globe_active(item.projection)
            && crate::render::render_bundle::is_bundle_eligible_item(item);
        if !skip_stencil {
            let reference = u32::from(item.source_shape.stencil_reference());
            if self.last_stencil != Some(reference) {
                pass.set_stencil_reference(reference);
                self.last_stencil = Some(reference);
            }
        }
        let (first, base_vertex) = res.buffer_pool.bind_layer_cached(
            pass,
            entry,
            (feature_slot, res.whole),
            &mut self.slabs,
        );
        pass.set_vertex_buffer(1, res.tile_view_pattern.buffer().slice(tvp_range));
        pass.set_vertex_buffer(
            2,
            res.buffer_pool
                .metadata_for(entry)
                .slice(entry.layer_metadata_buffer_range()),
        );
        draw_vector_tile_runs(
            res.world,
            res.buffer_pool,
            res.whole,
            item,
            entry,
            pass,
            (first, base_vertex, 0..1),
            runs,
        );
        true
    }
}

#[inline]
pub(super) fn valid_entry<'w>(
    pool: &'w VectorBufferPool,
    item: &LayerItem,
) -> Option<&'w IndexEntry> {
    let entry = pool
        .as_ref()
        .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)?;
    if entry.indices_buffer_range().is_empty() {
        tracing::error!("Tried to draw a vector tile without any vertices");
        return None;
    }
    Some(entry)
}
