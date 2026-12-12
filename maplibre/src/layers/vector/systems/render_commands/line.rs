//! Line pipeline selection and terrain-draped line rendering commands.

use super::{line_mode_for_entry, DrawVectorTile, LineMode};
use crate::{
    render::{
        pass_refs::PassFrameRefs,
        projection::ProjectionGpuResources,
        render_phase::{LayerItem, PhaseItem, RenderCommand, RenderCommandResult},
        tile_view_pattern::WgpuTileViewPattern,
    },
    tcs::world::World,
    vector::{LinePipeline, VectorBufferPool},
};

/// Binds the line pipeline and dash atlas; elevated structures and lines on the terrain surface
/// use depth-aware drawing on terrain.
pub struct SetLineTilePipeline;

impl RenderCommand<LayerItem> for SetLineTilePipeline {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let refs = pass.as_ref().as_ref();
        let (Some(pipeline), Some(projection_resources)) = (
            super::resolve_line_pipeline(refs, world),
            PassFrameRefs::resolve_projection(refs, world),
        ) else {
            return RenderCommandResult::Failure;
        };

        let entry = super::resolve_vector_entry(refs, world, item);
        let terrain = super::resolve_terrain_active(refs, world);
        let mode = line_mode_for_entry(entry, terrain);
        let dashes = super::resolve_line_dashes(refs, world);
        if !bind_line_pipeline(
            pipeline,
            projection_resources,
            dashes,
            item,
            entry,
            mode,
            pass,
        ) {
            return RenderCommandResult::Failure;
        }
        RenderCommandResult::Success
    }
}

fn bind_line_pipeline<'w>(
    pipeline: &'w LinePipeline,
    projection_resources: &'w ProjectionGpuResources,
    dashes: Option<&'w crate::vector::line_dash::LineDashResources>,
    item: &LayerItem,
    entry: Option<&crate::vector::resource::IndexEntry>,
    mode: LineMode,
    pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
) -> bool {
    let (chosen, needs_dash_group) = match mode {
        LineMode::Flat => {
            let globe = projection_resources.is_globe_active(item.projection_binding());
            let unmasked = item.mask_group == crate::render::render_phase::MaskGroup::Unmasked;
            let flat_styled = if !globe && unmasked {
                pipeline.flat_unmasked.as_ref()
            } else {
                pipeline.flat.as_ref()
            };
            let is_plain = item.run.is_none()
                && dashes.is_some_and(|dashes| dashes.is_plain_solid(item.style_layer));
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
    let Some(chosen) = chosen else {
        return false;
    };
    let uniform =
        entry.is_some_and(crate::vector::resource::IndexEntry::is_uniform_feature_metadata);
    pass.set_pipeline(chosen.select(uniform));
    pass.set_bind_group(
        0,
        projection_resources.bind_group_for(item.projection_binding()),
        &[],
    );
    if needs_dash_group {
        let Some(dashes) = dashes else {
            return false;
        };
        let is_drape = pass.as_ref().as_ref().is_some_and(PassFrameRefs::is_drape);
        pass.set_bind_group(1, dashes.binding_for_pass(item.style_layer, is_drape), &[]);
    }
    true
}

/// Draws a stroked-line bucket. A line on the terrain is drawn once over each terrain tile its
/// tile overlaps, with that tile's surface bound, since its vertices take their height from it.
pub struct DrawLineTile;

impl RenderCommand<LayerItem> for DrawLineTile {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let refs = pass.as_ref().as_ref();
        let (Some(buffer_pool), Some(tile_view_pattern)) = (
            super::resolve_vector_pool(refs, world),
            PassFrameRefs::resolve_tile_view_pattern(refs, world),
        ) else {
            return RenderCommandResult::Failure;
        };
        let Some(entry) =
            buffer_pool
                .as_ref()
                .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)
        else {
            return RenderCommandResult::Failure;
        };
        let terrain = super::resolve_terrain_active(refs, world);
        let mode = line_mode_for_entry(Some(entry), terrain);
        draw_line_prepared(
            world,
            buffer_pool,
            tile_view_pattern,
            entry,
            mode,
            item,
            pass,
        )
    }
}

/// Fused command binding the line pipeline and drawing the line bucket in one resource query and
/// entry lookup.
pub struct DrawLineTiles;

impl RenderCommand<LayerItem> for DrawLineTiles {
    fn render<'w>(
        world: &'w World,
        item: &LayerItem,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if super::try_draw_vector_group_with_kind(
            world,
            std::slice::from_ref(item),
            pass,
            crate::render::render_phase::LayerDrawKind::VectorLine,
        ) {
            RenderCommandResult::Success
        } else {
            RenderCommandResult::Failure
        }
    }
}

fn draw_line_prepared<'w>(
    world: &'w World,
    buffer_pool: &'w VectorBufferPool,
    tile_view_pattern: &'w WgpuTileViewPattern,
    entry: &'w crate::vector::resource::IndexEntry,
    mode: LineMode,
    item: &LayerItem,
    pass: &mut crate::render::tracked_pass::TrackedRenderPass<'w>,
) -> RenderCommandResult {
    if mode != LineMode::Terrain {
        return DrawVectorTile::<true>::draw_prepared(
            world,
            buffer_pool,
            tile_view_pattern,
            entry,
            item,
            pass,
        );
    }
    let Some(terrain) = super::resolve_terrain_resources(pass.as_ref().as_ref(), world) else {
        return RenderCommandResult::Failure;
    };
    let tile = item.source_shape.coords();
    let within = item.source_shape.within_tile();
    let active_tile = within.unwrap_or(tile);
    if terrain
        .try_for_each_draw(|draw_coords, bind_group, uniform_offset| {
            if !super::overlaps(draw_coords, active_tile)
                || super::terrain_tile_has_finer_vector_cover(
                    tile_view_pattern,
                    buffer_pool,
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
            if let RenderCommandResult::Failure = DrawVectorTile::<true>::draw_prepared(
                world,
                buffer_pool,
                tile_view_pattern,
                entry,
                item,
                pass,
            ) {
                return Err(());
            }
            Ok(())
        })
        .is_err()
    {
        return RenderCommandResult::Failure;
    }
    RenderCommandResult::Success
}
