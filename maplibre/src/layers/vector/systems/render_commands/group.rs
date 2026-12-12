//! Layer-group fast path resolving vector pipelines, projection and slab bindings once per layer.

use super::{
    group_state::{valid_entry, VectorGroupResources, VectorGroupState},
    line_mode_for_entry, overlaps, resolve_circle_pipeline, resolve_extrusion_elevation,
    resolve_extrusion_pipeline, resolve_line_dashes, resolve_line_pipeline,
    resolve_pattern_resources, resolve_terrain_active, resolve_terrain_resources,
    resolve_vector_pipeline, resolve_vector_pool, terrain_tile_has_finer_vector_cover, LineMode,
};
use crate::{
    render::{
        pass_refs::PassFrameRefs,
        projection::ProjectionGpuResources,
        render_phase::{LayerDrawKind, LayerItem, ProjectionBinding},
        tracked_pass::TrackedRenderPass,
    },
    tcs::world::World,
    vector::LinePipeline,
};

fn draw_fill_group<'w>(
    res: &VectorGroupResources<'w>,
    pipeline: &'w crate::vector::VectorPipeline,
    group: &[LayerItem],
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    for item in group {
        let Some(entry) = valid_entry(res.buffer_pool, item) else {
            continue;
        };
        let globe = res.projection_resources.is_globe_active(item.projection);
        let compact = entry.compact_format();
        let unmasked = item.mask_group == crate::render::render_phase::MaskGroup::Unmasked;
        let Some(selected) = pipeline.select(
            globe,
            entry.is_opaque_color(),
            entry.is_uniform_feature_metadata(),
            compact,
            unmasked,
        ) else {
            continue;
        };
        state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection_resources);
        let _ = state.draw_entry(
            res,
            item,
            entry,
            pass,
            ((!compact.is_compact()).then_some(3), false),
        );
    }
}

fn draw_circle_group<'w>(
    res: &VectorGroupResources<'w>,
    pipeline: &'w crate::vector::CirclePipeline,
    group: &[LayerItem],
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    for item in group {
        let Some(entry) = valid_entry(res.buffer_pool, item) else {
            continue;
        };
        let Some(selected) = pipeline.select_entry(Some(entry)) else {
            continue;
        };
        state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection_resources);
        let _ = state.draw_entry(res, item, entry, pass, (Some(3), false));
    }
}

fn draw_pattern_group<'w>(
    res: &VectorGroupResources<'w>,
    patterns: &'w crate::vector::pattern::PatternResources,
    group: &[LayerItem],
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    let Some(first) = group.first() else {
        return;
    };
    let binding = patterns.binding(first.style_layer);
    if (binding.is_none() && !patterns.is_per_feature(first.style_layer))
        || !patterns.has_pipeline()
    {
        return;
    }
    if let Some(binding) = binding {
        pass.set_bind_group(1, binding, &[]);
    }
    for item in group {
        let Some(entry) = valid_entry(res.buffer_pool, item) else {
            continue;
        };
        let Some(pipeline) = patterns.select_pipeline(entry.is_uniform_feature_metadata()) else {
            continue;
        };
        state.bind_pipeline_and_proj(pass, pipeline, item.projection, res.projection_resources);
        let _ = state.draw_entry(res, item, entry, pass, (Some(3), true));
    }
}

fn select_line_pipeline<'w>(
    pipeline: &'w LinePipeline,
    proj_res: &ProjectionGpuResources,
    proj: ProjectionBinding,
    mode: LineMode,
    (is_plain, uniform, unmasked): (bool, bool, bool),
) -> Option<(&'w wgpu::RenderPipeline, bool)> {
    let (chosen, needs_dash_group) = match mode {
        LineMode::Flat => {
            let globe = proj_res.is_globe_active(proj);
            let flat_styled = if !globe && unmasked {
                pipeline.flat_unmasked.as_ref()
            } else {
                pipeline.flat.as_ref()
            };
            if is_plain {
                let plain = if globe {
                    pipeline.globe_plain.as_ref()
                } else if unmasked {
                    pipeline.flat_plain_unmasked.as_ref()
                } else {
                    pipeline.flat_plain.as_ref()
                };
                if let Some(plain) = plain {
                    (Some(plain), false)
                } else {
                    (flat_styled, true)
                }
            } else {
                (flat_styled, true)
            }
        }
        LineMode::Structure => (pipeline.structure.as_ref(), true),
        LineMode::Elevated => (pipeline.elevated.as_ref(), true),
        LineMode::Terrain => (pipeline.terrain.as_ref(), true),
    };
    chosen.map(|pair| (pair.select(uniform), needs_dash_group))
}

type LineEnv<'w> = (
    &'w LinePipeline,
    Option<&'w crate::vector::line_dash::LineDashResources>,
    bool,
    Option<&'w crate::terrain::resources::TerrainResources>,
);

fn draw_line_group<'w>(
    res: &VectorGroupResources<'w>,
    (pipeline, dashes, terrain_active, terrain_res): LineEnv<'w>,
    group: &[LayerItem],
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    let Some(first) = group.first() else {
        return;
    };
    let style_layer = first.style_layer;
    let layer_plain_solid = dashes.is_some_and(|d| d.is_plain_solid(style_layer));
    let mut cached_mode: Option<LineMode> = None;
    let mut dash_bound = false;
    for item in group {
        let Some(entry) = valid_entry(res.buffer_pool, item) else {
            continue;
        };
        let mode =
            *cached_mode.get_or_insert_with(|| line_mode_for_entry(Some(entry), terrain_active));
        let Some((selected, needs_dash)) = select_line_pipeline(
            pipeline,
            res.projection_resources,
            item.projection,
            mode,
            (
                item.run.is_none() && layer_plain_solid,
                entry.is_uniform_feature_metadata(),
                item.mask_group == crate::render::render_phase::MaskGroup::Unmasked,
            ),
        ) else {
            continue;
        };
        if needs_dash {
            let Some(dashes) = dashes else {
                continue;
            };
            if !dash_bound {
                let is_drape = pass.as_ref().as_ref().is_some_and(PassFrameRefs::is_drape);
                pass.set_bind_group(1, dashes.binding_for_pass(style_layer, is_drape), &[]);
                dash_bound = true;
            }
        }
        if mode == LineMode::Terrain {
            let Some(terrain) = terrain_res else {
                continue;
            };
            state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection_resources);
            draw_terrain_line_item(res, terrain, item, entry, state, pass);
        } else {
            state.bind_pipeline_and_proj(pass, selected, item.projection, res.projection_resources);
            let _ = state.draw_entry(res, item, entry, pass, (Some(3), true));
        }
    }
}

fn draw_terrain_line_item<'w>(
    res: &VectorGroupResources<'w>,
    terrain: &'w crate::terrain::resources::TerrainResources,
    item: &LayerItem,
    entry: &'w crate::vector::resource::IndexEntry,
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) {
    let tile = item.source_shape.coords();
    let within = item.source_shape.within_tile();
    let active_tile = within.unwrap_or(tile);
    if terrain
        .try_for_each_draw(|draw_coords, bind_group, uniform_offset| {
            if !overlaps(draw_coords, active_tile)
                || terrain_tile_has_finer_vector_cover(
                    res.tile_view_pattern,
                    res.buffer_pool,
                    item.style_layer,
                    item.source_shape.wrap,
                    tile,
                    within,
                    draw_coords,
                )
            {
                return Ok(());
            }
            pass.set_bind_group(2, bind_group, &[uniform_offset]);
            if state.draw_entry(res, item, entry, pass, (Some(3), true)) {
                Ok(())
            } else {
                Err(())
            }
        })
        .is_err()
    {}
}

/// Batches a contiguous vector style-layer group, resolving frame refs and pipelines once per layer.
pub(crate) fn try_draw_vector_group<'w>(
    world: &'w World,
    group: &[LayerItem],
    pass: &mut TrackedRenderPass<'w>,
) -> bool {
    let Some(first) = group.first() else {
        return false;
    };
    if first.draw_kind == LayerDrawKind::Raster
        || (first.draw_kind == LayerDrawKind::Other
            && !group
                .iter()
                .any(|item| super::extrusion::is_extrusion_kind(item.draw_kind)))
    {
        return false;
    }
    try_draw_vector_group_inner(world, group, pass, first.draw_kind, None)
}

pub(super) fn try_draw_vector_group_with_kind<'w>(
    world: &'w World,
    group: &[LayerItem],
    pass: &mut TrackedRenderPass<'w>,
    draw_kind: LayerDrawKind,
) -> bool {
    try_draw_vector_group_inner(world, group, pass, draw_kind, Some(draw_kind))
}

fn dispatch_line_group<'w>(
    res: &VectorGroupResources<'w>,
    group: &[LayerItem],
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) -> bool {
    let (pipeline, dashes, terrain_active, terrain_res) = {
        let refs = pass.as_ref().as_ref();
        let Some(pipeline) = resolve_line_pipeline(refs, res.world) else {
            return false;
        };
        let dashes = resolve_line_dashes(refs, res.world);
        let terrain_active = resolve_terrain_active(refs, res.world);
        let terrain_res = terrain_active
            .then(|| resolve_terrain_resources(refs, res.world))
            .flatten();
        (pipeline, dashes, terrain_active, terrain_res)
    };
    draw_line_group(
        res,
        (pipeline, dashes, terrain_active, terrain_res),
        group,
        state,
        pass,
    );
    true
}

fn dispatch_extrusion_group<'w>(
    res: &VectorGroupResources<'w>,
    group: &[LayerItem],
    (draw_kind, forced_kind): (LayerDrawKind, Option<LayerDrawKind>),
    state: &mut VectorGroupState,
    pass: &mut TrackedRenderPass<'w>,
) -> bool {
    let (pipeline, patterns, elevations) = {
        let refs = pass.as_ref().as_ref();
        let Some(pipeline) = resolve_extrusion_pipeline(refs, res.world) else {
            return false;
        };
        let patterns = (draw_kind == LayerDrawKind::ExtrusionPatternColor
            || group
                .iter()
                .any(|i| i.draw_kind == LayerDrawKind::ExtrusionPatternColor))
        .then(|| resolve_pattern_resources(refs, res.world))
        .flatten();
        let elevations = (draw_kind == LayerDrawKind::ExtrusionElevationColor
            || group
                .iter()
                .any(|i| i.draw_kind == LayerDrawKind::ExtrusionElevationColor))
        .then(|| resolve_extrusion_elevation(refs, res.world))
        .flatten();
        (pipeline, patterns, elevations)
    };
    if forced_kind.is_some() {
        super::extrusion::draw_extrusion_subchunk(
            res,
            pipeline,
            (patterns, elevations),
            group,
            forced_kind,
            state,
            pass,
        );
    } else {
        for sub in group.chunk_by(|a, b| a.draw_kind == b.draw_kind) {
            super::extrusion::draw_extrusion_subchunk(
                res,
                pipeline,
                (patterns, elevations),
                sub,
                None,
                state,
                pass,
            );
        }
    }
    true
}

fn try_draw_vector_group_inner<'w>(
    world: &'w World,
    group: &[LayerItem],
    pass: &mut TrackedRenderPass<'w>,
    draw_kind: LayerDrawKind,
    forced_kind: Option<LayerDrawKind>,
) -> bool {
    let (Some(projection_resources), Some(buffer_pool), Some(tile_view_pattern)) = ({
        let refs = pass.as_ref().as_ref();
        (
            PassFrameRefs::resolve_projection(refs, world),
            resolve_vector_pool(refs, world),
            PassFrameRefs::resolve_tile_view_pattern(refs, world),
        )
    }) else {
        return forced_kind.is_none();
    };
    let res = VectorGroupResources {
        world,
        projection_resources,
        buffer_pool,
        tile_view_pattern,
        whole: pass.base_vertex(world),
    };
    let mut state = VectorGroupState::default();
    let ok = match draw_kind {
        LayerDrawKind::VectorFill => {
            let p = resolve_vector_pipeline(pass.as_ref().as_ref(), world);
            p.map(|p| draw_fill_group(&res, p, group, &mut state, pass))
                .is_some()
        }
        LayerDrawKind::VectorLine => dispatch_line_group(&res, group, &mut state, pass),
        LayerDrawKind::VectorCircle => {
            let p = resolve_circle_pipeline(pass.as_ref().as_ref(), world);
            p.map(|p| draw_circle_group(&res, p, group, &mut state, pass))
                .is_some()
        }
        LayerDrawKind::VectorPattern => {
            let p = resolve_pattern_resources(pass.as_ref().as_ref(), world);
            p.map(|p| draw_pattern_group(&res, p, group, &mut state, pass))
                .is_some()
        }
        LayerDrawKind::Raster => return false,
        _ => dispatch_extrusion_group(&res, group, (draw_kind, forced_kind), &mut state, pass),
    };
    ok || forced_kind.is_none()
}

/// Fused command binding the extrusion pipeline and drawing the extruded bucket in one query and
/// entry lookup.
pub struct DrawExtrusion<const PASS: u8, const RUNS: bool = false>;
impl<const PASS: u8, const RUNS: bool> crate::render::render_phase::RenderCommand<LayerItem>
    for DrawExtrusion<PASS, RUNS>
{
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut TrackedRenderPass<'w>,
    ) -> crate::render::render_phase::RenderCommandResult {
        use super::extrusion_pass;
        let kind = match PASS {
            extrusion_pass::DEPTH => LayerDrawKind::ExtrusionDepth,
            extrusion_pass::COLOR => LayerDrawKind::ExtrusionColor,
            extrusion_pass::ELEVATION => LayerDrawKind::ExtrusionElevationColor,
            extrusion_pass::PATTERN => LayerDrawKind::ExtrusionPatternColor,
            extrusion_pass::TRANSLUCENT_BACK => LayerDrawKind::ExtrusionTranslucentBack,
            extrusion_pass::TRANSLUCENT_FRONT => LayerDrawKind::ExtrusionTranslucentFront,
            _ => return crate::render::render_phase::RenderCommandResult::Failure,
        };
        let _ = RUNS;
        if try_draw_vector_group_with_kind(world, std::slice::from_ref(item), pass, kind) {
            crate::render::render_phase::RenderCommandResult::Success
        } else {
            crate::render::render_phase::RenderCommandResult::Failure
        }
    }
}

/// Draws an extruded bucket into depth only.
pub type DrawExtrusionDepth = DrawExtrusion<{ super::extrusion_pass::DEPTH }>;
/// Draws an extruded bucket where its depth pass left the nearest surface, once per pixel.
pub type DrawExtrusionColor = DrawExtrusion<{ super::extrusion_pass::COLOR }>;
/// Draws an extruded bucket shaded with per-fragment `["elevation"]` stops, once per pixel.
pub type DrawExtrusionElevationColor = DrawExtrusion<{ super::extrusion_pass::ELEVATION }>;
/// Draws an extruded bucket from an image, once per pixel.
pub type DrawExtrusionPatternColor = DrawExtrusion<{ super::extrusion_pass::PATTERN }, true>;
/// Draws the back-facing shell of a translucent 3D volume bucket.
pub type DrawExtrusionTranslucentBack = DrawExtrusion<{ super::extrusion_pass::TRANSLUCENT_BACK }>;
/// Draws the front-facing shell of a translucent 3D volume bucket.
pub type DrawExtrusionTranslucentFront =
    DrawExtrusion<{ super::extrusion_pass::TRANSLUCENT_FRONT }>;
