//! Property classification and evaluation helpers for [`super::PaintTransitionState`].

use crate::style::{
    layer::{LayerPaint, StyleLayer},
    property::{CompiledProperty, StyleProperty, TransitionSpec},
    Style,
};

/// Render subsystem affected by a tracked paint property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintDomain {
    /// Fill, line, circle, or fill-extrusion layer transitions.
    Vector,
    /// Text or icon opacity transitions on symbol layers.
    Symbol,
    /// Solid or patterned background layer opacity transitions.
    Background,
}

/// Paint properties tracked by [`super::PaintTransitionState`] across zoom steps and style edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackedPaintProp {
    /// `fill-extrusion-opacity`
    FillExtrusionOpacity,
    /// `fill-extrusion-height`
    FillExtrusionHeight,
    /// `fill-extrusion-base`
    FillExtrusionBase,
    /// `text-opacity`
    TextOpacity,
    /// `icon-opacity`
    IconOpacity,
    /// `fill-opacity`
    FillOpacity,
    /// `line-opacity`
    LineOpacity,
    /// `circle-opacity`
    CircleOpacity,
    /// `background-opacity`
    BackgroundOpacity,
}

impl TrackedPaintProp {
    pub(super) const ALL: [Self; 9] = [
        Self::FillExtrusionOpacity,
        Self::FillExtrusionHeight,
        Self::FillExtrusionBase,
        Self::TextOpacity,
        Self::IconOpacity,
        Self::FillOpacity,
        Self::LineOpacity,
        Self::CircleOpacity,
        Self::BackgroundOpacity,
    ];

    /// Style specification name used to look up `<prop>-transition`.
    pub const fn spec_name(self) -> &'static str {
        match self {
            Self::FillExtrusionOpacity => "fill-extrusion-opacity",
            Self::FillExtrusionHeight => "fill-extrusion-height",
            Self::FillExtrusionBase => "fill-extrusion-base",
            Self::TextOpacity => "text-opacity",
            Self::IconOpacity => "icon-opacity",
            Self::FillOpacity => "fill-opacity",
            Self::LineOpacity => "line-opacity",
            Self::CircleOpacity => "circle-opacity",
            Self::BackgroundOpacity => "background-opacity",
        }
    }

    /// Subsystem owning this paint property.
    pub const fn domain(self) -> PaintDomain {
        match self {
            Self::TextOpacity | Self::IconOpacity => PaintDomain::Symbol,
            Self::BackgroundOpacity => PaintDomain::Background,
            Self::FillExtrusionOpacity
            | Self::FillExtrusionHeight
            | Self::FillExtrusionBase
            | Self::FillOpacity
            | Self::LineOpacity
            | Self::CircleOpacity => PaintDomain::Vector,
        }
    }
}

pub(super) fn resolve_spec(
    style: &Style,
    layer: &StyleLayer,
    prop: TrackedPaintProp,
) -> TransitionSpec {
    layer
        .transitions
        .get(prop.spec_name())
        .copied()
        .or(style.transition)
        .unwrap_or_default()
}

fn eval_scalar(
    prop: Option<&StyleProperty<f32>>,
    zoom: f64,
    default: f32,
    clamp01: bool,
) -> Option<(f32, bool)> {
    let Some(prop) = prop else {
        return Some((default, false));
    };
    if !prop.is_feature_constant() {
        return None;
    }
    let val = prop.evaluate_at_zoom(zoom).unwrap_or(default);
    if !val.is_finite() {
        return None;
    }
    let out = if clamp01 { val.clamp(0.0, 1.0) } else { val };
    Some((
        out,
        prop.expression()
            .is_some_and(crate::style::expression::Expression::is_continuous_zoom_interpolate),
    ))
}

fn eval_symbol(
    paint: &crate::style::symbol::SymbolPaint,
    name: &str,
    zoom: f64,
) -> Option<(f32, bool)> {
    let Some(compiled) = paint.compiled_property::<f32>(name) else {
        return Some((1.0, false));
    };
    match compiled {
        CompiledProperty::Constant(v) => v.is_finite().then_some((v.clamp(0.0, 1.0), false)),
        CompiledProperty::CameraFunction(curve) => {
            let val = curve.evaluate(zoom).unwrap_or(1.0);
            if !val.is_finite() {
                return None;
            }
            let cont = curve.expression().is_continuous_zoom_interpolate();
            Some((val.clamp(0.0, 1.0), cont))
        }
        CompiledProperty::DataDriven(_) | CompiledProperty::Composite(_) => None,
    }
}

pub(super) fn eval_prop_info(
    layer: &StyleLayer,
    prop: TrackedPaintProp,
    zoom: f64,
) -> Option<(f32, bool)> {
    let Some(paint) = layer.paint.as_ref() else {
        return match (layer.type_.as_str(), prop) {
            ("fill-extrusion", TrackedPaintProp::FillExtrusionOpacity)
            | ("fill", TrackedPaintProp::FillOpacity)
            | ("line", TrackedPaintProp::LineOpacity)
            | ("circle", TrackedPaintProp::CircleOpacity)
            | ("background", TrackedPaintProp::BackgroundOpacity)
            | ("symbol", TrackedPaintProp::TextOpacity | TrackedPaintProp::IconOpacity) => {
                Some((1.0, false))
            }
            (
                "fill-extrusion",
                TrackedPaintProp::FillExtrusionHeight | TrackedPaintProp::FillExtrusionBase,
            ) => Some((0.0, false)),
            _ => None,
        };
    };
    match (paint, prop) {
        (LayerPaint::FillExtrusion(p), TrackedPaintProp::FillExtrusionOpacity) => {
            eval_scalar(p.fill_extrusion_opacity.as_ref(), zoom, 1.0, true)
        }
        (LayerPaint::FillExtrusion(p), TrackedPaintProp::FillExtrusionHeight) => {
            eval_scalar(p.fill_extrusion_height.as_ref(), zoom, 0.0, false)
        }
        (LayerPaint::FillExtrusion(p), TrackedPaintProp::FillExtrusionBase) => {
            eval_scalar(p.fill_extrusion_base.as_ref(), zoom, 0.0, false)
        }
        (LayerPaint::Fill(p), TrackedPaintProp::FillOpacity) => {
            eval_scalar(p.fill_opacity.as_ref(), zoom, 1.0, true)
        }
        (LayerPaint::Line(p), TrackedPaintProp::LineOpacity) => {
            eval_scalar(p.line_opacity.as_ref(), zoom, 1.0, true)
        }
        (LayerPaint::Circle(p), TrackedPaintProp::CircleOpacity) => {
            eval_scalar(p.circle_opacity.as_ref(), zoom, 1.0, true)
        }
        (LayerPaint::Background(p), TrackedPaintProp::BackgroundOpacity) => {
            eval_scalar(p.background_opacity.as_ref(), zoom, 1.0, true)
        }
        (LayerPaint::Symbol(p), TrackedPaintProp::TextOpacity) => {
            eval_symbol(p, "text-opacity", zoom)
        }
        (LayerPaint::Symbol(p), TrackedPaintProp::IconOpacity) => {
            eval_symbol(p, "icon-opacity", zoom)
        }
        _ => None,
    }
}

/// Evaluates the uniform RGBA color for `layer` at `zoom`, applying active [`super::PaintTransitionState`]
/// opacity overrides when present.
pub(crate) fn uniform_color_with_transitions(
    layer: &StyleLayer,
    zoom: f64,
    transitions: Option<&super::PaintTransitionState>,
) -> Option<[f32; 4]> {
    let prop = match layer.paint.as_ref() {
        Some(LayerPaint::Fill(_)) => TrackedPaintProp::FillOpacity,
        Some(LayerPaint::Line(_)) => TrackedPaintProp::LineOpacity,
        Some(LayerPaint::FillExtrusion(_)) => TrackedPaintProp::FillExtrusionOpacity,
        Some(LayerPaint::Circle(_)) => TrackedPaintProp::CircleOpacity,
        _ => return crate::style::layer::uniform_paint::uniform_color(layer, zoom),
    };
    let override_opacity = transitions.and_then(|t| t.get(layer.layer_id(), prop));
    crate::style::layer::uniform_paint::uniform_color_with_opacity(layer, zoom, override_opacity)
}
