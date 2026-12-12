//! Retained per-entry feature attributes for in-place GPU paint and `feature-state` updates.

/// Binary wire encoding of [`BucketFeatureEntry`] slices for worker transport.
pub mod wire;

use std::sync::Arc;

use rustc_hash::FxHashMap as HashMap;

pub(crate) use crate::style::layer::classify::layer_retains_feature_paint;
use crate::{
    style::{
        expression::FeatureProperties,
        layer::{LayerPaint, StyleLayer},
        pattern_key,
    },
    tcs::tiles::TileComponent,
    vector::pattern::per_feature_pattern,
};

/// Two colours, straight RGBA in 0..=1, in the four lanes of one feature colour: each lane holds
/// two 8-bit channels as `-(256 a + b) - 1`, which an `f32` keeps exactly, as GL JS packs
/// colours. The vertex slots of a circle are all taken, so a stroke colour that varies by
/// feature shares the lanes of the fill's. A plain colour is never negative, so the sign tells
/// the shader which a vertex holds, whatever the layer's style says now: a tile built before a
/// paint change keeps drawing as it was built until its replacement arrives.
pub fn pack_circle_colors(fill: [f32; 4], stroke: [f32; 4]) -> [f32; 4] {
    let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round();
    let pair = |high: f32, low: f32| -(byte(high) * 256.0 + byte(low)) - 1.0;
    [
        pair(fill[0], fill[1]),
        pair(fill[2], fill[3]),
        pair(stroke[0], stroke[1]),
        pair(stroke[2], stroke[3]),
    ]
}

/// How much of each feature a layer's retained [`BucketFeatureEntry`]s keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum FeaturePaintRetention {
    /// Every slot of a bucket shares one colour, so nothing is kept.
    #[default]
    None,
    /// Slots differ only by [`BucketEntryKind`] (a fill beside its outline, a gradient line's
    /// length), so entries keep the kind and share one empty property map.
    SlotKinds,
    /// Paint reads feature properties or `feature-state`, so entries keep both.
    Full,
}

/// The retention `layer`'s buckets need for their paint to be refreshed in place.
pub(crate) fn feature_paint_retention(layer: &StyleLayer) -> FeaturePaintRetention {
    if layer_retains_feature_paint(layer) {
        return FeaturePaintRetention::Full;
    }
    #[cfg(target_arch = "wasm32")]
    {
        FeaturePaintRetention::None
    }
    #[cfg(not(target_arch = "wasm32"))]
    match layer.paint.as_ref() {
        Some(LayerPaint::Fill(fill)) if fill.outline_color().is_some() => {
            FeaturePaintRetention::SlotKinds
        }
        Some(LayerPaint::Line(line)) if line.line_gradient.is_some() => {
            FeaturePaintRetention::SlotKinds
        }
        _ => FeaturePaintRetention::None,
    }
}

/// Distinguishes how a bucket feature entry computes its RGBA metadata vector.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BucketEntryKind {
    /// Standard polygon fill, extrusion building part, circle quad, or heatmap point.
    Feature,
    /// Stroked path carrying its tessellated tile-space length for `line-gradient`.
    Line {
        /// Maximum contour path length in tile units recorded during stroke tessellation.
        length: f32,
    },
    /// One-pixel `fill-outline-color` stroke emitted immediately after a polygon's fill.
    FillOutline,
}

/// Source feature identity and attributes for one entry of `AvailableVectorLayerBucket::feature_indices`.
#[derive(Clone, Debug)]
pub struct BucketFeatureEntry {
    /// Raw MVT or numeric GeoJSON feature ID, if present.
    pub raw_id: Option<u64>,
    /// Shared feature properties (including internal `\u{1}state_id` and `\u{1}state:*` keys).
    pub properties: Arc<FeatureProperties>,
    /// Entry kind controlling whether `fill-outline-color` or `line-gradient` length applies.
    pub kind: BucketEntryKind,
}

/// Per-style-layer retained feature entries for a loaded tile, mirroring committed and pending
/// vector buckets so GPU `FillShaderFeatureMetadata` can be refreshed without re-tessellation.
#[derive(Default, Debug)]
pub struct TileFeaturePaintComponent {
    /// Entries matching the currently uploaded buckets in `VectorLayerBucketComponent`.
    pub committed: HashMap<String, Vec<BucketFeatureEntry>>,
    /// Entries matching staged replacement buckets in `LayerReplacements::vector`.
    pub pending: HashMap<String, Vec<BucketFeatureEntry>>,
}

impl TileComponent for TileFeaturePaintComponent {}

/// Re-evaluates per-entry RGBA feature metadata for `style_layer` at `style_zoom`, matching the
/// exact encoding produced by [`crate::vector::tessellation::ZeroTessellator`].
pub(crate) fn evaluate_bucket_colors(
    style_layer: &StyleLayer,
    entries: &[BucketFeatureEntry],
    style_zoom: f64,
) -> Vec<[f32; 4]> {
    let Some(paint) = style_layer.paint.as_ref() else {
        return vec![[0.0, 0.0, 0.0, 1.0]; entries.len()];
    };
    let opacity = paint.opacity();
    let mut fallback_color = [0.0, 0.0, 0.0, 1.0];
    let mut style_property = None;
    let mut outline_property = None;
    let mut pattern_property = None;
    let mut line_gradient = false;
    let mut premultiply_extrusion_rgb = false;
    let mut circle_stroke_color = None;

    match paint {
        LayerPaint::Fill(fill) if fill.fill_pattern.is_some() => {
            fallback_color = [1.0; 4];
            pattern_property = per_feature_pattern(paint);
        }
        LayerPaint::Fill(fill) => {
            style_property = fill.fill_color.as_ref();
            outline_property = fill.outline_color();
        }
        LayerPaint::FillExtrusion(ext) if ext.fill_extrusion_pattern.is_some() => {
            fallback_color = [1.0; 4];
            pattern_property = per_feature_pattern(paint);
        }
        LayerPaint::FillExtrusion(ext) => {
            if ext.uses_elevation_color() {
                fallback_color = [1.0; 4];
            } else {
                style_property = ext.fill_extrusion_color.as_ref();
                premultiply_extrusion_rgb =
                    ext.fill_extrusion_translucent != Some(true) && ext.has_per_feature_opacity();
            }
        }
        LayerPaint::Circle(circle) => {
            style_property = circle.circle_color.as_ref();
            circle_stroke_color = circle.stroke_color_per_feature();
        }
        LayerPaint::Line(line) => {
            pattern_property = per_feature_pattern(paint);
            style_property = line.line_color.as_ref();
            line_gradient = line.line_gradient.is_some();
        }
        LayerPaint::Background(bg) => {
            style_property = bg.background_color.as_ref();
        }
        _ => {}
    }

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let props = entry.properties.as_ref();
        let feat_opacity = opacity.as_ref().map_or(1.0, |prop| {
            prop.evaluate_for(props, style_zoom)
                .unwrap_or(1.0)
                .clamp(0.0, 1.0)
        });
        match entry.kind {
            BucketEntryKind::FillOutline => {
                let color = outline_property
                    .as_ref()
                    .and_then(|prop| prop.evaluate_for(props, style_zoom))
                    .map_or([0.0, 0.0, 0.0, 0.0], |c| {
                        [c.r, c.g, c.b, c.a * feat_opacity]
                    });
                out.push(color);
            }
            BucketEntryKind::Feature | BucketEntryKind::Line { .. } => {
                let mut color = style_property
                    .and_then(|prop| prop.evaluate_for(props, style_zoom))
                    .map_or(fallback_color, |c| [c.r, c.g, c.b, c.a]);
                if line_gradient {
                    let length = match entry.kind {
                        BucketEntryKind::Line { length } => length,
                        _ => 0.0,
                    };
                    color = [length, 0.0, 0.0, 1.0];
                }
                if premultiply_extrusion_rgb {
                    color[0] *= color[3];
                    color[1] *= color[3];
                    color[2] *= color[3];
                    color[3] = 1.0;
                }
                color[3] *= feat_opacity;
                if let Some(prop) = &pattern_property {
                    color[0] = pattern_key::pattern_value(
                        prop.evaluate_for(props, style_zoom)
                            .as_ref()
                            .map(|name| name.0.as_str()),
                    );
                }
                if let Some(stroke_prop) = circle_stroke_color {
                    let stroke = stroke_prop
                        .evaluate_for(props, style_zoom)
                        .map_or([0.0, 0.0, 0.0, 1.0], |c| c.to_array());
                    color = pack_circle_colors(color, stroke);
                }
                out.push(color);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::expression::{FeatureProperties, Value};

    fn entry_with_tag(id: u64) -> BucketFeatureEntry {
        let mut props = FeatureProperties::default();
        props.insert("tag".to_owned(), Value::Number(id as f64));
        BucketFeatureEntry {
            raw_id: Some(id),
            properties: Arc::new(props),
            kind: BucketEntryKind::Feature,
        }
    }

    #[test]
    fn standard_extrusion_premultiplies_rgb_and_writes_feature_opacity() {
        let layer: StyleLayer = serde_json::from_value(serde_json::json!({
            "id": "ext-opacity",
            "type": "fill-extrusion",
            "paint": {
                "fill-extrusion-color": "rgba(255, 0, 0, 0.5)",
                "fill-extrusion-opacity": ["case", ["==", ["get", "tag"], 1], 0.0, 0.75]
            }
        }))
        .expect("layer");
        let entries = vec![entry_with_tag(1), entry_with_tag(2)];
        let colors = evaluate_bucket_colors(&layer, &entries, 14.0);
        let first = colors.first().copied().unwrap_or_default();
        let second = colors.get(1).copied().unwrap_or_default();
        assert!((first[0] - 0.5).abs() < 0.02);
        assert!(first[3].abs() < 1e-6);
        assert!((second[0] - 0.5).abs() < 0.02);
        assert!((second[3] - 0.75).abs() < 1e-5);
    }

    #[test]
    fn elevation_color_extrusion_emits_white_base_with_feature_opacity() {
        let layer: StyleLayer = serde_json::from_value(serde_json::json!({
            "id": "ext-elevation",
            "type": "fill-extrusion",
            "paint": {
                "fill-extrusion-color": [
                    "interpolate",
                    ["linear"],
                    ["elevation"],
                    0.0,
                    "rgb(0, 0, 255)",
                    100.0,
                    "rgb(255, 0, 0)"
                ],
                "fill-extrusion-opacity": ["case", ["==", ["get", "tag"], 1], 0.25, 1.0]
            }
        }))
        .expect("layer");
        let entries = vec![entry_with_tag(1), entry_with_tag(2)];
        let colors = evaluate_bucket_colors(&layer, &entries, 14.0);
        assert_eq!(colors.first().copied(), Some([1.0, 1.0, 1.0, 0.25]));
        assert_eq!(colors.get(1).copied(), Some([1.0, 1.0, 1.0, 1.0]));
    }
}
