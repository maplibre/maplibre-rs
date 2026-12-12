//! Worker-side MLT v2 `Meshes` (`0xE`) tessellation into GPU-ready [`MeshLayerPayload`]s.

mod coloring;
pub(crate) mod normals;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use coloring::MeshColorEvaluator;
use normals::{emit_feature_mesh, meters_per_tile_unit, MeshBuildBuffers};

use crate::{
    coords::WorldTileCoords,
    io::vector_tile::mlt::mesh::DecodedMeshLayer,
    mesh::{MeshFeatureSpan, MeshLayerPayload},
    render::resource::OverAlignedVertexBuffer,
    style::{
        expression::FeatureProperties,
        feature_state::{resolve_effective_expr_id, FeatureStateSyncContext},
        filter::{FeatureContext, Filter, GeometryType},
        layer::{layer_reads_identity, StyleLayer},
    },
};

struct FeatureEmitContext<'a, 'tile> {
    layer: &'a DecodedMeshLayer<'tile>,
    filter: Option<&'a Filter>,
    promote: Option<&'a str>,
    zoom: f64,
    m_per_unit: f64,
    color_eval: &'a MeshColorEvaluator<'a>,
}

fn emit_single_feature(
    ctx: &FeatureEmitContext<'_, '_>,
    feature_idx: usize,
    feature_props: &Arc<FeatureProperties>,
    bufs: &mut MeshBuildBuffers,
    features: &mut Vec<MeshFeatureSpan>,
) {
    if let Some(filter) = ctx.filter {
        let id = resolve_effective_expr_id(
            ctx.layer.ids().get(feature_idx).copied().flatten(),
            feature_props,
            ctx.promote,
        );
        let matched = filter.evaluate(&FeatureContext {
            properties: feature_props,
            geometry_type: GeometryType::Mesh,
            id,
            zoom: ctx.zoom,
        });
        if !matched {
            return;
        }
    }
    let (Some(v_range), Some(tris), Some(bbox_center)) = (
        ctx.layer.vertex_range(feature_idx),
        ctx.layer.feature_triangles(feature_idx),
        ctx.layer.feature_bbox_center(feature_idx),
    ) else {
        return;
    };
    if tris.is_empty() {
        return;
    }
    let v_start = u32::try_from(bufs.vertices.len()).unwrap_or(u32::MAX);
    let i_start = u32::try_from(bufs.indices.len()).unwrap_or(u32::MAX);
    let tri_colors =
        ctx.color_eval
            .triangle_colors(ctx.layer, feature_idx, tris.len(), feature_props);
    let vert_colors =
        ctx.color_eval
            .vertex_colors(ctx.layer, feature_idx, v_range.len(), feature_props);
    emit_feature_mesh(
        ctx.layer,
        v_range,
        tris,
        &tri_colors,
        vert_colors.as_deref(),
        ctx.m_per_unit,
        bufs,
    );
    let v_end = u32::try_from(bufs.vertices.len()).unwrap_or(u32::MAX);
    let i_end = u32::try_from(bufs.indices.len()).unwrap_or(u32::MAX);
    if i_end > i_start {
        features.push(MeshFeatureSpan {
            bbox_center,
            vertex_range: v_start..v_end,
            index_range: i_start..i_end,
        });
    }
}

/// Builds one [`MeshLayerPayload`] from a validated [`DecodedMeshLayer`] for `style` at `coords`.
///
/// Returns `Ok(None)` when the layer filter selects no drawable triangles. Returns `Err(String)`
/// when the style layer's `filter` expression fails to parse.
pub(crate) fn build_mesh_layer(
    layer: &DecodedMeshLayer<'_>,
    coords: WorldTileCoords,
    style: &StyleLayer,
    zoom: f64,
    state_ctx: Option<&FeatureStateSyncContext>,
) -> Result<Option<MeshLayerPayload>, String> {
    let filter = match &style.filter {
        Some(raw) => Some(Filter::parse(raw).map_err(|err| err.to_string())?),
        None => None,
    };
    let reads_id = layer_reads_identity(style);
    let props = layer.props_for_style(state_ctx, reads_id);
    let color_eval = MeshColorEvaluator::new(layer, style, zoom);
    let ctx = FeatureEmitContext {
        layer,
        filter: filter.as_ref(),
        promote: state_ctx.and_then(|c| c.promote_property.as_deref()),
        zoom,
        m_per_unit: meters_per_tile_unit(coords),
        color_eval: &color_eval,
    };

    let mut bufs = MeshBuildBuffers::new();
    let mut features = Vec::new();
    for (feature_idx, feature_props) in props.iter().enumerate().take(layer.feature_count()) {
        emit_single_feature(&ctx, feature_idx, feature_props, &mut bufs, &mut features);
    }

    if bufs.indices.is_empty() {
        return Ok(None);
    }
    let Ok(usable_indices) = u32::try_from(bufs.indices.len()) else {
        return Ok(None);
    };
    Ok(Some(MeshLayerPayload {
        coords,
        source_layer: layer.name().to_owned(),
        style_layer_id: style.id.clone(),
        height_mode: layer.height_mode(),
        buffer: OverAlignedVertexBuffer::from_vecs(bufs.vertices, bufs.indices, usable_indices),
        vertex_colors: bufs.vertex_colors,
        features,
    }))
}
