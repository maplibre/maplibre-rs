//! Unified-namespace MLT v2 m-value and feature property color evaluation for 3D meshes.

use std::ops::Range;

use csscolorparser::Color;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    io::vector_tile::mlt::{
        mesh::{DecodedMeshLayer, MeshMValueScope},
        prop_intern::PropAtom,
    },
    render::shaders::FillShaderFeatureMetadata,
    style::{
        expression::FeatureProperties,
        layer::{collect_layer_referenced_keys, LayerPaint, MeshPaint, StyleLayer, StyleProperty},
    },
};

/// Default opaque grey fallback when `mesh-color` is omitted or evaluates to null.
const DEFAULT_MESH_COLOR: [f32; 4] = [0.75, 0.75, 0.75, 1.0];

/// Selected m-value columns referenced by a mesh style layer, split by triangle vs vertex scope.
pub(super) struct ReferencedMValues {
    pub(super) triangle_cols: Vec<usize>,
    pub(super) vertex_cols: Vec<usize>,
}

impl ReferencedMValues {
    pub(super) fn detect(layer: &DecodedMeshLayer<'_>, style: &StyleLayer) -> Self {
        let referenced: Option<FxHashSet<String>> = collect_layer_referenced_keys(&[style], None);
        let mut triangle_cols = Vec::new();
        let mut vertex_cols = Vec::new();
        for (col_idx, col) in layer.m_values().iter().enumerate() {
            let name = col.name();
            let needed = referenced.as_ref().is_none_or(|keys| keys.contains(name));
            if !needed {
                continue;
            }
            match layer.m_value_scope(col_idx) {
                Some(MeshMValueScope::Triangle) => triangle_cols.push(col_idx),
                Some(MeshMValueScope::Vertex) => vertex_cols.push(col_idx),
                None => {}
            }
        }
        Self {
            triangle_cols,
            vertex_cols,
        }
    }
}

/// Evaluates `mesh-color` and per-feature `mesh-opacity` into packed GPU vertex color metadata.
pub(super) struct MeshColorEvaluator<'a> {
    color_prop: Option<&'a StyleProperty<Color>>,
    opacity_prop: Option<&'a StyleProperty<f32>>,
    per_feature_opacity: bool,
    zoom: f64,
    m_refs: ReferencedMValues,
}

impl<'a> MeshColorEvaluator<'a> {
    pub(super) fn new(layer: &DecodedMeshLayer<'_>, style: &'a StyleLayer, zoom: f64) -> Self {
        let (color_prop, opacity_prop, per_feature_opacity) = match style.paint.as_ref() {
            Some(LayerPaint::Mesh(MeshPaint {
                mesh_color,
                mesh_opacity,
                ..
            })) => {
                let per_feat = mesh_opacity
                    .as_ref()
                    .is_some_and(|prop| !prop.is_feature_constant());
                (
                    mesh_color.as_ref(),
                    per_feat.then_some(mesh_opacity.as_ref()).flatten(),
                    per_feat,
                )
            }
            _ => (None, None, false),
        };
        let m_refs = ReferencedMValues::detect(layer, style);
        Self {
            color_prop,
            opacity_prop,
            per_feature_opacity,
            zoom,
            m_refs,
        }
    }

    pub(super) fn evaluate_props(&self, props: &FeatureProperties) -> FillShaderFeatureMetadata {
        let mut rgba = self
            .color_prop
            .and_then(|prop| prop.evaluate_for(props, self.zoom))
            .map_or(DEFAULT_MESH_COLOR, |c| [c.r, c.g, c.b, c.a]);
        if self.per_feature_opacity {
            rgba[0] *= rgba[3];
            rgba[1] *= rgba[3];
            rgba[2] *= rgba[3];
            rgba[3] = self
                .opacity_prop
                .and_then(|prop| prop.evaluate_for(props, self.zoom))
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
        }
        FillShaderFeatureMetadata::from_rgba(rgba)
    }

    /// Evaluates triangle colors for `feature_idx`, using memoization across repeated triangle
    /// m-value tuples (for example `"wall"` / `"roof"` part labels) to avoid per-triangle cloning.
    pub(super) fn triangle_colors(
        &self,
        layer: &DecodedMeshLayer<'_>,
        feature_idx: usize,
        tri_count: usize,
        base_props: &FeatureProperties,
    ) -> Vec<FillShaderFeatureMetadata> {
        let active_cols = active_spans(layer, &self.m_refs.triangle_cols, feature_idx);
        if active_cols.is_empty() {
            let color = self.evaluate_props(base_props);
            return vec![color; tri_count];
        }
        evaluate_scoped_colors(self, layer, &active_cols, tri_count, base_props)
    }

    /// Evaluates optional per-vertex colors when the style references vertex-scoped m-values.
    /// Returns `None` when no vertex-scoped m-value applies to `feature_idx`.
    pub(super) fn vertex_colors(
        &self,
        layer: &DecodedMeshLayer<'_>,
        feature_idx: usize,
        vert_count: usize,
        base_props: &FeatureProperties,
    ) -> Option<Vec<FillShaderFeatureMetadata>> {
        let active_cols = active_spans(layer, &self.m_refs.vertex_cols, feature_idx);
        if active_cols.is_empty() {
            return None;
        }
        Some(evaluate_scoped_colors(
            self,
            layer,
            &active_cols,
            vert_count,
            base_props,
        ))
    }
}

fn active_spans(
    layer: &DecodedMeshLayer<'_>,
    cols: &[usize],
    feature_idx: usize,
) -> Vec<(usize, Range<usize>)> {
    cols.iter()
        .filter_map(|&col_idx| {
            let span = layer.m_value_span(col_idx, feature_idx)?;
            (!span.is_empty()).then_some((col_idx, span))
        })
        .collect()
}

fn evaluate_scoped_colors(
    eval: &MeshColorEvaluator<'_>,
    layer: &DecodedMeshLayer<'_>,
    active_cols: &[(usize, Range<usize>)],
    elem_count: usize,
    base_props: &FeatureProperties,
) -> Vec<FillShaderFeatureMetadata> {
    let col_names: Vec<&str> = active_cols
        .iter()
        .filter_map(|&(col_idx, _)| layer.m_values().get(col_idx).map(|c| c.name()))
        .collect();
    let mut memo: FxHashMap<Vec<Option<PropAtom<'_>>>, FillShaderFeatureMetadata> =
        FxHashMap::default();
    let mut key_scratch: Vec<Option<PropAtom<'_>>> = Vec::with_capacity(active_cols.len());
    let mut scratch_props = base_props.clone();
    let mut out = Vec::with_capacity(elem_count);

    for local_idx in 0..elem_count {
        key_scratch.clear();
        for &(col_idx, ref span) in active_cols {
            let atom = span
                .start
                .checked_add(local_idx)
                .filter(|&abs| abs < span.end)
                .and_then(|abs| layer.m_value_atom_at(col_idx, abs));
            key_scratch.push(atom);
        }
        if let Some(&cached) = memo.get(key_scratch.as_slice()) {
            out.push(cached);
            continue;
        }
        for (slot, &name) in col_names.iter().enumerate() {
            match key_scratch.get(slot).copied().flatten() {
                Some(atom) => {
                    scratch_props.insert(name.to_owned(), atom.to_value());
                }
                None => match base_props.get(name) {
                    Some(orig) => {
                        scratch_props.insert(name.to_owned(), orig.clone());
                    }
                    None => {
                        scratch_props.remove(name);
                    }
                },
            }
        }
        let color = eval.evaluate_props(&scratch_props);
        memo.insert(key_scratch.clone(), color);
        out.push(color);
    }
    out
}
