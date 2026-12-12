//! Perspective-density zoom offsets, horizon fades and cutoffs.

use crate::sdf::placement::TileProjector;

pub(in super::super) fn perspective_local_zoom_offset(
    clip: cgmath::Vector4<f64>,
    projection: &crate::render::projection::ShaderProjectionData,
) -> f64 {
    let center = f64::from(projection.center_clip_w);
    if clip.w <= 0.0 || center <= 0.0 {
        return 0.0;
    }
    let ratio = (center / clip.w).clamp(1e-4, 4.0);
    if ratio < 1.0 {
        1.5 * ratio.log2()
    } else {
        ratio.log2()
    }
}

pub(in super::super) fn perspective_horizon_fade(
    clip: cgmath::Vector4<f64>,
    projection: &crate::render::projection::ShaderProjectionData,
) -> f32 {
    let center = f64::from(projection.center_clip_w);
    if clip.w <= 0.0 || center <= 0.0 {
        return 0.0;
    }
    let ratio = (center / clip.w).clamp(0.0, 1.0);
    let t = ((ratio - 0.20) / 0.14).clamp(0.0, 1.0);
    (t * t * (3.0 - 2.0 * t)) as f32
}

pub(in super::super) fn local_zoom_visible_from_clip(
    clip: Option<cgmath::Vector4<f64>>,
    view: &crate::render::view_state::ViewState,
    projection: &crate::render::projection::ShaderProjectionData,
    limits: [f64; 2],
    perspective_density: bool,
) -> bool {
    let Some(clip) = clip else {
        return false;
    };
    if clip.w <= 0.0 {
        return false;
    }
    let zoom = view.style_zoom().value()
        + if view.has_external_view() {
            view.symbol_distance_ratio(clip).log2().min(0.0)
        } else if perspective_density {
            perspective_local_zoom_offset(clip, projection)
        } else {
            0.0
        };
    zoom >= limits[0] && zoom < limits[1]
}

pub(in super::super) fn beyond_perspective_cutoff_with_clip(
    layer: &crate::sdf::SymbolLayerData,
    feature: &crate::sdf::Feature,
    ground: f32,
    (view, projection, projector): (
        &crate::render::view_state::ViewState,
        &crate::render::projection::ShaderProjectionData,
        Option<&TileProjector>,
    ),
    uniforms: &crate::sdf::paint::SymbolUniforms,
    anchor_clip: Option<(f64, cgmath::Vector4<f64>)>,
) -> bool {
    let height = f64::from(ground) * f64::from(uniforms.part_metrics(true).ground_align);
    if let Some((h, clip)) = anchor_clip {
        if (h - height).abs() < 1e-6 {
            if crate::render::projection::fixed_symbol_scale(view) {
                return false;
            }
            return clip.w > 0.0 && 0.5 + 0.5 * f64::from(projection.center_clip_w) / clip.w < 0.6;
        }
    }
    crate::sdf::placement::beyond_perspective_cutoff(
        layer,
        feature,
        ground,
        (view, projection, projector),
        uniforms,
    )
}
