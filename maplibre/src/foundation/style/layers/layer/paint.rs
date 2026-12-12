//! Typed paint fields and symbol layout values retained by layer serialization.

use csscolorparser::Color;
use serde::{Deserialize, Serialize};

use super::{LayerBlend, StyleProperty};
pub use crate::style::{
    property::{RasterResampling, ResamplingMode},
    symbol::SymbolPaint,
    translation::TranslateAnchor,
};

/// Base background color; properties outside this model are retained by layer serialization.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct BackgroundPaint {
    /// Background color property; rendering supports constant colors.
    #[serde(rename = "background-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_color: Option<StyleProperty<Color>>,
    /// Name of the image the background repeats instead of a colour, as written.
    #[serde(rename = "background-pattern", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_pattern: Option<serde_json::Value>,
    /// Opacity multiplied into the background color.
    #[serde(rename = "background-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_opacity: Option<StyleProperty<f32>>,
}

/// Polygon appearance; absent fields defer to the rendering path's defaults.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct FillPaint {
    /// Per-feature fill color property, before multiplying layer opacity.
    #[serde(rename = "fill-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<StyleProperty<Color>>,
    /// Colour of a one-pixel outline along the polygon's edges, per feature where data driven.
    #[serde(rename = "fill-outline-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_outline_color: Option<StyleProperty<Color>>,
    /// Opacity multiplied into the fill colour, per feature where data driven.
    #[serde(rename = "fill-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_opacity: Option<StyleProperty<f32>>,
    /// Name of the image the polygon repeats instead of a colour, as written: a string, a
    /// zoom expression or a feature expression.
    #[serde(rename = "fill-pattern", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_pattern: Option<serde_json::Value>,
    /// The style's `fill-antialias`, kept as written so the style serializes unchanged.
    #[serde(rename = "fill-antialias", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_antialias: Option<serde_json::Value>,
    /// Translation in screen pixels before conversion to tile units.
    #[serde(
        rename = "fill-translate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_translate: Option<crate::style::translation::Translation>,
    /// Coordinate frame for `fill_translate`.
    #[serde(rename = "fill-translate-anchor", default)]
    pub fill_translate_anchor: TranslateAnchor,
    /// W3C blend mode used to composite the entire fill layer onto the backdrop.
    #[serde(
        rename = "fill-layer-blend",
        default,
        skip_serializing_if = "LayerBlend::is_normal"
    )]
    pub fill_layer_blend: LayerBlend,
}

/// Extruded polygon appearance; heights are in metres above the ground.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct FillExtrusionPaint {
    /// Colour of the walls and roof, per feature where data driven.
    #[serde(rename = "fill-extrusion-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_color: Option<StyleProperty<Color>>,
    /// Name of the image the walls and roof repeat instead of a colour, as written.
    #[serde(rename = "fill-extrusion-pattern", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_pattern: Option<serde_json::Value>,
    /// Opacity of the whole layer at the view zoom.
    #[serde(rename = "fill-extrusion-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_opacity: Option<StyleProperty<f32>>,
    /// Height of the roof above the ground, per feature where data driven.
    #[serde(rename = "fill-extrusion-height")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_height: Option<StyleProperty<f32>>,
    /// Height of the bottom of the walls above the ground, per feature where data driven.
    #[serde(rename = "fill-extrusion-base")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_base: Option<StyleProperty<f32>>,
    /// Whether the walls darken towards their base; defaults to on.
    #[serde(rename = "fill-extrusion-vertical-gradient", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_vertical_gradient: Option<bool>,
    /// Renders extrusions as closed translucent 3D volumes (with floor caps, per-feature opacity,
    /// and depth-tested back/front shells without writing depth) so nested volumes remain visible.
    #[serde(rename = "fill-extrusion-translucent", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_extrusion_translucent: Option<bool>,
    /// Vertical datum of `fill-extrusion-base`: `"centroid-agl"` (default), `"msl"`, or `"agl"`.
    #[serde(
        rename = "fill-extrusion-base-datum",
        default,
        deserialize_with = "StyleProperty::<String>::deserialize_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_base_datum: Option<StyleProperty<String>>,
    /// Vertical datum of `fill-extrusion-height`: `"centroid-agl"` (default), `"msl"`, or `"agl"`.
    #[serde(
        rename = "fill-extrusion-height-datum",
        default,
        deserialize_with = "StyleProperty::<String>::deserialize_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_height_datum: Option<StyleProperty<String>>,
    /// Shell component emitted per feature: `"full"` (default), `"walls"`, `"roof"`, or `"floor"`.
    #[serde(
        rename = "fill-extrusion-part",
        default,
        deserialize_with = "StyleProperty::<String>::deserialize_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_part: Option<StyleProperty<String>>,
    /// Corner rounding radius in metres (or tile-scaled extrusion units) before extruding walls
    /// and roof; `0` keeps sharp polygon corners.
    #[serde(
        rename = "fill-extrusion-rounded-corner-distance",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_rounded_corner_distance: Option<StyleProperty<f32>>,
    /// Translation in screen pixels before conversion to tile units.
    #[serde(
        rename = "fill-extrusion-translate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_translate: Option<crate::style::translation::Translation>,
    /// Coordinate frame for `fill_extrusion_translate`.
    #[serde(rename = "fill-extrusion-translate-anchor", default)]
    pub fill_extrusion_translate_anchor: TranslateAnchor,
    /// Strength of wall/ground ambient occlusion in `0.0..=1.0`; `0.0` disables AO.
    #[serde(
        rename = "fill-extrusion-ambient-occlusion-intensity",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_ambient_occlusion_intensity: Option<StyleProperty<f32>>,
    /// Ambient occlusion radius in metres; defaults to `3.0`.
    #[serde(
        rename = "fill-extrusion-ambient-occlusion-radius",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_ambient_occlusion_radius: Option<StyleProperty<f32>>,
    /// Wall ambient occlusion radius in metres; overrides `fill-extrusion-ambient-occlusion-radius`.
    #[serde(
        rename = "fill-extrusion-ambient-occlusion-wall-radius",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub fill_extrusion_ambient_occlusion_wall_radius: Option<StyleProperty<f32>>,
}

/// Path appearance with widths and translations expressed in screen pixels.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct LinePaint {
    /// Per-feature stroke color property, before multiplying layer opacity.
    #[serde(rename = "line-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_color: Option<StyleProperty<Color>>,

    /// Stroke width in screen pixels, evaluated at the current zoom.
    #[serde(rename = "line-width")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub line_width: Option<StyleProperty<f32>>,
    /// Opacity multiplied into the line colour, per feature where data driven.
    #[serde(rename = "line-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_opacity: Option<StyleProperty<f32>>,
    /// Translation in screen pixels before conversion to tile units.
    #[serde(
        rename = "line-translate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub line_translate: Option<crate::style::translation::Translation>,
    /// Coordinate frame for `line_translate`.
    #[serde(rename = "line-translate-anchor", default)]
    pub line_translate_anchor: TranslateAnchor,
    /// Colour along the line as a function of `["line-progress"]`; replaces `line-color`.
    #[serde(
        rename = "line-gradient",
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_gradient: Option<StyleProperty<Color>>,
    /// Distance in pixels the line is moved to the right of its direction, at the view zoom.
    #[serde(
        rename = "line-offset",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_offset: Option<StyleProperty<f32>>,
    /// Width in pixels of the empty band along the middle of the line, at the view zoom.
    #[serde(
        rename = "line-gap-width",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_gap_width: Option<StyleProperty<f32>>,
    /// Blur of the line's edges in pixels, at the view zoom.
    #[serde(
        rename = "line-blur",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_blur: Option<StyleProperty<f32>>,
    /// Name of the image drawn along the line instead of a colour, as written: a string, a
    /// zoom expression or a feature expression.
    #[serde(rename = "line-pattern", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_pattern: Option<serde_json::Value>,
    /// Alternating dash and gap lengths in line-width units, evaluated at integer zoom.
    #[serde(
        rename = "line-dasharray",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub line_dasharray: Option<serde_json::Value>,
    /// Altitude of the stroked path in metres, per feature where data driven.
    #[serde(
        rename = "line-elevation",
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub line_elevation: Option<StyleProperty<f32>>,
    /// Vertical datum of `line-elevation`: `"msl"` (default when `line-elevation` is set) or `"agl"`.
    #[serde(
        rename = "line-elevation-datum",
        default,
        deserialize_with = "StyleProperty::<String>::deserialize_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub line_elevation_datum: Option<StyleProperty<String>>,
    /// W3C blend mode used to composite the entire line layer onto the backdrop.
    #[serde(
        rename = "line-layer-blend",
        default,
        skip_serializing_if = "LayerBlend::is_normal"
    )]
    pub line_layer_blend: LayerBlend,
}

/// Raster image adjustments retained for serialization and validation.
/// Rendering supports only neutral adjustments and linear sampling; [`crate::style::Style::validate`]
/// reports non-neutral values. `Default` sets neutral values and disables fading.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RasterPaint {
    /// Upper brightness mapping bound in 0..=1; the neutral value is 1.
    #[serde(rename = "raster-brightness-max")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_brightness_max: Option<StyleProperty<f32>>,
    /// Lower brightness mapping bound in 0..=1; the neutral value is 0.
    #[serde(rename = "raster-brightness-min")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_brightness_min: Option<StyleProperty<f32>>,
    /// Contrast adjustment in -1..=1; zero preserves the source contrast.
    #[serde(rename = "raster-contrast")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_contrast: Option<StyleProperty<f32>>,
    /// Requested tile fade duration in milliseconds; zero disables fading.
    #[serde(rename = "raster-fade-duration")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_fade_duration: Option<u32>,
    /// Requested hue rotation in degrees; zero preserves source colors.
    #[serde(rename = "raster-hue-rotate")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_hue_rotate: Option<StyleProperty<f32>>,
    /// Layer alpha multiplier in 0..=1; one preserves source alpha.
    #[serde(rename = "raster-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_opacity: Option<StyleProperty<f32>>,
    /// Requested texture filter; omission and the renderer default use linear sampling.
    #[serde(rename = "raster-resampling")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_resampling: Option<RasterResampling>,
    /// Saturation adjustment in -1..=1; zero preserves source saturation.
    #[serde(rename = "raster-saturation")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raster_saturation: Option<StyleProperty<f32>>,
    /// W3C blend mode used to composite the entire raster layer onto the backdrop.
    #[serde(
        rename = "raster-layer-blend",
        default,
        skip_serializing_if = "LayerBlend::is_normal"
    )]
    pub raster_layer_blend: LayerBlend,
}

impl Default for RasterPaint {
    fn default() -> Self {
        RasterPaint {
            raster_brightness_max: Some(StyleProperty::Constant(1.0)),
            raster_brightness_min: Some(StyleProperty::Constant(0.0)),
            raster_contrast: Some(StyleProperty::Constant(0.0)),
            raster_fade_duration: Some(0),
            raster_hue_rotate: Some(StyleProperty::Constant(0.0)),
            raster_opacity: Some(StyleProperty::Constant(1.0)),
            raster_resampling: Some(RasterResampling::Constant(ResamplingMode::Linear)),
            raster_saturation: Some(StyleProperty::Constant(0.0)),
            raster_layer_blend: LayerBlend::Normal,
        }
    }
}

/// 3D landmark triangle mesh appearance for MLT v2 `Meshes` layers.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MeshPaint {
    /// Surface color of triangles or vertices, optionally reading feature properties or m-values.
    #[serde(rename = "mesh-color")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<Color>::deserialize_color_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh_color: Option<StyleProperty<Color>>,
    /// Opacity multiplier in `0..=1` applied across the mesh layer or per feature/part.
    #[serde(rename = "mesh-opacity")]
    #[serde(
        default,
        deserialize_with = "StyleProperty::<f32>::deserialize_f32_or_none"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh_opacity: Option<StyleProperty<f32>>,
    /// Horizontal translation in screen pixels before conversion to tile units.
    #[serde(
        rename = "mesh-translate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub mesh_translate: Option<crate::style::translation::Translation>,
    /// Coordinate frame for `mesh_translate`.
    #[serde(rename = "mesh-translate-anchor", default)]
    pub mesh_translate_anchor: TranslateAnchor,
}

impl MeshPaint {
    /// Returns the layer-wide opacity at `zoom` when feature-constant, defaulting to `1.0`.
    pub fn layer_opacity_at(&self, zoom: f64) -> f32 {
        self.mesh_opacity
            .as_ref()
            .filter(|prop| prop.is_feature_constant())
            .and_then(|prop| prop.evaluate_at_zoom(zoom))
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    /// Returns `true` when `mesh-opacity` varies per feature or per triangle/vertex m-value.
    pub fn has_per_feature_opacity(&self) -> bool {
        self.mesh_opacity
            .as_ref()
            .is_some_and(|prop| !prop.is_feature_constant())
    }
}

/// Empty typed paint marker for `"type": "custom"` layers rendered by host [`CustomStyleLayer`](crate::custom_layer::CustomStyleLayer) implementations.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CustomPaint {}
