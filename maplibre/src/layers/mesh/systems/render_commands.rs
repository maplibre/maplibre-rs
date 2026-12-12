//! Render pass commands and batched layer-group drawing for 3D landmark meshes.

use crate::{
    mesh::{MeshBufferPool, MeshModePipelines, MeshPipeline},
    render::{
        eventually::Eventually,
        pass_refs::{DomainPassSlot, PassFrameRefs},
        projection::ProjectionGpuResources,
        render_phase::{
            LayerDrawKind, LayerItem, ProjectionBinding, RenderCommand, RenderCommandResult,
        },
        resource::SlabBindCache,
        tile_view_pattern::WgpuTileViewPattern,
        tracked_pass::TrackedRenderPass,
    },
    tcs::world::World,
};

#[inline]
fn resolve_mesh_pipeline<'w>(
    refs: Option<&PassFrameRefs<'w>>,
    world: &'w World,
) -> Option<&'w MeshPipeline> {
    PassFrameRefs::resolve_slot(refs, DomainPassSlot::MeshPipeline, || {
        match world.resources.get::<Eventually<MeshPipeline>>() {
            Some(Eventually::Initialized(pipeline)) => Some(pipeline),
            _ => None,
        }
    })
}

fn select_pipeline(mode: &MeshModePipelines, kind: LayerDrawKind) -> Option<&wgpu::RenderPipeline> {
    match kind {
        LayerDrawKind::MeshOpaque => mode.opaque.as_ref(),
        LayerDrawKind::MeshDepth => mode.depth.as_ref(),
        LayerDrawKind::MeshColor => mode.color.as_ref(),
        _ => None,
    }
}

struct MeshGroupResources<'w> {
    world: &'w World,
    projection: &'w ProjectionGpuResources,
    pool: &'w MeshBufferPool,
    tile_view_pattern: &'w WgpuTileViewPattern,
    pipeline: &'w MeshPipeline,
    whole: bool,
}

#[derive(Default)]
struct MeshGroupState {
    last_pipeline: Option<*const wgpu::RenderPipeline>,
    last_proj: Option<ProjectionBinding>,
    stencil_zero_set: bool,
    slabs: SlabBindCache,
}

impl MeshGroupState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn bind_pipeline_and_proj<'w>(
        &mut self,
        pass: &mut TrackedRenderPass<'w>,
        pipeline: &'w wgpu::RenderPipeline,
        proj: ProjectionBinding,
        proj_res: &'w ProjectionGpuResources,
    ) {
        if !self
            .last_pipeline
            .is_some_and(|prev| std::ptr::eq(prev, pipeline))
        {
            pass.set_pipeline(pipeline);
            self.last_pipeline = Some(pipeline);
        }
        if self.last_proj != Some(proj) {
            pass.set_bind_group(0, proj_res.bind_group_for(proj), &[]);
            self.last_proj = Some(proj);
        }
    }
}

/// Batches a contiguous 3D mesh layer group (opaque single-pass or depth -> color -> clear).
pub(crate) fn try_draw_mesh_group<'w>(
    world: &'w World,
    group: &[LayerItem],
    pass: &mut TrackedRenderPass<'w>,
) -> bool {
    let (Some(projection), Some(pool), Some(tile_view_pattern), Some(pipeline)) = ({
        let refs = pass.as_ref().as_ref();
        (
            PassFrameRefs::resolve_projection(refs, world),
            PassFrameRefs::resolve_mesh_pool(refs, world),
            PassFrameRefs::resolve_tile_view_pattern(refs, world),
            resolve_mesh_pipeline(refs, world),
        )
    }) else {
        return true;
    };
    let res = MeshGroupResources {
        world,
        projection,
        pool,
        tile_view_pattern,
        pipeline,
        whole: pass.base_vertex(world),
    };
    let mut state = MeshGroupState::default();
    for sub in group.chunk_by(|a, b| a.draw_kind == b.draw_kind) {
        let Some(first) = sub.first() else {
            continue;
        };
        match first.draw_kind {
            LayerDrawKind::MeshOpaque | LayerDrawKind::MeshDepth | LayerDrawKind::MeshColor => {
                draw_mesh_subchunk(&res, sub, first.draw_kind, &mut state, pass);
            }
            _ => {
                for item in sub {
                    item.draw_function.draw(pass, res.world, item);
                    state.reset();
                }
            }
        }
    }
    true
}

fn draw_mesh_subchunk<'w>(
    res: &MeshGroupResources<'w>,
    sub: &[LayerItem],
    kind: LayerDrawKind,
    state: &mut MeshGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    if kind == LayerDrawKind::MeshColor && !state.stencil_zero_set {
        pass.set_stencil_reference(0);
        state.stencil_zero_set = true;
    }
    for item in sub {
        let globe = res.projection.is_globe_active(item.projection);
        let Some(mode) = res.pipeline.for_globe(globe) else {
            continue;
        };
        let Some(selected) = select_pipeline(mode, kind) else {
            continue;
        };
        let Some(entry) =
            res.pool
                .as_ref()
                .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)
        else {
            continue;
        };
        let usable = entry.indices_range().len() as u32;
        if usable == 0 {
            continue;
        }
        let Some(tvp_range) = item.source_shape.buffer_range() else {
            continue;
        };
        state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection);
        let (first, base_vertex) =
            res.pool
                .bind_layer_cached(pass, entry, (Some(3), res.whole), &mut state.slabs);
        pass.set_vertex_buffer(1, res.tile_view_pattern.buffer().slice(tvp_range));
        pass.set_vertex_buffer(
            2,
            res.pool
                .metadata_for(entry)
                .slice(entry.layer_metadata_buffer_range()),
        );
        let (start, end) = match item.run {
            Some(run) if run.end != u32::MAX => (run.start.min(usable), run.end.min(usable)),
            _ => (0, usable),
        };
        if start < end {
            pass.draw_indexed(first + start..first + end, base_vertex, 0..1);
        }
    }
}

/// Draws a single opaque 3D landmark mesh tile item.
pub(crate) struct DrawMeshOpaque;
impl RenderCommand<LayerItem> for DrawMeshOpaque {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if try_draw_mesh_group(world, std::slice::from_ref(item), pass) {
            RenderCommandResult::Success
        } else {
            RenderCommandResult::Failure
        }
    }
}

/// Draws a translucent 3D landmark mesh tile item into the reversed-Z depth buffer only.
pub(crate) struct DrawMeshDepth;
impl RenderCommand<LayerItem> for DrawMeshDepth {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if try_draw_mesh_group(world, std::slice::from_ref(item), pass) {
            RenderCommandResult::Success
        } else {
            RenderCommandResult::Failure
        }
    }
}

/// Draws a translucent 3D landmark mesh tile item at its nearest depth, shaded once per pixel.
pub(crate) struct DrawMeshColor;
impl RenderCommand<LayerItem> for DrawMeshColor {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if try_draw_mesh_group(world, std::slice::from_ref(item), pass) {
            RenderCommandResult::Success
        } else {
            RenderCommandResult::Failure
        }
    }
}

/// Clears stencil bit 7 (`STENCIL_MARK`) after a translucent 3D mesh layer finishes drawing.
pub(crate) struct DrawMeshStencilClear;
impl RenderCommand<LayerItem> for DrawMeshStencilClear {
    fn render<'w>(
        world: &'w World,
        _item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let Some(pipeline) = resolve_mesh_pipeline(pass.as_ref().as_ref(), world) else {
            return RenderCommandResult::Failure;
        };
        let Some(clear_mark) = pipeline.clear_mark.as_ref() else {
            return RenderCommandResult::Failure;
        };
        pass.set_pipeline(clear_mark);
        pass.draw(0..3, 0..1);
        RenderCommandResult::Success
    }
}
