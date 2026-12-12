//! Direct columnar MLT tile processing into `ZeroTessellator`, `TextTessellator`, and
//! `IndexProcessor` without intermediate `geozero::mvt::Tile` allocation.

use std::sync::Arc;

use mlt_core::{Decoder, Layer, Parser};
use rustc_hash::FxHashMap;

mod columnar;
use columnar::{tessellate_columnar_symbol, tessellate_columnar_vector, ColumnarLayerContext};

use crate::{
    io::{
        apc::Context,
        geometry_index::{IndexProcessor, LayerIndexConfig},
    },
    sdf::assets::SymbolAtlas,
    style::{
        expression::FeatureProperties,
        filter::{FeatureContext, Filter, GeometryType},
        layer::{LayerPaint, StyleLayer},
    },
    vector::{
        mlt::{
            stream::{props_for_style, stream_layer_slice, ColumnarLayer},
            v2::{decode_mlt_layer, DecodedMltLayer},
        },
        process_vector::{
            process_layer_from_mvt, ProcessVectorContext, ProcessVectorError, VectorTileRequest,
        },
        tessellation::feature_paint::FeatureStateSyncContext,
        transferables::{LayerIndexed, VectorTransferables},
    },
};

pub(crate) fn process_mlt_tile_with_assets<T: VectorTransferables, C: Context>(
    data: &[u8],
    tile_request: VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
    atlas: Arc<SymbolAtlas>,
) -> Result<(), ProcessVectorError> {
    context.set_overscaled_zoom(tile_request.overscaled_zoom);
    let raw_layers =
        Parser::default()
            .parse_layers(data)
            .map_err(|err| ProcessVectorError::Decoding {
                coords: tile_request.coords,
                source: Box::new(err),
            })?;
    let index_all = context.index_geometry() && T::LayerIndexed::requires_geometry_index();
    let mut ordered_layers: Vec<&StyleLayer> = tile_request.layers.iter().collect();
    ordered_layers.sort_by(|a, b| {
        a.source_layer
            .as_deref()
            .unwrap_or("")
            .cmp(b.source_layer.as_deref().unwrap_or(""))
            .then_with(|| a.index.cmp(&b.index))
    });
    let mut decoder = Decoder::default();
    let (decoded_layers, decode_order) = decode_wanted_mlt_layers(
        raw_layers,
        &ordered_layers,
        index_all,
        tile_request.coords,
        &mut decoder,
    )?;
    let gpu_atlas = atlas.gpu_upload_handle();
    for style in &ordered_layers {
        process_style_entry(
            &decoded_layers,
            style,
            &tile_request,
            context,
            (&atlas, &gpu_atlas),
        )?;
    }
    if context.index_geometry() {
        emit_mlt_query_index(
            &decoded_layers,
            decode_order,
            index_all,
            &tile_request,
            context,
        )?;
    }
    context.tile_finished(&tile_request.coords)?;
    Ok(())
}

fn raw_layer_name<'a>(layer: &Layer<'a>) -> Option<&'a str> {
    match layer {
        Layer::Tag01(l) => Some(l.name()),
        Layer::Tag02(l) => Some(l.layer().name()),
        _ => None,
    }
}

fn decode_wanted_mlt_layers<'a>(
    raw_layers: Vec<Layer<'a>>,
    ordered_layers: &[&StyleLayer],
    index_all: bool,
    coords: crate::coords::WorldTileCoords,
    decoder: &mut Decoder,
) -> Result<(FxHashMap<&'a str, DecodedMltLayer<'a>>, Vec<&'a str>), ProcessVectorError> {
    let mut decoded_layers = FxHashMap::default();
    let mut decode_order = Vec::new();
    for layer in raw_layers {
        let Some(name) = raw_layer_name(&layer) else {
            continue;
        };
        let wanted = index_all
            || ordered_layers
                .iter()
                .any(|sl| sl.source_layer.as_deref() == Some(name));
        if !wanted {
            continue;
        }
        let is_tag02 = matches!(layer, Layer::Tag02(_));
        let decoded = match decode_mlt_layer(layer, decoder) {
            Ok(Some(decoded)) => decoded,
            Ok(None) => continue,
            Err(source) if is_tag02 => {
                tracing::warn!(%coords, layer = %name, %source, "skipping malformed MLT v2 layer");
                continue;
            }
            Err(source) => return Err(ProcessVectorError::Decoding { coords, source }),
        };
        decode_order.push(name);
        decoded_layers.insert(name, decoded);
    }
    Ok((decoded_layers, decode_order))
}

fn process_style_entry<T: VectorTransferables, C: Context>(
    decoded_layers: &FxHashMap<&str, DecodedMltLayer<'_>>,
    style: &StyleLayer,
    tile_request: &VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
    atlases: (&Arc<SymbolAtlas>, &Arc<SymbolAtlas>),
) -> Result<(), ProcessVectorError> {
    let Some(layer_name) = style.source_layer.as_deref() else {
        tracing::error!(layer = %style.id, "vector style layer misses a required attribute");
        return Ok(());
    };
    if style.paint.is_none() && style.type_ != "mesh" {
        tracing::error!(layer = %style.id, "vector style layer misses a required attribute");
        return Ok(());
    }
    let is_mesh_style = style.type_ == "mesh" || matches!(style.paint, Some(LayerPaint::Mesh(_)));
    let send_empty_mesh = |ctx: &mut ProcessVectorContext<T, C>| {
        ctx.mesh_layer_tessellation_finished(crate::mesh::MeshLayerPayload::empty(
            tile_request.coords,
            layer_name,
            &style.id,
        ))
    };
    let Some(decoded) = decoded_layers.get(layer_name) else {
        return if is_mesh_style {
            send_empty_mesh(context)
        } else {
            context.layer_missing(&tile_request.coords, layer_name)
        };
    };
    match decoded {
        DecodedMltLayer::Mesh(mesh) => {
            if !is_mesh_style {
                return Ok(());
            }
            let state_ctx = context.state_context_for_layer(layer_name);
            match crate::mesh::build::build_mesh_layer(
                mesh,
                tile_request.coords,
                style,
                tile_request.style_zoom(),
                state_ctx.as_ref(),
            ) {
                Ok(Some(payload)) => context.mesh_layer_tessellation_finished(payload),
                Ok(None) => send_empty_mesh(context),
                Err(error) => {
                    tracing::error!(layer = %style.id, %error, "unsupported mesh filter; the layer renders nothing");
                    send_empty_mesh(context)
                }
            }
        }
        DecodedMltLayer::Vector(col) => {
            if is_mesh_style {
                return send_empty_mesh(context);
            }
            // Stepped extrusion podium bases with `hide_3d` reuse the exact polygon-part unhider.
            if col.has_hide_3d && matches!(style.paint, Some(LayerPaint::FillExtrusion(_))) {
                let mut mvt_decoder = Decoder::default();
                if let Ok(tile_layer) = col.parsed.clone().into_tile(&mut mvt_decoder) {
                    let mvt_layer = crate::vector::mlt::convert_layer(&tile_layer);
                    return process_layer_from_mvt(
                        Some(&mvt_layer),
                        layer_name,
                        None,
                        style,
                        tile_request,
                        context,
                        atlases,
                    );
                }
            }
            process_columnar_style_layer(col, layer_name, style, tile_request, context, atlases)
        }
    }
}

fn append_mesh_query_geometries(
    mesh: &crate::io::vector_tile::mlt::mesh::DecodedMeshLayer<'_>,
    state_ctx: Option<&FeatureStateSyncContext>,
    out: &mut Vec<crate::io::geometry_index::IndexedGeometry<f64>>,
) {
    let source_layer: Arc<str> = Arc::from(mesh.name());
    let props = mesh.props_for_style(state_ctx, false);
    let ground_relative = mesh.height_mode() == crate::io::vector_tile::MeshHeightMode::Ground;
    for feature_idx in 0..mesh.feature_count() {
        let (Some(v_range), Some(tris), Some(bbox_center), Some(feature_props)) = (
            mesh.vertex_range(feature_idx),
            mesh.feature_triangles(feature_idx),
            mesh.feature_bbox_center(feature_idx),
            props.get(feature_idx),
        ) else {
            continue;
        };
        if v_range.is_empty() || tris.is_empty() {
            continue;
        }
        let v_start = v_range.start;
        let vertices: Vec<[f32; 3]> = v_range
            .map(|abs_v| {
                let ([x, y], z) = mesh.vertex_pos_meters(abs_v).unwrap_or(([0.0, 0.0], 0.0));
                [x, y, z]
            })
            .collect();
        let triangles: Vec<[u32; 3]> = tris
            .iter()
            .filter_map(|&[a, b, c]| {
                let la = u32::try_from((a as usize).checked_sub(v_start)?).ok()?;
                let lb = u32::try_from((b as usize).checked_sub(v_start)?).ok()?;
                let lc = u32::try_from((c as usize).checked_sub(v_start)?).ok()?;
                Some([la, lb, lc])
            })
            .collect();
        let Some(indexed_mesh) = crate::io::geometry_index::IndexedMesh::new(
            vertices,
            triangles,
            bbox_center,
            ground_relative,
        ) else {
            continue;
        };
        let meta = crate::io::geometry_index::FeatureMeta {
            properties: Arc::clone(feature_props),
            source_layer: Arc::clone(&source_layer),
            id: mesh.ids().get(feature_idx).copied().flatten(),
            feature_index: u32::try_from(feature_idx).unwrap_or(u32::MAX),
        };
        if let Some(geom) =
            crate::io::geometry_index::IndexedGeometry::from_mesh(indexed_mesh, meta)
        {
            out.push(geom);
        }
    }
}

fn emit_mlt_query_index<T: VectorTransferables, C: Context>(
    decoded_layers: &FxHashMap<&str, DecodedMltLayer<'_>>,
    decode_order: Vec<&str>,
    index_all: bool,
    tile_request: &VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
) -> Result<(), ProcessVectorError> {
    let geometries = if index_all {
        let mut index = IndexProcessor::new();
        let mut mesh_geoms = Vec::new();
        for name in decode_order {
            let state_ctx = context.state_context_for_layer(name);
            match decoded_layers.get(name) {
                Some(DecodedMltLayer::Vector(col)) => {
                    let props =
                        props_for_style(col, tile_request.coords, state_ctx.as_ref(), false, false)
                            .unwrap_or_else(|_| col.base_props.clone());
                    index.begin_layer(name, col.ids.clone());
                    index.configure_layer(LayerIndexConfig {
                        coordinate_scale: col.extent_scale,
                        feature_state_ctx: state_ctx,
                        shared_properties: props,
                    });
                    if let Err(error) = stream_layer_slice(col, None, &mut index) {
                        tracing::warn!(coords = %tile_request.coords, layer = %name, ?error, "skipping MLT query index for layer");
                    }
                }
                Some(DecodedMltLayer::Mesh(mesh)) => {
                    append_mesh_query_geometries(mesh, state_ctx.as_ref(), &mut mesh_geoms);
                }
                None => {}
            }
        }
        let mut all = index.get_geometries();
        all.extend(mesh_geoms);
        all
    } else {
        Vec::new()
    };
    let source = tile_request
        .layers
        .iter()
        .find_map(|layer| layer.source.clone());
    context.layer_indexing_finished(&tile_request.coords, source, geometries)
}

fn process_columnar_style_layer<T: VectorTransferables, C: Context>(
    col: &ColumnarLayer<'_>,
    layer_name: &str,
    style: &StyleLayer,
    request: &VectorTileRequest,
    context: &mut ProcessVectorContext<T, C>,
    (layout_atlas, gpu_atlas): (&Arc<SymbolAtlas>, &Arc<SymbolAtlas>),
) -> Result<(), ProcessVectorError> {
    let state_ctx = context.state_context_for_layer(layer_name);
    let reads_id = crate::style::layer::layer_reads_identity(style);
    let reads_geom = crate::style::layer::layer_reads_geometry(style);
    let props = props_for_style(
        col,
        request.coords,
        state_ctx.as_ref(),
        reads_id,
        reads_geom,
    )
    .map_err(|err| ProcessVectorError::Decoding {
        coords: request.coords,
        source: Box::new(err),
    })?;
    let Some(selected) = filter_columnar_features(
        col,
        layer_name,
        style,
        request,
        &props,
        state_ctx.as_ref(),
        context,
    )?
    else {
        return Ok(());
    };
    let sel_slice = selected.as_deref();
    let (sliced_ids, sliced_props) = slice_ids_and_props(&col.ids, &props, sel_slice);
    let ctx = ColumnarLayerContext {
        col,
        layer_name,
        style,
        request,
        sel_slice,
        sliced_ids,
        sliced_props,
        state_ctx,
    };
    match style.paint.as_ref() {
        Some(
            paint @ (LayerPaint::Line(_)
            | LayerPaint::Fill(_)
            | LayerPaint::FillExtrusion(_)
            | LayerPaint::Circle(_)
            | LayerPaint::Heatmap(_)),
        ) => tessellate_columnar_vector(ctx, paint, context),
        Some(LayerPaint::Symbol(paint)) => {
            tessellate_columnar_symbol(ctx, paint, props.len(), (layout_atlas, gpu_atlas), context)
        }
        _ => Ok(()),
    }
}

fn filter_columnar_features<T: VectorTransferables, C: Context>(
    col: &ColumnarLayer<'_>,
    layer_name: &str,
    style: &StyleLayer,
    request: &VectorTileRequest,
    props: &[Arc<FeatureProperties>],
    state_ctx: Option<&FeatureStateSyncContext>,
    context: &mut ProcessVectorContext<T, C>,
) -> Result<Option<Option<Vec<usize>>>, ProcessVectorError> {
    let Some(raw_filter) = &style.filter else {
        return Ok(Some(None));
    };
    let filter = match Filter::parse(raw_filter) {
        Ok(filter) => filter,
        Err(error) => {
            tracing::error!(layer = %style.id, %error, "unsupported filter; the layer renders nothing");
            context.layer_missing(&request.coords, layer_name)?;
            return Ok(None);
        }
    };
    if style.type_ == "symbol" && filter.uses_camera_orientation() {
        return Ok(Some(None));
    }
    let zoom = request.style_zoom();
    let promote = state_ctx.and_then(|c| c.promote_property.as_deref());
    let mut indices = Vec::new();
    for (idx, prop) in props.iter().enumerate() {
        let gtype = col
            .geom_types
            .get(idx)
            .copied()
            .unwrap_or(GeometryType::Unknown);
        let id = crate::style::feature_state::resolve_effective_expr_id(
            col.ids.get(idx).copied().flatten(),
            prop,
            promote,
        );
        if filter.evaluate(&FeatureContext {
            properties: prop,
            geometry_type: gtype,
            id,
            zoom,
        }) {
            indices.push(idx);
        }
    }
    Ok(Some(Some(indices)))
}

fn slice_ids_and_props(
    ids: &[Option<u64>],
    props: &[Arc<FeatureProperties>],
    selected: Option<&[usize]>,
) -> (Vec<Option<u64>>, Vec<Arc<FeatureProperties>>) {
    match selected {
        Some(indices) => (
            indices
                .iter()
                .map(|&idx| ids.get(idx).copied().flatten())
                .collect(),
            indices
                .iter()
                .filter_map(|&idx| props.get(idx).cloned())
                .collect(),
        ),
        None => (ids.to_vec(), props.to_vec()),
    }
}

#[cfg(test)]
mod tests;
