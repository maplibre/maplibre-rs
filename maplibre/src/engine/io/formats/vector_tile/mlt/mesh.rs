//! Zero-copy columnar view and wire-invariant validation for MLT v2 `Meshes` (`0xE`) layers.

use std::{ops::Range, sync::Arc};

use mlt_core::{
    GeometryLayout, GeometryType as MltGeomType, GeometryValues, HeightMode, MValueScope, MValues,
    MltError, ParsedLayer02, ParsedMValue,
};
use thiserror::Error;

use super::prop_intern::{intern_layer_properties, PropAtom};
use crate::{
    coords::EXTENT,
    io::vector_tile::MeshHeightMode,
    style::{
        expression::{FeatureProperties, Value, GEOMETRY_TYPE_PROPERTY, ID_PROPERTY},
        feature_state::{
            resolve_effective_expr_id, sync_properties_feature_state, FeatureStateSyncContext,
        },
        filter::GeometryType,
    },
};

#[inline]
fn height_mode_from_mlt(mode: HeightMode) -> MeshHeightMode {
    match mode {
        HeightMode::Absolute => MeshHeightMode::Absolute,
        HeightMode::RelativeToGround => MeshHeightMode::Ground,
    }
}

/// Scope of an m-value column attached to a `Meshes` layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MeshMValueScope {
    Vertex,
    Triangle,
}

impl MeshMValueScope {
    #[inline]
    fn from_mlt(scope: MValueScope) -> Self {
        match scope {
            MValueScope::Vertex => Self::Vertex,
            MValueScope::Triangle => Self::Triangle,
        }
    }
}

/// Validation failure when inspecting a decoded MLT v2 `Meshes` layer.
#[derive(Debug, Error)]
pub(crate) enum MeshDecodeError {
    #[error("layer `{layer}` is not a Meshes layout")]
    NotMeshesLayout { layer: String },
    #[error("Meshes layer `{layer}` missing required 3D z-axis metadata (stride={stride})")]
    MissingZAxis { layer: String, stride: usize },
    #[error("Meshes layer `{layer}` has non-Mesh feature type at index {feature}")]
    NonMeshFeature { layer: String, feature: usize },
    #[error("Meshes layer `{layer}` vertex stream length {len} is not a multiple of 3")]
    InvalidVertexStride { layer: String, len: usize },
    #[error("Meshes layer `{layer}` index stream length {len} is not a multiple of 3")]
    InvalidIndexStride { layer: String, len: usize },
    #[error("Meshes layer `{layer}` feature {feature} triangle corner {corner} outside vertex run {start}..{end}")]
    TriangleCornerOutOfRange {
        layer: String,
        feature: usize,
        corner: u32,
        start: usize,
        end: usize,
    },
    #[error(
        "Meshes layer `{layer}` vertex run {start}..{end} exceeds vertex count {vertex_count}"
    )]
    VertexRunOutOfRange {
        layer: String,
        start: usize,
        end: usize,
        vertex_count: usize,
    },
    #[error("Meshes layer `{layer}` failed mlt-core validation: {source}")]
    Core {
        layer: String,
        #[source]
        source: MltError,
    },
}

/// Validated zero-copy columnar view over an MLT v2 `Meshes` (`0xE`) layer.
pub(crate) struct DecodedMeshLayer<'a> {
    parsed: ParsedLayer02<'a>,
    extent_scale: f64,
    z_scale_meters: f64,
    height_mode: MeshHeightMode,
    ids: Vec<Option<u64>>,
    base_props: Vec<Arc<FeatureProperties>>,
    /// Per-column, per-feature element spans inside each m-value column.
    m_value_spans: Vec<Vec<Option<Range<usize>>>>,
}

impl<'a> DecodedMeshLayer<'a> {
    /// Validates MLT v2 `Meshes` invariants and extracts interned properties and m-value spans.
    pub(crate) fn from_parsed(parsed: ParsedLayer02<'a>) -> Result<Self, MeshDecodeError> {
        let core = parsed.layer();
        let name = core.name();
        let geom = core.geometry_values();
        if geom.layout() != GeometryLayout::Meshes {
            return Err(MeshDecodeError::NotMeshesLayout {
                layer: name.to_owned(),
            });
        }
        let Some(z_axis) = geom.z_axis().filter(|_| geom.stride() == 3) else {
            return Err(MeshDecodeError::MissingZAxis {
                layer: name.to_owned(),
                stride: geom.stride(),
            });
        };
        validate_mesh_topology(name, geom)?;
        let m_value_spans = collect_m_value_spans(name, geom, parsed.m_values())?;

        let extent_u32 = core.extent().get();
        let extent_scale = if extent_u32 > 0 {
            EXTENT / f64::from(extent_u32)
        } else {
            1.0
        };
        let z_scale_meters = 10_f64.powi(i32::from(z_axis.step.exponent()));
        let height_mode = height_mode_from_mlt(z_axis.mode);
        let interned = intern_layer_properties(core);

        Ok(Self {
            parsed,
            extent_scale,
            z_scale_meters,
            height_mode,
            ids: interned.ids,
            base_props: interned.base_props,
            m_value_spans,
        })
    }

    #[inline]
    pub(crate) fn name(&self) -> &'a str {
        self.parsed.layer().name()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn extent_scale(&self) -> f64 {
        self.extent_scale
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn z_scale_meters(&self) -> f64 {
        self.z_scale_meters
    }

    #[inline]
    pub(crate) fn height_mode(&self) -> MeshHeightMode {
        self.height_mode
    }

    #[inline]
    pub(crate) fn feature_count(&self) -> usize {
        self.parsed.layer().feature_count()
    }

    #[inline]
    pub(crate) fn ids(&self) -> &[Option<u64>] {
        &self.ids
    }

    #[inline]
    pub(crate) fn base_props(&self) -> &[Arc<FeatureProperties>] {
        &self.base_props
    }

    /// Returns per-feature property maps enriched with `$type`, `$id`, and `feature-state` when
    /// required by the style layer, sharing [`Self::base_props`] directly on the common fast path.
    pub(crate) fn props_for_style(
        &self,
        state_ctx: Option<&FeatureStateSyncContext>,
        reads_id: bool,
    ) -> Vec<Arc<FeatureProperties>> {
        if state_ctx.is_none() && !reads_id {
            return self.base_props.clone();
        }
        let mut out = Vec::with_capacity(self.base_props.len());
        for (idx, base) in self.base_props.iter().enumerate() {
            let mut map = (**base).clone();
            let id = self.ids.get(idx).copied().flatten();
            if reads_id {
                map.insert(
                    GEOMETRY_TYPE_PROPERTY.to_owned(),
                    Value::String(GeometryType::Mesh.name().to_owned()),
                );
                if let Some(id_val) = resolve_effective_expr_id(
                    id,
                    &map,
                    state_ctx.and_then(|c| c.promote_property.as_deref()),
                ) {
                    map.insert(ID_PROPERTY.to_owned(), id_val);
                }
            }
            if let Some(ctx) = state_ctx {
                sync_properties_feature_state(
                    &mut map,
                    id,
                    ctx.promote_property.as_deref(),
                    ctx.source_state.as_deref(),
                    ctx.source_layer.as_deref(),
                );
            }
            out.push(Arc::new(map));
        }
        out
    }

    #[inline]
    pub(crate) fn geometry(&self) -> &GeometryValues {
        self.parsed.layer().geometry_values()
    }

    /// Interleaved `(x, y, z)` vertex coordinates (length = `3 * vertex_count`).
    #[inline]
    pub(crate) fn vertices_xyz(&self) -> &[i32] {
        self.geometry().vertices().unwrap_or(&[])
    }

    /// Vertex index run `[start, end)` owned by `feature_idx`.
    #[inline]
    pub(crate) fn vertex_range(&self, feature_idx: usize) -> Option<Range<usize>> {
        self.geometry().vertex_range(feature_idx).ok()
    }

    /// Layer-wide triangle corner indices `[a, b, c]` owned by `feature_idx`.
    #[inline]
    pub(crate) fn feature_triangles(&self, feature_idx: usize) -> Option<&[[u32; 3]]> {
        self.geometry().mesh_triangles(feature_idx).ok().flatten()
    }

    /// Scaled tile-space `(x, y)` coordinates and elevation in metres for layer vertex `vertex_idx`.
    #[inline]
    pub(crate) fn vertex_pos_meters(&self, vertex_idx: usize) -> Option<([f32; 2], f32)> {
        let base = vertex_idx.checked_mul(3)?;
        let slice = self.vertices_xyz().get(base..base.checked_add(3)?)?;
        let &[raw_x, raw_y, raw_z] = slice else {
            return None;
        };
        let x = (f64::from(raw_x) * self.extent_scale) as f32;
        let y = (f64::from(raw_y) * self.extent_scale) as f32;
        let z = (f64::from(raw_z) * self.z_scale_meters) as f32;
        Some(([x, y], z))
    }

    /// Exact `(x, y)` bounding-box midpoint over all vertices of `feature_idx`, scaled to the 4096
    /// tile grid. Returns `None` for an empty 0-vertex mesh feature.
    pub(crate) fn feature_bbox_center(&self, feature_idx: usize) -> Option<[f32; 2]> {
        let range = self.vertex_range(feature_idx)?;
        if range.is_empty() {
            return None;
        }
        let verts = self.vertices_xyz();
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for v_idx in range {
            let base = v_idx.checked_mul(3)?;
            let x = *verts.get(base)?;
            let y = *verts.get(base.checked_add(1)?)?;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let mid_x = (f64::from(min_x) + f64::from(max_x)) * 0.5 * self.extent_scale;
        let mid_y = (f64::from(min_y) + f64::from(max_y)) * 0.5 * self.extent_scale;
        Some([mid_x as f32, mid_y as f32])
    }

    #[inline]
    pub(crate) fn m_values(&self) -> &[ParsedMValue<'a>] {
        self.parsed.m_values()
    }

    #[inline]
    pub(crate) fn m_value_scope(&self, col_idx: usize) -> Option<MeshMValueScope> {
        self.m_values()
            .get(col_idx)
            .map(|col| MeshMValueScope::from_mlt(col.scope()))
    }

    /// Element span inside `m_values()[col_idx]` for `feature_idx`, or `None` when null on that feature.
    #[inline]
    pub(crate) fn m_value_span(&self, col_idx: usize, feature_idx: usize) -> Option<Range<usize>> {
        self.m_value_spans
            .get(col_idx)
            .and_then(|spans| spans.get(feature_idx))
            .cloned()
            .flatten()
    }

    /// Reads one element of `m_values()[col_idx]` as a hashable [`PropAtom`].
    pub(crate) fn m_value_atom_at(&self, col_idx: usize, elem_idx: usize) -> Option<PropAtom<'_>> {
        let col = self.m_values().get(col_idx)?;
        m_values_atom_at(col.values(), elem_idx)
    }
}

fn validate_mesh_topology(name: &str, geom: &GeometryValues) -> Result<(), MeshDecodeError> {
    let vertices = geom.vertices().unwrap_or(&[]);
    if !vertices.len().is_multiple_of(3) {
        return Err(MeshDecodeError::InvalidVertexStride {
            layer: name.to_owned(),
            len: vertices.len(),
        });
    }
    let indices = geom.index_buffer().unwrap_or(&[]);
    if !indices.len().is_multiple_of(3) {
        return Err(MeshDecodeError::InvalidIndexStride {
            layer: name.to_owned(),
            len: indices.len(),
        });
    }
    let vertex_count = vertices.len() / 3;
    for (feat_idx, &gtype) in geom.vector_types().iter().enumerate() {
        if gtype != MltGeomType::Mesh {
            return Err(MeshDecodeError::NonMeshFeature {
                layer: name.to_owned(),
                feature: feat_idx,
            });
        }
        let v_range = geom
            .vertex_range(feat_idx)
            .map_err(|source| MeshDecodeError::Core {
                layer: name.to_owned(),
                source,
            })?;
        if v_range.start > v_range.end || v_range.end > vertex_count {
            return Err(MeshDecodeError::VertexRunOutOfRange {
                layer: name.to_owned(),
                start: v_range.start,
                end: v_range.end,
                vertex_count,
            });
        }
        let tris = geom
            .mesh_triangles(feat_idx)
            .map_err(|source| MeshDecodeError::Core {
                layer: name.to_owned(),
                source,
            })?
            .unwrap_or(&[]);
        for tri in tris {
            for &corner in tri {
                let idx = corner as usize;
                if idx < v_range.start || idx >= v_range.end {
                    return Err(MeshDecodeError::TriangleCornerOutOfRange {
                        layer: name.to_owned(),
                        feature: feat_idx,
                        corner,
                        start: v_range.start,
                        end: v_range.end,
                    });
                }
            }
        }
    }
    Ok(())
}

fn collect_m_value_spans(
    name: &str,
    geom: &GeometryValues,
    m_values: &[ParsedMValue<'_>],
) -> Result<Vec<Vec<Option<Range<usize>>>>, MeshDecodeError> {
    let mut all_spans = Vec::with_capacity(m_values.len());
    for col in m_values {
        col.check_length(geom)
            .map_err(|source| MeshDecodeError::Core {
                layer: name.to_owned(),
                source,
            })?;
        let mut spans = Vec::with_capacity(geom.feature_count());
        for span_res in col.spans(geom) {
            let span = span_res.map_err(|source| MeshDecodeError::Core {
                layer: name.to_owned(),
                source,
            })?;
            spans.push(span);
        }
        all_spans.push(spans);
    }
    Ok(all_spans)
}

pub(crate) fn m_values_atom_at<'a>(values: &'a MValues<'a>, idx: usize) -> Option<PropAtom<'a>> {
    match values {
        MValues::Bool(v) => v.get(idx).copied().map(PropAtom::Bool),
        MValues::I8(v) => v
            .get(idx)
            .copied()
            .map(|x| PropAtom::from_f64(f64::from(x))),
        MValues::U8(v) => v
            .get(idx)
            .copied()
            .map(|x| PropAtom::from_f64(f64::from(x))),
        MValues::I32(v) => v
            .get(idx)
            .copied()
            .map(|x| PropAtom::from_f64(f64::from(x))),
        MValues::U32(v) => v
            .get(idx)
            .copied()
            .map(|x| PropAtom::from_f64(f64::from(x))),
        MValues::I64(v) => v.get(idx).copied().map(|x| PropAtom::from_f64(x as f64)),
        MValues::U64(v) => v.get(idx).copied().map(|x| PropAtom::from_f64(x as f64)),
        MValues::F32(v) => v
            .get(idx)
            .copied()
            .map(|x| PropAtom::from_f64(f64::from(x))),
        MValues::F64(v) => v.get(idx).copied().map(PropAtom::from_f64),
        MValues::Str(s) => u32::try_from(idx)
            .ok()
            .and_then(|i| s.get(i))
            .map(PropAtom::Str),
    }
}
