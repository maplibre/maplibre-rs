//! Extruded-polygon (`fill-extrusion`) pipeline binding and draw commands.

use super::{
    extrusion_pass,
    group_state::{valid_entry, VectorGroupResources, VectorGroupState},
};
use crate::{
    render::{
        pass_refs::PassFrameRefs,
        render_phase::{LayerDrawKind, LayerItem, PhaseItem, RenderCommand, RenderCommandResult},
        tracked_pass::TrackedRenderPass,
    },
    tcs::world::World,
};

pub(super) fn select_extrusion_pipeline<'a>(
    mode: &'a crate::vector::ExtrusionModePipelines,
    pass_kind: u8,
    entry: &crate::vector::resource::IndexEntry,
) -> Option<&'a wgpu::RenderPipeline> {
    let compact = !matches!(
        pass_kind,
        extrusion_pass::PATTERN | extrusion_pass::ELEVATION
    ) && entry.is_compact_extrusion();
    let uniform = entry.is_uniform_feature_metadata();
    if compact {
        match pass_kind {
            extrusion_pass::DEPTH => mode.compact_depth.as_ref(),
            extrusion_pass::COLOR => mode.compact_color.as_ref(),
            extrusion_pass::TRANSLUCENT_BACK => mode.compact_translucent_back.as_ref(),
            extrusion_pass::TRANSLUCENT_FRONT => mode.compact_translucent_front.as_ref(),
            _ => None,
        }
    } else {
        match pass_kind {
            extrusion_pass::DEPTH => mode.depth.as_ref().map(|p| p.select(uniform)),
            extrusion_pass::COLOR => mode.color.as_ref().map(|p| p.select(uniform)),
            extrusion_pass::ELEVATION => mode.elevation.as_ref().map(|p| p.select(uniform)),
            extrusion_pass::PATTERN => mode.pattern.as_ref().map(|p| p.select(uniform)),
            extrusion_pass::TRANSLUCENT_BACK => {
                mode.translucent_back.as_ref().map(|p| p.select(uniform))
            }
            extrusion_pass::TRANSLUCENT_FRONT => {
                mode.translucent_front.as_ref().map(|p| p.select(uniform))
            }
            _ => None,
        }
    }
}

pub(super) fn is_extrusion_kind(kind: LayerDrawKind) -> bool {
    matches!(
        kind,
        LayerDrawKind::ExtrusionDepth
            | LayerDrawKind::ExtrusionColor
            | LayerDrawKind::ExtrusionElevationColor
            | LayerDrawKind::ExtrusionPatternColor
            | LayerDrawKind::ExtrusionTranslucentBack
            | LayerDrawKind::ExtrusionTranslucentFront
    )
}

pub(super) fn draw_extrusion_subchunk<'w>(
    res: &VectorGroupResources<'w>,
    pipeline: &'w crate::vector::ExtrusionPipeline,
    (patterns, elevations): (
        Option<&'w crate::vector::pattern::PatternResources>,
        Option<&'w crate::vector::extrusion_elevation::ExtrusionElevationResources>,
    ),
    sub: &[LayerItem],
    forced_kind: Option<LayerDrawKind>,
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    let Some(first) = sub.first() else {
        return;
    };
    let kind = forced_kind.unwrap_or(first.draw_kind);
    let pass_kind = match kind {
        LayerDrawKind::ExtrusionDepth => extrusion_pass::DEPTH,
        LayerDrawKind::ExtrusionColor => extrusion_pass::COLOR,
        LayerDrawKind::ExtrusionElevationColor => extrusion_pass::ELEVATION,
        LayerDrawKind::ExtrusionPatternColor => extrusion_pass::PATTERN,
        LayerDrawKind::ExtrusionTranslucentBack => extrusion_pass::TRANSLUCENT_BACK,
        LayerDrawKind::ExtrusionTranslucentFront => extrusion_pass::TRANSLUCENT_FRONT,
        _ => {
            for item in sub {
                item.draw_function.draw(pass, res.world, item);
                state.reset();
            }
            return;
        }
    };
    let is_pattern = pass_kind == extrusion_pass::PATTERN;
    let is_elevation = pass_kind == extrusion_pass::ELEVATION;
    if is_pattern {
        let Some(patterns) = patterns else {
            return;
        };
        match patterns.binding(first.style_layer) {
            Some(binding) => pass.set_bind_group(1, binding, &[]),
            None if patterns.is_per_feature(first.style_layer) => {}
            None => return,
        }
    } else if is_elevation {
        let Some(binding) = elevations.and_then(|res| res.binding(first.style_layer)) else {
            return;
        };
        pass.set_bind_group(1, binding, &[]);
    }
    for item in sub {
        let Some(mode) =
            pipeline.for_globe(res.projection_resources.is_globe_active(item.projection))
        else {
            continue;
        };
        let Some(entry) = valid_entry(res.buffer_pool, item) else {
            continue;
        };
        let Some(selected) = select_extrusion_pipeline(mode, pass_kind, entry) else {
            continue;
        };
        let has_feature_slot = is_pattern || is_elevation || !entry.is_compact_extrusion();
        let feature_slot = has_feature_slot.then_some(3);
        state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection_resources);
        let _ = state.draw_entry(res, item, entry, pass, (feature_slot, is_pattern));
    }
}

/// Binds one pass of the extrusion pipeline (selecting the 8-byte compact pipeline when the entry
/// uses uniform height/base encoding) and the item's view or flat projection.
pub struct SetExtrusionPipeline<const PASS: u8>;

impl<const PASS: u8> RenderCommand<LayerItem> for SetExtrusionPipeline<PASS> {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let refs = pass.as_ref().as_ref();
        let (Some(pipeline), Some(projection_resources)) = (
            super::resolve_extrusion_pipeline(refs, world),
            PassFrameRefs::resolve_projection(refs, world),
        ) else {
            return RenderCommandResult::Failure;
        };

        let Some(mode) =
            pipeline.for_globe(projection_resources.is_globe_active(item.projection_binding()))
        else {
            return RenderCommandResult::Failure;
        };
        let Some(entry) = super::resolve_vector_entry(refs, world, item) else {
            return RenderCommandResult::Failure;
        };
        let Some(selected) = select_extrusion_pipeline(mode, PASS, entry) else {
            return RenderCommandResult::Failure;
        };
        pass.set_pipeline(selected);
        pass.set_bind_group(
            0,
            projection_resources.bind_group_for(item.projection_binding()),
            &[],
        );
        RenderCommandResult::Success
    }
}

/// Clears bit 7 (`STENCIL_MARK`) across the viewport in a single 3-vertex fullscreen triangle.
pub struct DrawExtrusionStencilClear;
impl RenderCommand<LayerItem> for DrawExtrusionStencilClear {
    fn render<'w>(
        world: &'w World,
        _item: &LayerItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let Some(pipeline) = super::resolve_extrusion_pipeline(pass.as_ref().as_ref(), world)
        else {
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
