//! Elevation-based `fill-extrusion-color` ramp sampling and per-feature opacity helpers.

use std::collections::BTreeSet;

use super::paint::FillExtrusionPaint;
use crate::style::{
    expression::{ColorSpace, EvaluationContext, Expression, Global, Interpolation, Value},
    hillshade::MAX_RAMP_STOPS,
    layer::StyleProperty,
};

impl FillExtrusionPaint {
    /// Whether this extrusion layer encodes per-feature opacity into vertex/feature metadata.
    pub fn has_per_feature_opacity(&self) -> bool {
        self.fill_extrusion_translucent == Some(true)
            || self
                .fill_extrusion_opacity
                .as_ref()
                .is_some_and(|opacity| !opacity.is_feature_constant())
    }

    /// Whether `fill-extrusion-color` reads `["elevation"]` (without an active pattern override).
    pub fn uses_elevation_color(&self) -> bool {
        self.fill_extrusion_pattern.is_none()
            && self
                .fill_extrusion_color
                .as_ref()
                .and_then(StyleProperty::expression)
                .is_some_and(Expression::uses_elevation)
    }

    /// Evaluates `fill-extrusion-color` at `zoom` into at most `MAX_RAMP_STOPS` ascending
    /// `(elevation_meters, premultiplied_rgba)` stops for fragment shader lookup.
    pub fn elevation_ramp_at(&self, zoom: f64) -> Vec<(f32, [f32; 4])> {
        let Some(property) = &self.fill_extrusion_color else {
            return Vec::new();
        };
        let mut ramp = match property {
            StyleProperty::Constant(color) => {
                vec![(
                    0.0,
                    premul_color(&crate::style::expression::Color::from(*color)),
                )]
            }
            StyleProperty::Expression(expr) => match expr.expression() {
                Expression::Interpolate {
                    interpolation: Interpolation::Linear,
                    space: ColorSpace::Rgb,
                    input,
                    stops,
                    ..
                } if matches!(**input, Expression::Global(Global::Elevation))
                    && stops.len() <= MAX_RAMP_STOPS
                    && stops
                        .iter()
                        .all(|(_, out)| out.is_feature_constant() && !out.uses_elevation()) =>
                {
                    collect_linear_stops(stops, zoom)
                }
                Expression::Step { input, stops, .. }
                    if matches!(**input, Expression::Global(Global::Elevation))
                        && stops.len() * 2 <= MAX_RAMP_STOPS
                        && stops.iter().all(|(_, out)| !out.uses_elevation()) =>
                {
                    collect_step_stops(stops, zoom)
                }
                expression => sample_general_elevation_ramp(expression, zoom),
            },
            StyleProperty::Unsupported(_) => Vec::new(),
        };
        ramp.truncate(MAX_RAMP_STOPS);
        ramp
    }
}

fn premul_color(color: &crate::style::expression::Color) -> [f32; 4] {
    let [r, g, b, a] = color.premultiplied();
    [r as f32, g as f32, b as f32, a as f32]
}

fn eval_at(expr: &Expression, zoom: f64, elevation: f64) -> Option<[f32; 4]> {
    let context = EvaluationContext {
        zoom,
        elevation,
        ..EvaluationContext::default()
    };
    match expr.evaluate(&context) {
        Ok(Value::Color(color)) => Some(premul_color(&color)),
        _ => None,
    }
}

fn collect_linear_stops(stops: &[(f64, Expression)], zoom: f64) -> Vec<(f32, [f32; 4])> {
    stops
        .iter()
        .filter_map(|(elevation, out)| {
            eval_at(out, zoom, *elevation).map(|c| (*elevation as f32, c))
        })
        .collect()
}

fn collect_step_stops(stops: &[(f64, Expression)], zoom: f64) -> Vec<(f32, [f32; 4])> {
    let mut ramp = Vec::new();
    for (index, (elevation, out)) in stops.iter().enumerate() {
        let Some(color) = eval_at(out, zoom, elevation.max(-1e9)) else {
            continue;
        };
        if index > 0 {
            if let Some(prev) = ramp.last().map(|(_, color)| *color) {
                ramp.push(((*elevation - 1e-3) as f32, prev));
            }
        }
        ramp.push((elevation.max(-1e9) as f32, color));
    }
    ramp
}

fn collect_breakpoints(expr: &Expression, out: &mut Vec<f64>) {
    match expr {
        Expression::Interpolate { input, stops, .. } if input.uses_elevation() => {
            for (stop, _) in stops {
                if stop.is_finite() {
                    out.push(*stop);
                }
            }
        }
        Expression::Step { input, stops, .. } if input.uses_elevation() => {
            for (stop, _) in stops {
                if stop.is_finite() && *stop > -1e9 {
                    out.push(*stop - 1e-3);
                    out.push(*stop);
                }
            }
        }
        Expression::Compare { left, right, .. } => {
            if left.uses_elevation() {
                if let Some(v) = constant_number(right) {
                    out.push(v - 1e-3);
                    out.push(v);
                }
            } else if right.uses_elevation() {
                if let Some(v) = constant_number(left) {
                    out.push(v - 1e-3);
                    out.push(v);
                }
            }
        }
        _ => {}
    }
    expr.for_each_child(&mut |child| collect_breakpoints(child, out));
}

fn constant_number(expr: &Expression) -> Option<f64> {
    match expr {
        Expression::Literal(Value::Number(n))
        | Expression::Folded {
            value: Value::Number(n),
            ..
        } if n.is_finite() => Some(*n),
        _ => None,
    }
}

fn sample_general_elevation_ramp(expr: &Expression, zoom: f64) -> Vec<(f32, [f32; 4])> {
    let mut keys = Vec::new();
    collect_breakpoints(expr, &mut keys);
    let mut unique: BTreeSet<i64> = BTreeSet::new();
    let quant = |v: f64| (v.clamp(-1e6, 1e6) * 1000.0).round() as i64;
    for &k in &keys {
        unique.insert(quant(k));
    }
    let (min_e, max_e) = match (unique.first().copied(), unique.last().copied()) {
        (Some(lo), Some(hi)) if lo < hi => (lo as f64 / 1000.0, hi as f64 / 1000.0),
        (Some(single), Some(_)) => {
            let v = single as f64 / 1000.0;
            ((v - 50.0).max(0.0), v + 50.0)
        }
        _ => (0.0, 200.0),
    };
    let dense = (MAX_RAMP_STOPS / 2).max(16);
    for i in 0..=dense {
        let e = min_e + (max_e - min_e) * (i as f64 / dense as f64);
        unique.insert(quant(e));
    }
    while unique.len() > MAX_RAMP_STOPS {
        // Drop intermediate dense samples while preferring to keep explicit breakpoints.
        let bp: BTreeSet<i64> = keys.iter().map(|&k| quant(k)).collect();
        let victim = unique.iter().copied().skip(1).find(|k| !bp.contains(k));
        if let Some(v) = victim {
            unique.remove(&v);
        } else {
            break;
        }
    }
    unique
        .into_iter()
        .take(MAX_RAMP_STOPS)
        .filter_map(|q| {
            let e = q as f64 / 1000.0;
            eval_at(expr, zoom, e).map(|color| (e as f32, color))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_paint(json: serde_json::Value) -> FillExtrusionPaint {
        serde_json::from_value(json).expect("valid fill-extrusion paint")
    }

    #[test]
    fn detects_per_feature_opacity_and_elevation_color() {
        let plain = parse_paint(serde_json::json!({
            "fill-extrusion-color": "rgb(255, 0, 0)",
            "fill-extrusion-opacity": 0.5
        }));
        assert!(!plain.has_per_feature_opacity());
        assert!(!plain.uses_elevation_color());

        let data_opacity = parse_paint(serde_json::json!({
            "fill-extrusion-opacity": ["case", ["==", ["id"], 1], 0.0, 1.0]
        }));
        assert!(data_opacity.has_per_feature_opacity());

        let elevation = parse_paint(serde_json::json!({
            "fill-extrusion-color": [
                "interpolate",
                ["linear"],
                ["elevation"],
                0.0,
                "rgba(0, 0, 255, 0.5)",
                100.0,
                "rgb(255, 0, 0)"
            ]
        }));
        assert!(elevation.uses_elevation_color());

        let patterned = parse_paint(serde_json::json!({
            "fill-extrusion-color": [
                "interpolate",
                ["linear"],
                ["elevation"],
                0.0,
                "rgb(0, 0, 255)",
                100.0,
                "rgb(255, 0, 0)"
            ],
            "fill-extrusion-pattern": "sprite-a"
        }));
        assert!(!patterned.uses_elevation_color());
    }

    #[test]
    fn builds_linear_step_and_general_elevation_ramps() {
        let linear = parse_paint(serde_json::json!({
            "fill-extrusion-color": [
                "interpolate",
                ["linear"],
                ["elevation"],
                0.0,
                "rgba(0, 0, 200, 0.5)",
                100.0,
                "rgb(255, 0, 0)"
            ]
        }));
        let ramp = linear.elevation_ramp_at(14.0);
        assert_eq!(ramp.len(), 2);
        assert_eq!(ramp.first().map(|(e, _)| *e), Some(0.0));
        let lo = ramp.first().map(|(_, c)| *c).unwrap_or_default();
        assert!((lo[2] - (200.0 / 255.0 * 0.5)).abs() < 0.02);
        assert!((lo[3] - 0.5).abs() < 0.02);

        let stepped = parse_paint(serde_json::json!({
            "fill-extrusion-color": [
                "step",
                ["elevation"],
                "rgb(0, 0, 255)",
                50.0,
                "rgb(255, 0, 0)"
            ]
        }));
        let step_ramp = stepped.elevation_ramp_at(14.0);
        assert_eq!(step_ramp.len(), 3);

        let general = parse_paint(serde_json::json!({
            "fill-extrusion-color": [
                "case",
                [">=", ["elevation"], 25.0],
                "rgb(255, 0, 0)",
                "rgb(0, 255, 0)"
            ]
        }));
        let gen_ramp = general.elevation_ramp_at(14.0);
        assert!(!gen_ramp.is_empty());
        assert!(gen_ramp.len() <= MAX_RAMP_STOPS);
    }
}
