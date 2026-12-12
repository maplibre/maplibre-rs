//! Uniform values for readable text and sprite rendering.
use bytemuck_derive::{Pod, Zeroable};

use crate::style::{expression::FeatureProperties, layer::SymbolPaint};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, PartialEq)]
pub(in crate::layers::sdf) struct SymbolUniforms {
    pub text_color: [f32; 4],
    pub halo_color: [f32; 4],
    pub icon_color: [f32; 4],
    pub icon_halo_color: [f32; 4],
    pub text: [f32; 4],
    pub icon: [f32; 4],
    pub text_layout: [f32; 4],
    pub icon_layout: [f32; 4],
    pub atlas: [f32; 4],
    pub placement: [f32; 4],
    /// Shift in screen pixels of text (x, y) and icons (z, w) whose translation follows the
    /// viewport.
    pub translate: [f32; 4],
}

#[derive(Clone, Copy)]
pub(in crate::layers::sdf) struct SymbolPartMetrics {
    pub size: f32,
    pub padding: f32,
    pub keep_upright: bool,
    pub map_aligned: bool,
    pub follows_line: bool,
    pub angle: f32,
    pub ground_align: f32,
    pub translate: [f32; 2],
}

/// Whether text along a line is placed glyph by glyph: it turns with the map, whether it lies
/// on the map plane or stands upright to the viewer, or each glyph stands upright on the screen
/// along the line (`viewport-glyph`). Text aligned with the viewport keeps the straight layout
/// at the anchor.
pub(crate) fn text_follows_line(paint: &SymbolPaint, zoom: f64) -> bool {
    SymbolUniforms::new(paint, zoom, [1, 1])
        .part_metrics(true)
        .follows_line
        || glyphs_stay_upright(paint, zoom)
}

/// Whether the layer places its symbols along lines at `zoom`.
fn line_placed(paint: &SymbolPaint, zoom: f64) -> bool {
    paint
        .layout_enum("symbol-placement", zoom)
        .is_some_and(|value| matches!(value.as_str(), "line" | "line-center"))
}

/// Whether the glyphs of text along a line are placed along it each upright on the screen, as
/// GL JS's `viewport-glyph` rotation alignment places them: road shields in a row stay level
/// while the row follows its road.
pub(crate) fn glyphs_stay_upright(paint: &SymbolPaint, zoom: f64) -> bool {
    paint
        .layout_enum("text-rotation-alignment", zoom)
        .as_deref()
        == Some("viewport-glyph")
        && line_placed(paint, zoom)
}

impl SymbolUniforms {
    pub fn new(paint: &SymbolPaint, zoom: f64, size: [u32; 2]) -> Self {
        let properties = FeatureProperties::default();
        let number = |name, fallback| paint.number(name, &properties, zoom, fallback);
        Self {
            text_color: color(paint, "text-color", zoom, [0.0, 0.0, 0.0, 1.0]),
            halo_color: color(paint, "text-halo-color", zoom, [0.0; 4]),
            icon_color: color(paint, "icon-color", zoom, [0.0, 0.0, 0.0, 1.0]),
            icon_halo_color: color(paint, "icon-halo-color", zoom, [0.0; 4]),
            text: [
                paint
                    .text_size
                    .as_ref()
                    .and_then(|value| value.evaluate_at_zoom(zoom))
                    .unwrap_or(16.0),
                number("text-halo-width", 0.0),
                number("text-halo-blur", 0.0),
                number("text-opacity", 1.0),
            ],
            icon: [
                number("icon-size", 1.0),
                number("icon-halo-width", 0.0),
                number("icon-halo-blur", 0.0),
                number("icon-opacity", 1.0),
            ],
            text_layout: layout(paint, "text", &properties, zoom),
            icon_layout: layout(paint, "icon", &properties, zoom),
            atlas: [size[0] as f32, size[1] as f32, 0.0, 0.0],
            placement: [
                number("text-padding", 2.0),
                number("icon-padding", 2.0),
                keep_upright(paint, "text", true, zoom),
                keep_upright(paint, "icon", false, zoom),
            ],
            translate: {
                let [text_x, text_y] = crate::sdf::translation::viewport_shift(paint, "text", zoom);
                let [icon_x, icon_y] = crate::sdf::translation::viewport_shift(paint, "icon", zoom);
                [text_x, text_y, icon_x, icon_y]
            },
        }
    }
}

impl SymbolUniforms {
    /// The uniforms with `text-size` and `icon-size` evaluated for one feature's properties:
    /// a data-driven size has no value for the layer as a whole, and a label collides by the
    /// size it is drawn at.
    pub fn with_feature_sizes(
        mut self,
        paint: &SymbolPaint,
        properties: &FeatureProperties,
        zoom: f64,
    ) -> Self {
        let text_data_driven = paint
            .text_size
            .as_ref()
            .is_some_and(|s| !s.is_feature_constant());
        let icon_data_driven = paint
            .compiled_property::<f32>("icon-size")
            .is_some_and(|s| !s.is_feature_constant());
        let icon_align_data_driven = has_data_driven_icon_alignment(paint);
        if !text_data_driven && !icon_data_driven && !icon_align_data_driven {
            return self;
        }
        if text_data_driven {
            self.text[0] = feature_style(paint, "text", properties, zoom)[2][0];
        }
        if icon_data_driven {
            self.icon[0] = feature_style(paint, "icon", properties, zoom)[2][0];
        }
        if icon_align_data_driven {
            self.icon_layout = icon_alignment_for_feature(paint, properties, zoom);
        }
        self
    }

    #[inline]
    pub(in crate::layers::sdf) fn needs_separate_halo(
        &self,
        paint: &SymbolPaint,
        zoom: f64,
    ) -> bool {
        self.text[1] > 1.0
            || self.icon[1] > 1.0
            || (self.text[1] > 0.0
                && paint.number("text-letter-spacing", &Default::default(), zoom, 0.0) < 0.0)
    }

    #[inline]
    pub(in crate::layers::sdf) fn is_any_map_aligned(&self) -> bool {
        self.text_layout[0] > 0.5 || self.icon_layout[0] > 0.5
    }

    #[inline]
    pub(in crate::layers::sdf) fn part_metrics(&self, text: bool) -> SymbolPartMetrics {
        let (size, padding, keep_upright, layout, translate) = if text {
            (
                self.text[0],
                self.placement[0],
                self.placement[2] > 0.5,
                self.text_layout,
                [self.translate[0], self.translate[1]],
            )
        } else {
            (
                self.icon[0],
                self.placement[1],
                self.placement[3] > 0.5,
                self.icon_layout,
                [self.translate[2], self.translate[3]],
            )
        };
        SymbolPartMetrics {
            size,
            padding,
            keep_upright,
            map_aligned: layout[0] > 0.5,
            follows_line: layout[1] > 0.5,
            angle: layout[2],
            ground_align: layout[3],
            translate,
        }
    }
}

/// The fill colour, halo colour and size, halo width, halo blur and opacity of a feature's text
/// (`prefix` "text") or icon (`prefix` "icon"), each evaluated for its properties.
pub(crate) fn feature_style(
    paint: &SymbolPaint,
    prefix: &str,
    properties: &FeatureProperties,
    zoom: f64,
) -> [[f32; 4]; 3] {
    let is_text = prefix == "text";
    let (color_name, halo_color_name, halo_width_name, halo_blur_name, opacity_name) = if is_text {
        (
            "text-color",
            "text-halo-color",
            "text-halo-width",
            "text-halo-blur",
            "text-opacity",
        )
    } else {
        (
            "icon-color",
            "icon-halo-color",
            "icon-halo-width",
            "icon-halo-blur",
            "icon-opacity",
        )
    };
    let color = |full_name: &str, fallback: [f32; 4]| {
        if let Some(prop) = paint.compiled_property::<csscolorparser::Color>(full_name) {
            let res = if prop.is_feature_constant() {
                prop.evaluate_at_zoom(zoom)
            } else {
                prop.evaluate_for(properties, zoom)
            };
            return res.map_or(fallback, |color| color.to_array());
        }
        fallback
    };
    let number = |full_name: &str, fallback: f32| {
        if let Some(prop) = paint.compiled_property::<f32>(full_name) {
            let res = if prop.is_feature_constant() {
                prop.evaluate_at_zoom(zoom)
            } else {
                prop.evaluate_for(properties, zoom)
            };
            return res.filter(|value| value.is_finite()).unwrap_or(fallback);
        }
        fallback
    };
    let size = if is_text {
        if let Some(prop) = &paint.text_size {
            if prop.is_feature_constant() {
                prop.evaluate_at_zoom(zoom).unwrap_or(16.0)
            } else {
                prop.evaluate_for(properties, zoom).unwrap_or(16.0)
            }
        } else {
            16.0
        }
    } else {
        number("icon-size", 1.0)
    };
    [
        color(color_name, [0.0, 0.0, 0.0, 1.0]),
        color(halo_color_name, [0.0; 4]),
        [
            size,
            number(halo_width_name, 0.0),
            number(halo_blur_name, 0.0),
            number(opacity_name, 1.0),
        ],
    ]
}

fn color(paint: &SymbolPaint, name: &str, zoom: f64, fallback: [f32; 4]) -> [f32; 4] {
    let Some(color) = paint
        .compiled_property::<csscolorparser::Color>(name)
        .and_then(|prop| prop.evaluate_at_zoom(zoom))
    else {
        return fallback;
    };
    color.to_array()
}

pub(in crate::layers::sdf) fn has_data_driven_icon_alignment(paint: &SymbolPaint) -> bool {
    paint
        .compiled_property::<crate::style::layer::TextField>("icon-rotation-alignment")
        .is_some_and(|prop| !prop.is_feature_constant())
}

pub(in crate::layers::sdf) fn icon_alignment_for_feature(
    paint: &SymbolPaint,
    properties: &FeatureProperties,
    zoom: f64,
) -> [f32; 4] {
    layout(paint, "icon", properties, zoom)
}

fn layout(
    paint: &SymbolPaint,
    prefix: &str,
    properties: &FeatureProperties,
    zoom: f64,
) -> [f32; 4] {
    let read = |suffix: &str| {
        if prefix == "icon" && suffix == "rotation-alignment" {
            paint.text("icon-rotation-alignment", properties, zoom)
        } else {
            paint.layout_enum(&format!("{prefix}-{suffix}"), zoom)
        }
    };
    let rotation = read("rotation-alignment");
    let map_rotation = rotation.as_deref() == Some("map")
        || (rotation.as_deref().unwrap_or("auto") == "auto" && line_placed(paint, zoom));
    let pitch = read("pitch-alignment");
    let map_pitch = pitch.as_deref() == Some("map")
        || (pitch.as_deref().unwrap_or("auto") == "auto" && map_rotation);
    [
        u32::from(map_pitch) as f32,
        u32::from(map_rotation) as f32,
        // The tessellator bakes the rotation into each symbol's corners.
        0.0,
        u32::from(paint.uses_shared_height() || paint.height_follows_ground(prefix)) as f32,
    ]
}

fn keep_upright(paint: &SymbolPaint, prefix: &str, fallback: bool, zoom: f64) -> f32 {
    let line = line_placed(paint, zoom);
    f32::from(
        line && paint
            .properties
            .get(&format!("{prefix}-keep-upright"))
            .and_then(|v| v.as_bool())
            .unwrap_or(fallback),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdf_icons_default_to_black_and_text_to_black_like_the_specification() {
        let uniforms = SymbolUniforms::new(&SymbolPaint::default(), 12.0, [1, 1]);
        assert_eq!(uniforms.icon_color, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(uniforms.text_color, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn nan_text_size_and_numeric_paint_fall_back_to_spec_defaults() {
        let paint: SymbolPaint = serde_json::from_value(serde_json::json!({
            "text-size": ["sqrt", -1],
            "text-opacity": ["sqrt", -1],
            "icon-size": ["/", 0, 0]
        }))
        .unwrap_or_default();
        let uniforms = SymbolUniforms::new(&paint, 5.0, [1, 1]);
        assert_eq!(uniforms.text[0], 16.0);
        assert_eq!(uniforms.text[3], 1.0);
        assert_eq!(uniforms.icon[0], 1.0);

        let data_paint: SymbolPaint = serde_json::from_value(serde_json::json!({
            "text-size": ["sqrt", ["get", "x"]],
            "text-opacity": ["/", 0, ["get", "z"]]
        }))
        .unwrap_or_default();
        let mut props = FeatureProperties::default();
        props.insert(
            "x".to_string(),
            crate::style::expression::Value::Number(-4.0),
        );
        props.insert(
            "z".to_string(),
            crate::style::expression::Value::Number(0.0),
        );
        let [_, _, numbers] = feature_style(&data_paint, "text", &props, 5.0);
        assert_eq!(numbers[0], 16.0);
        assert_eq!(numbers[3], 1.0);
    }

    #[test]
    fn icon_rotation_alignment_supports_zoom_and_data_driven_expressions() {
        let data_paint: SymbolPaint = serde_json::from_value(serde_json::json!({
            "symbol-placement": "point",
            "icon-rotation-alignment": ["match", ["get", "mode"], "road", "map", "viewport"],
            "icon-pitch-alignment": "auto"
        }))
        .unwrap_or_default();
        assert!(has_data_driven_icon_alignment(&data_paint));

        let mut road_props = FeatureProperties::default();
        road_props.insert(
            "mode".to_string(),
            crate::style::expression::Value::from("road"),
        );
        let road_uniforms = SymbolUniforms::new(&data_paint, 12.0, [1, 1]).with_feature_sizes(
            &data_paint,
            &road_props,
            12.0,
        );
        assert_eq!(road_uniforms.icon_layout[0], 1.0);
        assert_eq!(road_uniforms.icon_layout[1], 1.0);

        let mut pin_props = FeatureProperties::default();
        pin_props.insert(
            "mode".to_string(),
            crate::style::expression::Value::from("pin"),
        );
        let pin_uniforms = SymbolUniforms::new(&data_paint, 12.0, [1, 1]).with_feature_sizes(
            &data_paint,
            &pin_props,
            12.0,
        );
        assert_eq!(pin_uniforms.icon_layout[0], 0.0);
        assert_eq!(pin_uniforms.icon_layout[1], 0.0);

        let zoom_paint: SymbolPaint = serde_json::from_value(serde_json::json!({
            "symbol-placement": "point",
            "icon-rotation-alignment": ["step", ["zoom"], "viewport", 12, "map"],
            "icon-pitch-alignment": "auto"
        }))
        .unwrap_or_default();
        assert!(!has_data_driven_icon_alignment(&zoom_paint));
        assert_eq!(
            SymbolUniforms::new(&zoom_paint, 10.0, [1, 1]).icon_layout[1],
            0.0
        );
        assert_eq!(
            SymbolUniforms::new(&zoom_paint, 13.0, [1, 1]).icon_layout[1],
            1.0
        );

        let line_auto: SymbolPaint = serde_json::from_value(serde_json::json!({
            "symbol-placement": "line",
            "icon-rotation-alignment": ["match", ["get", "mode"], "flat", "viewport", "auto"],
            "icon-pitch-alignment": "auto"
        }))
        .unwrap_or_default();
        let auto_align =
            icon_alignment_for_feature(&line_auto, &FeatureProperties::default(), 12.0);
        assert_eq!(auto_align[0], 1.0);
        assert_eq!(auto_align[1], 1.0);
        let mut flat_props = FeatureProperties::default();
        flat_props.insert(
            "mode".to_string(),
            crate::style::expression::Value::from("flat"),
        );
        let flat_align = icon_alignment_for_feature(&line_auto, &flat_props, 12.0);
        assert_eq!(flat_align[0], 0.0);
        assert_eq!(flat_align[1], 0.0);
    }
}
