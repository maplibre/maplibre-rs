//! Queues [PhaseItems](crate::render::render_phase::PhaseItem) for rendering.
use phase_cache::{
    has_active_ancestor, has_active_descendant, VectorPhaseCacheKey, VectorQueueScratch,
};

use crate::{
    context::MapContext,
    io::tile_sources::TileKind,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        render_commands::DrawMasks,
        render_phase::{
            DrawState, LayerDrawKind, LayerItem, MaskGroup, ProjectionBinding, RenderPhase,
            SortedRun, TileMaskItem, UNSET_ENTRY_SLOT,
        },
        tile_view_pattern::WgpuTileViewPattern,
    },
    schedule::system::{SystemError, SystemResult},
    tcs::tiles::Tile,
    vector::{
        render_commands::{
            DrawCircleTiles, DrawExtrusionColor, DrawExtrusionDepth, DrawExtrusionElevationColor,
            DrawExtrusionPatternColor, DrawExtrusionStencilClear, DrawExtrusionTranslucentBack,
            DrawExtrusionTranslucentFront, DrawLineTiles, DrawPatternTiles, DrawVectorTiles,
        },
        VectorBufferPool,
    },
};

mod phase_cache;

pub fn queue_system(
    MapContext {
        style,
        view_state,
        world,
        renderer,
        ..
    }: &mut MapContext,
) -> SystemResult {
    if renderer.settings.buffer_pools.is_empty() {
        return Ok(());
    }
    let _scratch = world.resources.get_or_init_mut::<VectorQueueScratch>();
    if !world
        .resources
        .exists::<crate::style::paint_transitions::PaintTransitionState>()
    {
        world
            .resources
            .get_or_init_mut::<crate::style::paint_transitions::PaintTransitionState>();
    }
    let Some((
        Initialized(tile_view_pattern),
        Initialized(buffer_pool),
        mask_phase,
        layer_item_phase,
        scratch,
        paint_transitions,
    )) = world.resources.query_mut::<(
        &mut Eventually<WgpuTileViewPattern>,
        &mut Eventually<VectorBufferPool>,
        &mut RenderPhase<TileMaskItem>,
        &mut RenderPhase<LayerItem>,
        &mut VectorQueueScratch,
        &crate::style::paint_transitions::PaintTransitionState,
    )>()
    else {
        return Err(SystemError::Dependencies);
    };

    let zoom = view_state.zoom().value();
    let style_zoom = view_state.style_zoom().value();
    let transition = style.projection.as_ref().map_or(0.0, |specification| {
        specification.projection_type.globe_transition(zoom)
    });
    let external_view = view_state.has_external_view();
    let needs_mask_borders = if transition <= 0.0 {
        false
    } else if transition < 1.0
        || zoom >= crate::render::projection::PRECISE_GLOBE_ZOOM
        || external_view
    {
        true
    } else {
        let (min_z, max_z) = tile_view_pattern.vector_zoom_bounds();
        crate::render::projection::needs_vector_stencil_borders(
            transition,
            zoom,
            external_view,
            min_z,
            max_z,
        )
    };
    let skip_draped =
        style.terrain.is_some() && crate::terrain::source::dem_source(style).is_some();
    let all_exact_2d = transition <= 0.0
        && !needs_mask_borders
        && !skip_draped
        && !renderer.settings.overdraw_inspector
        && phase_cache::all_exact_2d_vector_tiles(tile_view_pattern);

    let trans_ref = paint_transitions
        .has_active_or_recent()
        .then_some(paint_transitions);
    let paint_transition_rev = trans_ref.map_or(
        0,
        crate::style::paint_transitions::PaintTransitionState::vector_revision,
    );
    let layer_state_digest = scratch.sync_style_sets(style, style_zoom, trans_ref);
    let cache_key = VectorPhaseCacheKey {
        topology_gen: tile_view_pattern.topology_generation(),
        buffer_pool_rev: buffer_pool.revision(),
        style_rev: style.revision(),
        layer_state_digest,
        paint_transition_rev,
        needs_mask_borders,
        skip_draped,
        all_exact_2d,
    };
    if scratch.try_replay_cached(cache_key, mask_phase, layer_item_phase) {
        return Ok(());
    }

    let mask_start = mask_phase.size();
    let layer_start = layer_item_phase.size();
    let buffer_pool_index = buffer_pool.as_ref();
    let VectorQueueScratch {
        pattern_layers,
        missing_image_layers,
        elevation_extrusion_layers,
        translucent_extrusion_layers,
        unclipped_3d_layers,
        unclipped_fine_first_layers,
        overlay_line_layers,
        zero_opacity_layers,
        drapeable_layers,
        extrusion_handoff_fill_layers,
        source_maxzoom_by_layer,
        has_visible_heatmap,
        active_unclipped_3d_shapes,
        queued_unclipped_3d,
        queued_overlay_lines,
        extrusion_colors,
        extrusion_clears,
        translucent_fronts,
        ..
    } = scratch;
    active_unclipped_3d_shapes.clear();
    if !unclipped_3d_layers.is_empty() {
        for view_tile in tile_view_pattern.iter() {
            let target_z = u8::from(view_tile.coords().z);
            view_tile.render_kind(TileKind::Vector, |shape| {
                if let Some(layer_entries) = buffer_pool_index.get_layers(shape.coords()) {
                    for layer_entry in layer_entries {
                        let effective_target_z = source_maxzoom_by_layer
                            .get(&layer_entry.style_layer_id)
                            .copied()
                            .map_or(target_z, |max_z| target_z.min(max_z));
                        if unclipped_3d_layers.contains(&layer_entry.style_layer_id)
                            && !zero_opacity_layers.contains(&layer_entry.style_layer_id)
                            && layer_entry.style_layer.is_visible_for_tile(
                                style_zoom,
                                u8::from(shape.coords().z),
                                effective_target_z,
                            )
                        {
                            active_unclipped_3d_shapes.insert((
                                shape.wrap,
                                shape.coords(),
                                layer_entry.style_layer.index,
                            ));
                        }
                    }
                }
            });
        }
    }
    // Every tile's depth is drawn before any tile's colour, so an extrusion that crosses tiles
    // shows its nearest surface once instead of once per tile.
    extrusion_colors.clear();
    extrusion_clears.clear();
    translucent_fronts.clear();
    queued_unclipped_3d.clear();
    queued_overlay_lines.clear();
    for view_tile in tile_view_pattern.iter() {
        let coords = &view_tile.coords();
        tracing::trace!("Drawing tile at {coords}");

        // draw tile normal or the source e.g. parent or children
        view_tile.render_kind(TileKind::Vector, |source_shape| {
            let shape_data = source_shape.draw_data();
            let mut mask_emitted = false;
            let mut ensure_mask = |mask_phase: &mut RenderPhase<TileMaskItem>| {
                if !mask_emitted {
                    mask_emitted = true;
                    if needs_mask_borders {
                        mask_phase.add(TileMaskItem {
                            projection: ProjectionBinding::View,
                            draw_function: &DrawState::<TileMaskItem, DrawMasks>::INSTANCE,
                            source_shape: shape_data,
                            generate_borders: true,
                            is_vector: true,
                        });
                    }
                    mask_phase.add(TileMaskItem {
                        projection: ProjectionBinding::View,
                        draw_function: &DrawState::<TileMaskItem, DrawMasks>::INSTANCE,
                        source_shape: shape_data,
                        generate_borders: false,
                        is_vector: true,
                    });
                }
            };
            if (!skip_draped && !all_exact_2d) || *has_visible_heatmap {
                ensure_mask(mask_phase);
            }

            if let Some(layer_entries) = buffer_pool_index.get_layers(source_shape.coords()) {
                let target_z = u8::from(coords.z);
                for (slot_idx, layer_entry) in layer_entries.iter().enumerate() {
                    let effective_target_z = source_maxzoom_by_layer
                        .get(&layer_entry.style_layer_id)
                        .copied()
                        .map_or(target_z, |max_z| target_z.min(max_z));
                    let visible = layer_entry.style_layer.is_visible_for_tile(
                        style_zoom,
                        u8::from(source_shape.coords().z),
                        effective_target_z,
                    ) || (extrusion_handoff_fill_layers
                        .contains(&layer_entry.style_layer_id)
                        && !layer_entry.style_layer.is_hidden()
                        && layer_entry
                            .style_layer
                            .minzoom
                            .is_none_or(|min| min <= 0.0 || style_zoom >= min));
                    if (skip_draped && drapeable_layers.contains(&layer_entry.style_layer_id))
                        || zero_opacity_layers.contains(&layer_entry.style_layer_id)
                        || missing_image_layers.contains(&layer_entry.style_layer_id)
                        || !visible
                    {
                        continue;
                    }
                    let layer_id = layer_entry.style_layer_id;
                    let entry_slot = u16::try_from(slot_idx).unwrap_or(UNSET_ENTRY_SLOT);
                    let is_translucent = translucent_extrusion_layers.contains(&layer_id);
                    let is_fine_first = unclipped_fine_first_layers.contains(&layer_id);
                    let is_terrain_overlay = skip_draped && overlay_line_layers.contains(&layer_id);
                    let shape_key = (
                        source_shape.wrap,
                        source_shape.coords(),
                        layer_entry.style_layer.index,
                    );
                    let skip_unclipped = if is_translucent {
                        has_active_ancestor(
                            active_unclipped_3d_shapes,
                            shape_key.0,
                            shape_key.1,
                            shape_key.2,
                        ) || !queued_unclipped_3d.insert(shape_key)
                    } else if is_fine_first {
                        has_active_descendant(
                            active_unclipped_3d_shapes,
                            shape_key.0,
                            shape_key.1,
                            shape_key.2,
                        ) || !queued_unclipped_3d.insert(shape_key)
                    } else if is_terrain_overlay {
                        !phase_cache::admit_overlay_line(
                            queued_overlay_lines,
                            source_shape.wrap,
                            source_shape.coords(),
                            source_shape.within_tile(),
                            layer_entry.style_layer.index,
                        )
                    } else {
                        false
                    };
                    if skip_unclipped {
                        continue;
                    }
                    let unmasked_2d_flat = all_exact_2d
                        && matches!(layer_entry.style_layer.type_.as_str(), "line" | "fill")
                        && !pattern_layers.contains(&layer_id);
                    let mask_group = if is_translucent
                        || is_fine_first
                        || is_terrain_overlay
                        || unmasked_2d_flat
                    {
                        MaskGroup::Unmasked
                    } else {
                        MaskGroup::Vector
                    };
                    let (draw_function, draw_kind): (
                        &'static dyn crate::render::render_phase::Draw<LayerItem>,
                        LayerDrawKind,
                    ) = match layer_entry.style_layer.type_.as_str() {
                        // The heatmap plugin draws these into a density target instead.
                        "heatmap" => continue,
                        "line" => (
                            &DrawState::<LayerItem, DrawLineTiles>::INSTANCE,
                            LayerDrawKind::VectorLine,
                        ),
                        "circle" => (
                            &DrawState::<LayerItem, DrawCircleTiles>::INSTANCE,
                            LayerDrawKind::VectorCircle,
                        ),
                        "fill-extrusion" if translucent_extrusion_layers.contains(&layer_id) => {
                            translucent_fronts.push(LayerItem {
                                projection: ProjectionBinding::View,
                                draw_function: &DrawState::<
                                    LayerItem,
                                    DrawExtrusionTranslucentFront,
                                >::INSTANCE,
                                index: layer_entry.style_layer.index,
                                generate_borders: false,
                                style_layer: layer_id,
                                entry_slot,
                                tile: Tile {
                                    coords: layer_entry.coords,
                                },
                                source_shape: shape_data,
                                mask_group: MaskGroup::Unmasked,
                                draw_kind: LayerDrawKind::ExtrusionTranslucentFront,
                                run: None,
                            });
                            (
                                &DrawState::<LayerItem, DrawExtrusionTranslucentBack>::INSTANCE,
                                LayerDrawKind::ExtrusionTranslucentBack,
                            )
                        }
                        "fill-extrusion" => {
                            ensure_mask(mask_phase);
                            if !extrusion_clears
                                .iter()
                                .any(|item| item.style_layer == layer_id)
                            {
                                extrusion_clears.push(LayerItem {
                                    projection: ProjectionBinding::View,
                                    draw_function: &DrawState::<
                                        LayerItem,
                                        DrawExtrusionStencilClear,
                                    >::INSTANCE,
                                    index: layer_entry.style_layer.index,
                                    generate_borders: false,
                                    style_layer: layer_id,
                                    entry_slot: UNSET_ENTRY_SLOT,
                                    tile: Tile {
                                        coords: layer_entry.coords,
                                    },
                                    source_shape: shape_data,
                                    mask_group: MaskGroup::Vector,
                                    draw_kind: LayerDrawKind::Other,
                                    run: None,
                                });
                            }
                            let (color, color_kind): (
                                &'static dyn crate::render::render_phase::Draw<LayerItem>,
                                LayerDrawKind,
                            ) = if pattern_layers.contains(&layer_id) {
                                (
                                    &DrawState::<LayerItem, DrawExtrusionPatternColor>::INSTANCE,
                                    LayerDrawKind::ExtrusionPatternColor,
                                )
                            } else if elevation_extrusion_layers.contains(&layer_id) {
                                (
                                    &DrawState::<LayerItem, DrawExtrusionElevationColor>::INSTANCE,
                                    LayerDrawKind::ExtrusionElevationColor,
                                )
                            } else {
                                (
                                    &DrawState::<LayerItem, DrawExtrusionColor>::INSTANCE,
                                    LayerDrawKind::ExtrusionColor,
                                )
                            };
                            extrusion_colors.push(LayerItem {
                                projection: ProjectionBinding::View,
                                draw_function: color,
                                index: layer_entry.style_layer.index,
                                generate_borders: false,
                                style_layer: layer_id,
                                entry_slot,
                                tile: Tile {
                                    coords: layer_entry.coords,
                                },
                                source_shape: shape_data,
                                mask_group: MaskGroup::Vector,
                                draw_kind: color_kind,
                                run: None,
                            });
                            (
                                &DrawState::<LayerItem, DrawExtrusionDepth>::INSTANCE,
                                LayerDrawKind::ExtrusionDepth,
                            )
                        }
                        "fill" if pattern_layers.contains(&layer_id) => (
                            &DrawState::<LayerItem, DrawPatternTiles>::INSTANCE,
                            LayerDrawKind::VectorPattern,
                        ),
                        _ => (
                            &DrawState::<LayerItem, DrawVectorTiles>::INSTANCE,
                            LayerDrawKind::VectorFill,
                        ),
                    };

                    // Features that draw in the order of a sort key, across tiles, draw a run at
                    // a time.
                    let runs = (layer_entry.style_layer.type_ == "circle")
                        .then(|| buffer_pool.sort_runs_by_id(layer_entry.coords, layer_id))
                        .flatten();
                    if let Some(runs) = runs.filter(|runs| !runs.is_empty()) {
                        if mask_group == MaskGroup::Vector {
                            ensure_mask(mask_phase);
                        }
                        for (key, range) in runs {
                            layer_item_phase.add(LayerItem {
                                projection: ProjectionBinding::View,
                                draw_function: &DrawState::<LayerItem, DrawCircleTiles>::INSTANCE,
                                index: layer_entry.style_layer.index,
                                generate_borders: false,
                                style_layer: layer_id,
                                entry_slot,
                                tile: Tile {
                                    coords: layer_entry.coords,
                                },
                                source_shape: shape_data,
                                mask_group,
                                draw_kind: LayerDrawKind::VectorCircle,
                                run: Some(SortedRun {
                                    key: *key,
                                    start: range.start,
                                    end: range.end,
                                }),
                            });
                        }
                        continue;
                    }
                    if mask_group == MaskGroup::Vector {
                        ensure_mask(mask_phase);
                    }
                    layer_item_phase.add(LayerItem {
                        projection: ProjectionBinding::View,
                        draw_function,
                        index: layer_entry.style_layer.index,
                        generate_borders: false,
                        style_layer: layer_id,
                        entry_slot,
                        tile: Tile {
                            coords: layer_entry.coords,
                        },
                        source_shape: shape_data,
                        mask_group,
                        draw_kind,
                        run: None,
                    });
                }
            }
        });
    }

    for item in extrusion_colors
        .drain(..)
        .chain(extrusion_clears.drain(..))
        .chain(translucent_fronts.drain(..))
    {
        layer_item_phase.add(item);
    }

    mask_phase.sort_tail(mask_start);
    layer_item_phase.sort_tail(layer_start);
    scratch.store_cached_phases(
        cache_key,
        mask_phase,
        mask_start,
        layer_item_phase,
        layer_start,
    );

    Ok(())
}

#[cfg(test)]
mod tests;
