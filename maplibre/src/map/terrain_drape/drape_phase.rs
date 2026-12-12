//! Encodes the source layers and masks of terrain drape textures.
use crate::{
    coords::{Zoom, TILE_SIZE},
    projection::renderer_data::tile_mercator_coordinates,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        render_commands::DrawMasks,
        render_phase::{
            Draw, DrawState, LayerItem, MaskGroup, PhaseItem, ProjectionBinding, TileMaskItem,
        },
        shaders::ShaderTileMetadata,
        tile_view_pattern::{TileShape, WgpuTileViewPattern},
    },
    schedule::system::SystemError,
    style::{source::TileAddressingScheme, Style},
    tcs::{tiles::Tile, world::World},
    terrain::{
        drape_targets::TargetSpec,
        resources::TerrainResources,
        rtt::{drape_transform, EDGE_OVERLAP},
        DrapePhase, DrapeTarget,
    },
    vector::render_commands::{DrawLineTiles, DrawVectorTiles},
};
#[cfg(feature = "raster")]
use crate::{hillshade::render_commands::DrawDemTiles, raster::render_commands::DrawRasterTiles};
type TargetSlots = Vec<Option<usize>>;
/// Instance metadata placing each redrawn target's source shapes inside its drape texture.
///
/// Shapes past `capacity` get no slot: a view falling back to many small child tiles can ask
/// for more than the metadata buffer holds, and those shapes wait for their own tiles.
#[cfg(test)]
pub(super) fn drape_metadata(
    specs: &[TargetSpec],
    redraw: &[bool],
    capacity: usize,
    view_zoom: Zoom,
    drape_size: u32,
) -> (Vec<ShaderTileMetadata>, Vec<TargetSlots>) {
    let target_sizes = vec![drape_size; specs.len()];
    drape_metadata_sized(specs, redraw, &target_sizes, capacity, view_zoom)
}

pub(super) fn drape_metadata_sized(
    specs: &[TargetSpec],
    redraw: &[bool],
    target_sizes: &[u32],
    capacity: usize,
    view_zoom: Zoom,
) -> (Vec<ShaderTileMetadata>, Vec<TargetSlots>) {
    let mut metadata = Vec::new();
    let mut slots = Vec::with_capacity(specs.len());
    let mut skipped = 0_usize;
    for ((spec, redraw), &drape_size) in specs.iter().zip(redraw).zip(target_sizes) {
        let texture_zoom = Zoom::new(
            f64::from(u8::from(spec.coords.z)) + (f64::from(drape_size) / TILE_SIZE).log2(),
        );
        let mut target_slots = Vec::with_capacity(spec.shapes.len());
        for shape in &spec.shapes {
            if shape.vector_layers.is_empty()
                && shape.raster_layers.is_empty()
                && shape.empty_raster_source.is_some()
            {
                target_slots.push(None);
                continue;
            }
            let transform = redraw
                .then(|| drape_transform(spec.coords, shape.source))
                .flatten()
                .and_then(|transform| transform.cast::<f32>());
            let Some(transform) = transform else {
                target_slots.push(None);
                continue;
            };
            if metadata.len() >= capacity {
                target_slots.push(None);
                skipped += 1;
                continue;
            }
            target_slots.push(Some(metadata.len()));
            metadata.push(ShaderTileMetadata {
                transform: transform.into(),
                zoom_factor: texture_zoom.scale_to_zoom_level(shape.source.z) as f32,
                viewport_width: drape_size as f32,
                viewport_height: drape_size as f32,
                tile_mercator_coords: tile_mercator_coordinates(
                    shape.source.into_tile(TileAddressingScheme::XYZ),
                )
                .into(),
                clip_antimeridian: 0,
                line_units_per_pixel: 8.0 * texture_zoom.scale_to_zoom_level(shape.source.z) as f32,
                // A raster tile reaches a hair past its edges; a vector tile's lines scale with the
                // texture's zoom.
                line_width_scale: if shape.raster_layers.is_empty() {
                    2.0_f64.powf(texture_zoom.value() - view_zoom.value()) as f32
                } else {
                    (1.0 + EDGE_OVERLAP) as f32
                },
                clip_region: crate::render::shaders::WHOLE_TILE,
                _pad: [0; 2],
            });
        }
        slots.push(target_slots);
    }
    if skipped > 0 {
        tracing::warn!(
            skipped,
            capacity,
            "drape shapes exceed the metadata buffer; some tiles drape without them this frame"
        );
    }
    (metadata, slots)
}

pub(super) fn build_drape_phase(
    specs: &[TargetSpec],
    redraw: &[bool],
    slots: &[TargetSlots],
    ranges: &[std::ops::Range<wgpu::BufferAddress>],
    zoom: Zoom,
    clear_color: wgpu::Color,
) -> DrapePhase {
    let mut phase = DrapePhase::default();
    for ((spec, redraw), target_slots) in specs.iter().zip(redraw).zip(slots) {
        if *redraw {
            phase.targets.push(build_target_drape(
                spec,
                target_slots,
                ranges,
                zoom,
                clear_color,
            ));
        }
    }
    phase
}

fn build_target_drape(
    spec: &TargetSpec,
    target_slots: &TargetSlots,
    ranges: &[std::ops::Range<wgpu::BufferAddress>],
    zoom: Zoom,
    clear_color: wgpu::Color,
) -> DrapeTarget {
    let mut target = DrapeTarget {
        coords: spec.coords,
        clear_color,
        masks: Vec::new(),
        layers: Vec::new(),
    };
    let mut stencil_ids: std::collections::HashMap<crate::coords::WorldTileCoords, u8> =
        std::collections::HashMap::with_capacity(spec.shapes.len());
    let mut next_stencil = 0_u8;
    for (shape, slot) in spec.shapes.iter().zip(target_slots) {
        let Some(range) = slot.and_then(|index| ranges.get(index)) else {
            continue;
        };
        let mut source_shape = TileShape::with_buffer_range(shape.source, zoom, range.clone());
        let stencil_ref = *stencil_ids.entry(shape.source).or_insert_with(|| {
            if next_stencil < 124 {
                let assigned = next_stencil;
                next_stencil += 1;
                assigned
            } else {
                shape.source.stencil_reference_value_3d()
            }
        });
        source_shape.set_stencil_reference(stencil_ref);
        push_shape_items(&mut target, shape, source_shape.draw_data());
    }
    target.masks.sort_by_key(PhaseItem::sort_key);
    target.layers.sort_by_key(|item| item.index);
    target
}

fn push_shape_items(
    target: &mut DrapeTarget,
    shape: &crate::terrain::drape_targets::ShapeSpec,
    shape_data: crate::render::tile_view_pattern::ShapeDrawData,
) {
    target.masks.push(TileMaskItem {
        draw_function: &DrawState::<TileMaskItem, DrawMasks>::INSTANCE,
        source_shape: shape_data,
        generate_borders: false,
        projection: ProjectionBinding::Flat,
        is_vector: shape.is_vector,
    });
    for layer in &shape.vector_layers {
        let (draw_function, draw_kind): (
            &'static dyn Draw<LayerItem>,
            crate::render::render_phase::LayerDrawKind,
        ) = if layer.is_line {
            (
                &DrawState::<LayerItem, DrawLineTiles>::INSTANCE,
                crate::render::render_phase::LayerDrawKind::VectorLine,
            )
        } else {
            (
                &DrawState::<LayerItem, DrawVectorTiles>::INSTANCE,
                crate::render::render_phase::LayerDrawKind::VectorFill,
            )
        };
        target.layers.push(LayerItem {
            draw_function,
            index: layer.index,
            generate_borders: false,
            style_layer: layer.id,
            entry_slot: crate::render::render_phase::UNSET_ENTRY_SLOT,
            tile: Tile {
                coords: layer.coords,
            },
            source_shape: shape_data,
            projection: ProjectionBinding::Flat,
            mask_group: MaskGroup::Vector,
            draw_kind,
            run: None,
        });
    }
    #[cfg(feature = "raster")]
    for (id, index, dem) in &shape.raster_layers {
        let (draw_function, draw_kind): (
            &'static dyn Draw<LayerItem>,
            crate::render::render_phase::LayerDrawKind,
        ) = if *dem {
            (
                &DrawState::<LayerItem, DrawDemTiles>::INSTANCE,
                crate::render::render_phase::LayerDrawKind::Other,
            )
        } else {
            (
                &DrawState::<LayerItem, DrawRasterTiles>::INSTANCE,
                crate::render::render_phase::LayerDrawKind::Raster,
            )
        };
        target.layers.push(LayerItem {
            draw_function,
            index: *index,
            generate_borders: false,
            style_layer: crate::style::StyleLayerId::intern(id),
            entry_slot: crate::render::render_phase::UNSET_ENTRY_SLOT,
            tile: Tile {
                coords: shape.source,
            },
            source_shape: shape_data,
            projection: ProjectionBinding::Flat,
            mask_group: MaskGroup::Mutating,
            draw_kind,
            run: None,
        });
    }
}

/// Color the drape textures start from: the constant background paint, a neutral cartographic
/// terrain tone when terrain is active without a background layer, or transparent.
pub(super) fn background_clear_color(style: &Style) -> wgpu::Color {
    let Some(layer) = style
        .layers
        .iter()
        .find(|layer| layer.type_ == "background" && !layer.is_hidden())
    else {
        return if style.terrain.is_some() {
            wgpu::Color {
                r: 0.91,
                g: 0.89,
                b: 0.85,
                a: 1.0,
            }
        } else {
            wgpu::Color::TRANSPARENT
        };
    };
    if crate::vector::pattern::names_missing_image(
        layer.paint.as_ref(),
        style,
        style.zoom.unwrap_or(0.0),
    ) {
        return wgpu::Color::TRANSPARENT;
    }
    layer
        .paint
        .as_ref()
        .and_then(|paint| paint.get_color())
        .map(|color| wgpu::Color {
            r: f64::from(color.color.r),
            g: f64::from(color.color.g),
            b: f64::from(color.color.b),
            a: f64::from(color.alpha),
        })
        .unwrap_or(wgpu::Color::TRANSPARENT)
}

#[cfg(test)]
mod background_pattern_tests {
    use super::background_clear_color;
    use crate::style::Style;

    #[test]
    fn flat_terrain_missing_background_pattern_clears_transparent() {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "sources": {
                "dem": { "type": "raster-dem", "tiles": ["https://example.test/{z}/{x}/{y}.png"] }
            },
            "terrain": { "source": "dem" },
            "layers": [{
                "id": "bg",
                "type": "background",
                "paint": {
                    "background-color": "#ff0000",
                    "background-pattern": ""
                }
            }]
        }))
        .unwrap_or_else(|_| Style::empty());
        assert_eq!(background_clear_color(&style), wgpu::Color::TRANSPARENT);
    }

    #[test]
    fn missing_line_pattern_is_detected_by_names_missing_image() {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "sources": {},
            "layers": [{
                "id": "road",
                "type": "line",
                "source": "s",
                "paint": {
                    "line-color": "#ff0000",
                    "line-dasharray": [2, 2],
                    "line-pattern": "nonexistent"
                }
            }]
        }))
        .unwrap_or_else(|_| Style::empty());
        assert!(crate::vector::pattern::names_missing_image(
            style.layers[0].paint.as_ref(),
            &style,
            5.0,
        ));
    }
}

pub(super) fn encode_drapes(
    specs: &[TargetSpec],
    redraw: &[bool],
    clear_color: wgpu::Color,
    world: &mut World,
    zoom: Zoom,
    queue: &crate::render::upload_queue::UploadQueue,
) -> Result<DrapePhase, SystemError> {
    let capacity = match world.resources.get::<Eventually<WgpuTileViewPattern>>() {
        Some(Initialized(pattern)) => pattern.remaining_metadata_capacity(),
        _ => return Err(SystemError::Dependencies),
    };

    if !redraw.iter().any(|&r| r) {
        if !matches!(
            world.resources.get::<Eventually<TerrainResources>>(),
            Some(Initialized(_))
        ) {
            return Err(SystemError::Dependencies);
        }
        return Ok(DrapePhase::default());
    }

    let target_sizes: Vec<u32> = match world.resources.get::<Eventually<TerrainResources>>() {
        Some(Initialized(terrain)) => {
            let fallback = terrain.drape_size();
            specs
                .iter()
                .map(|spec| terrain.drape_edge_px(spec.coords).unwrap_or(fallback))
                .collect()
        }
        _ => return Err(SystemError::Dependencies),
    };
    let (metadata, slots) = drape_metadata_sized(specs, redraw, &target_sizes, capacity, zoom);
    let ranges = {
        let Some(Initialized(pattern)) =
            world.resources.get_mut::<Eventually<WgpuTileViewPattern>>()
        else {
            return Err(SystemError::Dependencies);
        };
        pattern
            .upload_extra_metadata(queue, &metadata)
            .map_err(|error| {
                tracing::error!(%error, "unable to upload drape metadata");
                SystemError::Setup
            })?
    };
    Ok(build_drape_phase(
        specs,
        redraw,
        &slots,
        &ranges,
        zoom,
        clear_color,
    ))
}

#[cfg(test)]
mod tests;
