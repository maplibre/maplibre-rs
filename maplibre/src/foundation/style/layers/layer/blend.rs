//! W3C Compositing and Blending Level 1 layer blend modes for `*-layer-blend`.

use serde::{Deserialize, Serialize};

/// How a whole style layer composites with the rendered backdrop beneath it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum LayerBlend {
    /// Standard source-over alpha compositing directly onto the frame target.
    #[default]
    Normal,
    /// Multiplies source and backdrop RGB components.
    Multiply,
    /// Complementary multiply (`1 - (1 - src) * (1 - dst)`).
    Screen,
    /// Multiplies dark backdrop areas and screens light backdrop areas.
    Overlay,
    /// Selects component-wise darker color between source and backdrop.
    Darken,
    /// Selects component-wise lighter color between source and backdrop.
    Lighten,
    /// Brightens backdrop to reflect source color.
    ColorDodge,
    /// Darkens backdrop to reflect source color.
    ColorBurn,
    /// Overlay with source and backdrop roles swapped.
    HardLight,
    /// Softened contrast adjustment based on source luminance.
    SoftLight,
    /// Subtracts the darker of source and backdrop from the lighter.
    Difference,
    /// Softer inversion contrast between source and backdrop.
    Exclusion,
    /// Takes source hue with backdrop saturation and luminosity.
    Hue,
    /// Takes source saturation with backdrop hue and luminosity.
    Saturation,
    /// Takes source hue and saturation with backdrop luminosity.
    Color,
    /// Takes source luminosity with backdrop hue and saturation.
    Luminosity,
    /// Additive blending (`src + dst`).
    PlusLighter,
}

impl LayerBlend {
    /// Returns `true` when the layer uses default source-over compositing without isolation.
    #[inline]
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }

    /// Parses a W3C kebab-case blend mode name from a style JSON string.
    pub fn parse_str(value: &str) -> Option<Self> {
        Some(match value {
            "normal" => Self::Normal,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            "plus-lighter" => Self::PlusLighter,
            _ => return None,
        })
    }

    /// Whether this blend mode requires sampling a copy of the backdrop color target in a shader.
    ///
    /// `Normal`, `Screen`, and `PlusLighter` are expressible with fixed-function hardware blending.
    #[inline]
    pub fn reads_backdrop(self) -> bool {
        !matches!(self, Self::Normal | Self::Screen | Self::PlusLighter)
    }

    /// Encodes the shader blend mode constant passed to `layer_composite.wgsl`.
    #[inline]
    pub fn shader_mode(self) -> u32 {
        match self {
            Self::Normal | Self::Screen | Self::PlusLighter => 0,
            Self::Multiply => 1,
            Self::Overlay => 2,
            Self::Color => 3,
            Self::Luminosity => 4,
            Self::HardLight => 5,
            Self::Difference => 6,
            Self::Exclusion => 7,
            Self::Darken => 8,
            Self::Lighten => 9,
            Self::SoftLight => 10,
            Self::ColorDodge => 11,
            Self::ColorBurn => 12,
            Self::Hue => 13,
            Self::Saturation => 14,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::style::Style;

    const ALL_MODES: [(&str, LayerBlend); 17] = [
        ("normal", LayerBlend::Normal),
        ("multiply", LayerBlend::Multiply),
        ("screen", LayerBlend::Screen),
        ("overlay", LayerBlend::Overlay),
        ("darken", LayerBlend::Darken),
        ("lighten", LayerBlend::Lighten),
        ("color-dodge", LayerBlend::ColorDodge),
        ("color-burn", LayerBlend::ColorBurn),
        ("hard-light", LayerBlend::HardLight),
        ("soft-light", LayerBlend::SoftLight),
        ("difference", LayerBlend::Difference),
        ("exclusion", LayerBlend::Exclusion),
        ("hue", LayerBlend::Hue),
        ("saturation", LayerBlend::Saturation),
        ("color", LayerBlend::Color),
        ("luminosity", LayerBlend::Luminosity),
        ("plus-lighter", LayerBlend::PlusLighter),
    ];

    #[test]
    fn parses_and_round_trips_all_17_w3c_blend_modes() {
        let mut shader_modes = HashSet::new();
        for (name, expected) in ALL_MODES {
            assert_eq!(LayerBlend::parse_str(name), Some(expected));
            let json = serde_json::to_string(&expected).expect("serialize blend");
            assert_eq!(json, format!("\"{name}\""));
            let back: LayerBlend = serde_json::from_str(&json).expect("deserialize blend");
            assert_eq!(back, expected);
            if expected.reads_backdrop() {
                let code = expected.shader_mode();
                assert!((1..=14).contains(&code));
                assert!(shader_modes.insert(code), "duplicate shader mode {code}");
            } else {
                assert_eq!(expected.shader_mode(), 0);
            }
        }
        assert_eq!(shader_modes.len(), 14);
        assert_eq!(LayerBlend::parse_str("invalid-blend"), None);
    }

    #[test]
    fn style_parses_and_validates_layer_blend_on_fill_line_and_raster() {
        let style_json = serde_json::json!({
            "version": 8,
            "sources": {
                "vec": { "type": "vector", "tiles": ["http://example.com/{z}/{x}/{y}.pbf"] },
                "ras": { "type": "raster", "tiles": ["http://example.com/{z}/{x}/{y}.png"], "tileSize": 256 }
            },
            "layers": [
                { "id": "f", "type": "fill", "source": "vec", "source-layer": "a", "paint": { "fill-layer-blend": "multiply" } },
                { "id": "l", "type": "line", "source": "vec", "source-layer": "a", "paint": { "line-layer-blend": "color-burn" } },
                { "id": "r", "type": "raster", "source": "ras", "paint": { "raster-layer-blend": "plus-lighter" } }
            ]
        });
        let style = Style::from_json_value(&style_json).expect("valid blend style");
        assert_eq!(style.layers.len(), 3);
        assert_eq!(
            style
                .layers
                .first()
                .map(crate::style::StyleLayer::layer_blend),
            Some(LayerBlend::Multiply)
        );
        assert_eq!(
            style
                .layers
                .get(1)
                .map(crate::style::StyleLayer::layer_blend),
            Some(LayerBlend::ColorBurn)
        );
        assert_eq!(
            style
                .layers
                .get(2)
                .map(crate::style::StyleLayer::layer_blend),
            Some(LayerBlend::PlusLighter)
        );
        for layer in &style.layers {
            assert!(
                layer.unrecognized.paint.is_empty(),
                "unrecognized paint on `{}`: {:?}",
                layer.id,
                layer.unrecognized.paint
            );
        }
        assert_eq!(style.validate(), Ok(()));
    }
}
