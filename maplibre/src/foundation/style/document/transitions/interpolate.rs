//! Paint JSON interpolation and MapLibre Style Spec default fallback values for transitions.

use serde_json::Value;

use crate::style::{expression::Color, layer::StyleLayer};

/// Whether `property` supports smooth paint interpolation per the MapLibre Style Spec.
pub fn is_transitionable_property(property: &str) -> bool {
    !property.ends_with("-transition")
        && !property.ends_with("-fade-duration")
        && !property.ends_with("-pattern")
        && !property.ends_with("-anchor")
        && !property.ends_with("-alignment")
        && !property.ends_with("-resampling")
        && !property.ends_with("-datum")
        && !matches!(
            property,
            "fill-antialias"
                | "fill-extrusion-vertical-gradient"
                | "fill-extrusion-translucent"
                | "fill-extrusion-part"
                | "line-dasharray"
                | "line-gradient"
                | "color-relief-color"
                | "circle-pitch-scale"
        )
}

fn parse_constant_color(value: &Value) -> Option<Color> {
    if let Some(text) = value.as_str() {
        return Color::parse(text);
    }
    let items = value.as_array()?;
    let op = items.first()?.as_str()?;
    match (op, items.len()) {
        ("rgb", 4) => {
            let r = items.get(1)?.as_f64()?;
            let g = items.get(2)?.as_f64()?;
            let b = items.get(3)?.as_f64()?;
            Some(Color::new(
                (r / 255.0).clamp(0.0, 1.0),
                (g / 255.0).clamp(0.0, 1.0),
                (b / 255.0).clamp(0.0, 1.0),
                1.0,
            ))
        }
        ("rgba", 5) => {
            let r = items.get(1)?.as_f64()?;
            let g = items.get(2)?.as_f64()?;
            let b = items.get(3)?.as_f64()?;
            let a = items.get(4)?.as_f64()?;
            Some(Color::new(
                (r / 255.0).clamp(0.0, 1.0),
                (g / 255.0).clamp(0.0, 1.0),
                (b / 255.0).clamp(0.0, 1.0),
                a.clamp(0.0, 1.0),
            ))
        }
        _ => None,
    }
}

fn interpolate_color(from: Color, to: Color, progress: f64) -> String {
    let [fr, fg, fb, fa] = from.premultiplied();
    let [tr, tg, tb, ta] = to.premultiplied();
    let lerp = |a: f64, b: f64| a + (b - a) * progress;
    let (red, green, blue, alpha) = (
        lerp(fr, tr),
        lerp(fg, tg),
        lerp(fb, tb),
        lerp(fa, ta).clamp(0.0, 1.0),
    );
    let straight = |channel: f64| {
        if alpha > 0.0 {
            (channel / alpha).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    Color::new(straight(red), straight(green), straight(blue), alpha).css()
}

enum PaintSlice<'a> {
    Scalar(&'a Value, usize),
    Array(&'a [Value]),
}

impl<'a> PaintSlice<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Scalar(_, len) => *len,
            Self::Array(items) => items.len(),
        }
    }

    fn get(&self, index: usize) -> Option<&'a Value> {
        match self {
            Self::Scalar(value, _) => Some(value),
            Self::Array(items) => items.get(index),
        }
    }
}

fn resolve_paint_slices<'a>(
    from: &'a Value,
    to: &'a Value,
    from_is_scalar: bool,
    to_is_scalar: bool,
) -> Option<(PaintSlice<'a>, PaintSlice<'a>)> {
    match (from_is_scalar, to_is_scalar) {
        (true, false) => {
            let b = to.as_array().filter(|arr| !arr.is_empty())?;
            Some((PaintSlice::Scalar(from, b.len()), PaintSlice::Array(b)))
        }
        (false, true) => {
            let a = from.as_array().filter(|arr| !arr.is_empty())?;
            Some((PaintSlice::Array(a), PaintSlice::Scalar(to, a.len())))
        }
        (false, false) => {
            let a = from.as_array().filter(|arr| !arr.is_empty())?;
            let b = to.as_array().filter(|arr| arr.len() == a.len())?;
            Some((PaintSlice::Array(a), PaintSlice::Array(b)))
        }
        (true, true) => None,
    }
}

/// Interpolates two constant paint JSON values (`f64`/`f32` numbers, premultiplied-alpha colors,
/// `[f32; 2]` translations/offsets, fixed-length numeric or color arrays, and scalar-to-array
/// promotions) at `progress` in `[0.0, 1.0]`. Returns `None` for expressions, nulls, booleans,
/// and mismatched types.
pub fn interpolate_paint_value(from: &Value, to: &Value, progress: f64) -> Option<Value> {
    let t = progress.clamp(0.0, 1.0);
    if let (Some(a), Some(b)) = (from.as_f64(), to.as_f64()) {
        return Some(Value::from(a + (b - a) * t));
    }
    let from_color = parse_constant_color(from);
    let to_color = parse_constant_color(to);
    if let (Some(a), Some(b)) = (from_color, to_color) {
        return Some(Value::from(interpolate_color(a, b, t)));
    }
    let (left, right) = resolve_paint_slices(
        from,
        to,
        from.as_f64().is_some() || from_color.is_some(),
        to.as_f64().is_some() || to_color.is_some(),
    )?;
    if let Some(values) = (0..left.len())
        .map(|i| {
            Some(Value::from(
                left.get(i)?.as_f64()? + (right.get(i)?.as_f64()? - left.get(i)?.as_f64()?) * t,
            ))
        })
        .collect::<Option<Vec<Value>>>()
    {
        return Some(Value::Array(values));
    }
    (0..left.len())
        .map(|i| {
            Some(Value::from(interpolate_color(
                parse_constant_color(left.get(i)?)?,
                parse_constant_color(right.get(i)?)?,
                t,
            )))
        })
        .collect::<Option<Vec<Value>>>()
        .map(Value::Array)
}

/// Default MapLibre Style Spec JSON value for an unset paint property when starting a transition.
pub(crate) fn default_paint_json(layer: &StyleLayer, property: &str) -> Option<Value> {
    match property {
        "background-color"
        | "fill-color"
        | "line-color"
        | "circle-color"
        | "circle-stroke-color"
        | "fill-extrusion-color"
        | "icon-color"
        | "text-color"
        | "icon-halo-color"
        | "text-halo-color"
        | "hillshade-shadow-color"
        | "hillshade-accent-color" => Some(Value::from("#000000")),
        "hillshade-highlight-color" => Some(Value::from("#ffffff")),
        "fill-outline-color" => layer
            .property_maps()
            .ok()
            .and_then(|maps| maps.paint.get("fill-color").cloned())
            .or_else(|| Some(Value::from("#000000"))),
        "background-opacity"
        | "fill-opacity"
        | "line-opacity"
        | "circle-opacity"
        | "circle-stroke-opacity"
        | "fill-extrusion-opacity"
        | "raster-opacity"
        | "color-relief-opacity"
        | "icon-opacity"
        | "text-opacity"
        | "raster-brightness-max"
        | "heatmap-intensity"
        | "heatmap-opacity" => Some(Value::from(1.0)),
        "line-width" => Some(Value::from(1.0)),
        "circle-radius" => Some(Value::from(5.0)),
        "heatmap-radius" => Some(Value::from(30.0)),
        "hillshade-exaggeration" => Some(Value::from(0.5)),
        "hillshade-illumination-direction" => Some(Value::from(335.0)),
        "hillshade-illumination-altitude" => Some(Value::from(45.0)),
        "fill-translate"
        | "line-translate"
        | "circle-translate"
        | "fill-extrusion-translate"
        | "icon-translate"
        | "text-translate" => Some(serde_json::json!([0.0, 0.0])),
        "fill-extrusion-ambient-occlusion-radius"
        | "fill-extrusion-ambient-occlusion-wall-radius" => Some(Value::from(3.0)),
        "circle-blur"
        | "circle-stroke-width"
        | "line-blur"
        | "line-offset"
        | "line-gap-width"
        | "fill-extrusion-height"
        | "fill-extrusion-base"
        | "fill-extrusion-rounded-corner-distance"
        | "fill-extrusion-ambient-occlusion-intensity"
        | "icon-halo-width"
        | "icon-halo-blur"
        | "text-halo-width"
        | "text-halo-blur"
        | "raster-brightness-min"
        | "raster-contrast"
        | "raster-saturation"
        | "raster-hue-rotate" => Some(Value::from(0.0)),
        _ => None,
    }
}
