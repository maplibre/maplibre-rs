//! Applies one style entry to its source layer, borrowing `tile::Layer` without cloning unless
//! geometry/identity/extrusion tag injection is needed.
use std::{borrow::Cow, sync::Arc};

use super::{
    mvt_slice::{
        layer_header, process_mvt_slice, retain_readable_indices, select_filtered_features,
        shared_props_for_slice, source_ids_for_slice,
    },
    *,
};

pub(crate) fn process_layer<T: VectorTransferables, C: Context>(
    source_layer: Option<&tile::Layer>,
    layer_name: &str,
    predecoded_props: Option<&[Arc<FeatureProperties>]>,
    style: &StyleLayer,
    request: &VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
    (layout_atlas, gpu_atlas): (
        &std::sync::Arc<crate::sdf::assets::SymbolAtlas>,
        &std::sync::Arc<crate::sdf::assets::SymbolAtlas>,
    ),
) -> Result<(), ProcessVectorError> {
    let empty_layer;
    let mut layer: Cow<'_, tile::Layer> = match source_layer {
        Some(existing) => Cow::Borrowed(existing),
        None => {
            empty_layer = tile::Layer {
                version: 2,
                name: layer_name.to_owned(),
                extent: Some(4096),
                ..Default::default()
            };
            Cow::Borrowed(&empty_layer)
        }
    };
    inject_layer_tags(&mut layer, style, request.coords, context);
    let shared_props = matches!(layer, Cow::Borrowed(_))
        .then_some(predecoded_props)
        .flatten();
    let Some(selected) =
        filter_layer_features(layer.as_ref(), style, request, shared_props, context)?
    else {
        return Ok(());
    };
    match style.paint.as_ref() {
        Some(
            paint @ (LayerPaint::Line(_)
            | LayerPaint::Fill(_)
            | LayerPaint::FillExtrusion(_)
            | LayerPaint::Circle(_)
            | LayerPaint::Heatmap(_)),
        ) => vector_layer(
            layer.as_ref(),
            selected.as_deref(),
            shared_props,
            style,
            paint,
            request,
            context,
        ),
        Some(LayerPaint::Symbol(paint)) => symbol_layer(
            SymbolLayerInput {
                layer: layer.as_ref(),
                selected: selected.as_deref(),
                shared_props,
                style,
                paint,
                request,
                layout_atlas,
                gpu_atlas,
            },
            context,
        ),
        _ => {
            tracing::warn!(layer = %style.id,"unhandled vector style layer type");
            Ok(())
        }
    }
}

fn inject_layer_tags<T: VectorTransferables, C: Context>(
    layer: &mut Cow<'_, tile::Layer>,
    style: &StyleLayer,
    coords: WorldTileCoords,
    context: &ProcessVectorContext<T, C>,
) {
    if crate::style::layer::layer_reads_geometry(style) && !layer.features.is_empty() {
        super::geometry_tags::add_geometry_tags(layer.to_mut(), coords);
    }
    if crate::style::layer::layer_reads_identity(style) && !layer.features.is_empty() {
        let promote_prop = context.promote_id_for_layer(&layer.name);
        super::geometry_tags::add_identity_tags(layer.to_mut(), promote_prop);
    }
    if matches!(style.paint, Some(LayerPaint::FillExtrusion(_)))
        && layer.keys.iter().any(|key| key == "hide_3d")
    {
        unhide_unreplaced_building_bases(layer);
    }
}

fn filter_layer_features<T: VectorTransferables, C: Context>(
    layer: &tile::Layer,
    style: &StyleLayer,
    request: &VectorTileRequest,
    shared_props: Option<&[Arc<FeatureProperties>]>,
    context: &mut ProcessVectorContext<T, C>,
) -> Result<Option<Option<Vec<usize>>>, ProcessVectorError> {
    let Some(raw_filter) = &style.filter else {
        return Ok(Some(None));
    };
    match Filter::parse(raw_filter) {
        Ok(filter) => {
            if style.type_ == "symbol" && filter.uses_camera_orientation() {
                return Ok(Some(None));
            }
            let state_ctx = context.state_context_for_layer(&layer.name);
            Ok(Some(Some(select_filtered_features(
                layer,
                &filter,
                request.style_zoom(),
                state_ctx.as_ref(),
                shared_props,
            ))))
        }
        Err(error) => {
            // Rendering either all features or none silently would conceal an invalid style.
            tracing::error!(layer = %style.id,%error,"unsupported filter; the layer renders nothing");
            context.layer_missing(&request.coords, &layer.name)?;
            Ok(None)
        }
    }
}

mod tessellator;
pub(crate) use tessellator::tessellator;

fn allow_prepack_for_style_inner(
    coords: WorldTileCoords,
    has_dem_source: bool,
    style: &StyleLayer,
    has_sort_keys: bool,
    has_shared_geometry: bool,
) -> bool {
    let per_feature_pattern = style
        .paint
        .as_ref()
        .and_then(crate::vector::pattern::per_feature_pattern)
        .is_some();
    let edge_y = (1_i32 << u8::from(coords.z).min(30)) - 1;
    let is_polar_row = coords.y <= 0 || coords.y >= edge_y;
    let structure_kind = crate::vector::structures::kind(style);
    !(is_polar_row && style.type_ == "fill")
        && !per_feature_pattern
        && !has_sort_keys
        && style.type_ != "circle"
        && if has_dem_source {
            structure_kind.is_none()
        } else {
            structure_kind
                .is_none_or(|k| matches!(k, crate::vector::structures::StructureKind::Extrusion))
        }
        && !has_shared_geometry
}

pub(super) fn allow_prepack_for_style(
    coords: WorldTileCoords,
    has_dem_source: bool,
    style: &StyleLayer,
    has_sort_keys: bool,
    has_shared_geometry: bool,
) -> bool {
    !cfg!(test)
        && allow_prepack_for_style_inner(
            coords,
            has_dem_source,
            style,
            has_sort_keys,
            has_shared_geometry,
        )
}

fn vector_layer<T: VectorTransferables, C: Context>(
    layer: &tile::Layer,
    selected: Option<&[usize]>,
    shared_props: Option<&[Arc<FeatureProperties>]>,
    style: &StyleLayer,
    paint: &LayerPaint,
    request: &VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
) -> Result<(), ProcessVectorError> {
    let state_ctx = context.state_context_for_layer(&layer.name);
    #[cfg(any(target_arch = "wasm32", not(test)))]
    let uniform_paint = crate::vector::uniform_paint::uniform_color(style, request.style_zoom())
        .is_some()
        && style.type_ != "circle"
        && !crate::style::feature_state::layer_paint_reads_feature_state(style);
    #[cfg(any(target_arch = "wasm32", not(test)))]
    let omit_colors_if_uniform = Some((uniform_paint, false));
    #[cfg(not(any(target_arch = "wasm32", not(test))))]
    let omit_colors_if_uniform = None;
    #[cfg(any(target_arch = "wasm32", not(test)))]
    let clear_uniform_feature_colors = uniform_paint;
    #[cfg(not(any(target_arch = "wasm32", not(test))))]
    let clear_uniform_feature_colors = false;
    let build = |slice: Option<&[usize]>| {
        let mut tessellator = tessellator(paint, request);
        tessellator.set_layer_strokes(style);
        tessellator.configure_tile_input(crate::vector::tessellation::ZeroTessellatorTileInput {
            coordinate_scale: extent_scale(layer),
            source_ids: source_ids_for_slice(layer, slice),
            shared_properties: shared_props_for_slice(shared_props, slice),
            feature_state_ctx: state_ctx.clone(),
            feature_paint_retention: crate::vector::feature_paint::feature_paint_retention(style),
            sort_key: crate::vector::tessellation::SortKeys::by(
                crate::vector::tessellation::sort_key_of(style),
            ),
            omit_colors_if_uniform,
            ..Default::default()
        });
        if context.allow_prepack_for_style(
            request.coords,
            style,
            tessellator.has_sort_keys(),
            false,
        ) {
            tessellator.maybe_enable_streaming_prepack(style.type_.as_str());
        }
        process_mvt_slice(layer, slice, shared_props.is_some(), &mut tessellator)?;
        Ok(tessellator)
    };
    let Some(tessellator) = tessellate_readable(layer, selected, request.coords, build) else {
        return context.layer_missing(&request.coords, &layer.name);
    };
    let output =
        tessellator.into_output(crate::vector::tessellation::ZeroTessellatorFinishOptions {
            commit_bare_geometry: false,
            apply_sort_keys: true,
            clear_uniform_feature_colors,
            shrink_to_fit: true,
        });
    context.layer_tessellation_finished(
        &request.coords,
        output.buffer,
        output.feature_indices,
        (
            output.feature_colors,
            output.sort_keys,
            output.feature_paint,
        ),
        layer_header(layer),
        style,
    )
}

/// Tessellates the layer with `build`. When a feature's geometry cannot be read, the features
/// whose geometry cannot are left out and the rest are tessellated, so one malformed feature
/// does not take the layer with it; `None` when the layer cannot be tessellated even so.
fn tessellate_readable<Tessellator>(
    layer: &tile::Layer,
    selected: Option<&[usize]>,
    coords: WorldTileCoords,
    mut build: impl FnMut(Option<&[usize]>) -> geozero::error::Result<Tessellator>,
) -> Option<Tessellator> {
    let error = match build(selected) {
        Ok(tessellator) => return Some(tessellator),
        Err(error) => error,
    };
    let (readable, dropped) = retain_readable_indices(layer, selected);
    if dropped == 0 {
        tracing::error!(%coords, layer = %layer.name, ?error, "vector tessellation failed");
        return None;
    }
    tracing::warn!(%coords, layer = %layer.name, dropped, ?error, "features whose geometry cannot be read are left out");
    match build(Some(&readable)) {
        Ok(tessellator) => Some(tessellator),
        Err(error) => {
            tracing::error!(%coords, layer = %layer.name, ?error, "vector tessellation failed");
            None
        }
    }
}

struct SymbolLayerInput<'a> {
    layer: &'a tile::Layer,
    selected: Option<&'a [usize]>,
    shared_props: Option<&'a [Arc<FeatureProperties>]>,
    style: &'a StyleLayer,
    paint: &'a crate::style::layer::SymbolPaint,
    request: &'a VectorTileRequest,
    layout_atlas: &'a std::sync::Arc<crate::sdf::assets::SymbolAtlas>,
    gpu_atlas: &'a std::sync::Arc<crate::sdf::assets::SymbolAtlas>,
}

fn symbol_layer<T: VectorTransferables, C: Context>(
    input: SymbolLayerInput<'_>,
    context: &mut ProcessVectorContext<T, C>,
) -> Result<(), ProcessVectorError> {
    let SymbolLayerInput {
        layer,
        selected,
        shared_props,
        style,
        paint,
        request,
        layout_atlas,
        gpu_atlas,
    } = input;
    let zoom = request.style_zoom();
    let state_ctx = context.state_context_for_layer(&layer.name);
    let promote_prop = state_ctx
        .as_ref()
        .and_then(|ctx| ctx.promote_property.as_deref());
    let stream_point = !context.index_geometry()
        && !crate::sdf::tessellation::is_line_placed(paint)
        && !paint.properties.contains_key("symbol-sort-key");
    let build = |slice: Option<&[usize]>| {
        let mut tessellator =
            TextTessellator::with_assets(paint.clone(), zoom, layout_atlas.clone());
        tessellator.configure_input(crate::sdf::tessellation::TextTessellationInput {
            coordinate_scale: extent_scale(layer),
            overscaling: request.overscaling(),
            source_ids: source_ids_for_slice(layer, slice),
            source_indices: crate::sdf::tessellation::source_feature_indices(
                layer.features.len(),
                slice,
            ),
            shared_properties: shared_props_for_slice(shared_props, slice),
            feature_state_ctx: state_ctx.clone(),
            stream_point_runtime_keys: stream_point
                .then(|| crate::style::layer::symbol_runtime_referenced_keys(style, promote_prop)),
        });
        process_mvt_slice(layer, slice, shared_props.is_some(), &mut tessellator)?;
        Ok(tessellator)
    };
    let Some(tessellator) = tessellate_readable(layer, selected, request.coords, build) else {
        return context.layer_missing(&request.coords, &layer.name);
    };
    let prune = (!context.index_geometry()).then_some((style, promote_prop));
    let output = tessellator.finish_output(false, prune);
    context.symbol_layer_tessellation_finished(
        crate::vector::transferables::DefaultSymbolLayerTessellated {
            coords: request.coords,
            buffer: output.buffer,
            features: output.features,
            atlas: output.has_geometry.then(|| gpu_atlas.clone()),
            layer_data: layer_header(layer),
            style_layer_id: style.id.clone(),
        },
    )
}

mod building_bases;
use building_bases::unhide_unreplaced_building_bases;

#[cfg(test)]
mod tests {
    use super::allow_prepack_for_style_inner;
    use crate::{coords::WorldTileCoords, style::layer::StyleLayer};

    fn parse_layer(json: serde_json::Value) -> Option<StyleLayer> {
        serde_json::from_value(json).ok()
    }

    #[test]
    fn terrain_prepacks_draped_layers_but_keeps_structures_unpacked() {
        let mid_tile = WorldTileCoords::from((5, 5, 4_u8.into()));
        let fill = parse_layer(serde_json::json!({
            "id": "water", "type": "fill", "paint": {"fill-color": "#38bdf8"}
        }));
        let line = parse_layer(serde_json::json!({
            "id": "roads", "type": "line", "paint": {"line-color": "#64748b", "line-width": 2}
        }));
        let extrusion = parse_layer(serde_json::json!({
            "id": "bld", "type": "fill-extrusion", "paint": {"fill-extrusion-color": "#cbd5e1"}
        }));
        let circle = parse_layer(serde_json::json!({
            "id": "pts", "type": "circle", "paint": {"circle-radius": 4}
        }));
        let bridge = parse_layer(serde_json::json!({
            "id": "bridge", "type": "line",
            "metadata": {"maplibre-rs:terrain-structure": "bridge"},
            "paint": {"line-color": "#64748b", "line-width": 2}
        }));

        assert!(
            fill.is_some()
                && line.is_some()
                && extrusion.is_some()
                && circle.is_some()
                && bridge.is_some()
        );
        if let (Some(fill), Some(line), Some(extrusion), Some(circle), Some(bridge)) =
            (fill, line, extrusion, circle, bridge)
        {
            assert!(allow_prepack_for_style_inner(
                mid_tile, true, &fill, false, false
            ));
            assert!(allow_prepack_for_style_inner(
                mid_tile, true, &line, false, false
            ));
            assert!(!allow_prepack_for_style_inner(
                mid_tile, true, &extrusion, false, false
            ));
            assert!(allow_prepack_for_style_inner(
                mid_tile, false, &extrusion, false, false
            ));
            assert!(!allow_prepack_for_style_inner(
                mid_tile, true, &circle, false, false
            ));
            assert!(!allow_prepack_for_style_inner(
                mid_tile, true, &bridge, false, false
            ));
        }
    }
}
