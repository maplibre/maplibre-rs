//! Which of a label's variable anchors it is placed with.

mod order;
mod perspective;

pub(super) use order::ordered_features;
pub(super) use perspective::{
    beyond_perspective_cutoff_with_clip, local_zoom_visible_from_clip, perspective_horizon_fade,
};

use super::{super::policy::rules, LayerFrame};
use crate::{
    sdf::{collision_grid::CollisionGrid, placement::TileProjector},
    style::StyleLayerId,
};

impl LayerFrame<'_> {
    pub(super) fn first_fitting_anchor(
        &self,
        (layer, feature, ground, previous): (
            &crate::sdf::SymbolLayerData,
            &crate::sdf::Feature,
            f32,
            Option<usize>,
        ),
        (rectangles, glyph_boxes): ([Option<[f64; 4]>; 2], &[[f64; 4]]),
        (rules, grid, viewport): (&rules::PlacementRules, &CollisionGrid, [f64; 2]),
        (perspective, rotation): (f64, f64),
    ) -> ([Option<[f64; 4]>; 2], [f32; 2], usize) {
        let (Some(text), true) = (rectangles[0], feature.anchor_shifts.len() > 1) else {
            return (rectangles, [0.0; 2], 0);
        };
        // An icon stretched around the text follows it to the anchor it took.
        let fitted = self.has_icon_text_fit
            && self
                .paint
                .text(
                    "icon-text-fit",
                    &feature.data.properties,
                    self.view_state.style_zoom().value(),
                )
                .is_some_and(|fit| fit != "none");
        let text_metrics = self.uniforms.part_metrics(true);
        let scale = f64::from(text_metrics.size) / 24.0 * perspective;
        let on_map = text_metrics.map_aligned;
        let moved = |shift: &[f32; 2]| {
            if on_map {
                // A label on the map moves in the map's plane, so the shift is projected too.
                if let Some([Some(shifted), _]) = crate::sdf::placement::screen_boxes_shifted(
                    layer,
                    feature,
                    ground,
                    (self.view_state, self.projection, self.projector),
                    &self.uniforms,
                    *shift,
                ) {
                    let (dx, dy) = (shifted[0] - text[0], shifted[1] - text[1]);
                    return [
                        Some(shifted),
                        rectangles[1].map(|icon| {
                            if fitted {
                                [icon[0] + dx, icon[1] + dy, icon[2] + dx, icon[3] + dy]
                            } else {
                                icon
                            }
                        }),
                    ];
                }
            }
            let [x, y] = shift.map(|pixels| f64::from(pixels) * scale);
            let (sin, cos) = rotation.sin_cos();
            let (dx, dy) = (x * cos - y * sin, x * sin + y * cos);
            [
                Some([text[0] + dx, text[1] + dy, text[2] + dx, text[3] + dy]),
                rectangles[1].map(|icon| {
                    if fitted {
                        [icon[0] + dx, icon[1] + dy, icon[2] + dx, icon[3] + dy]
                    } else {
                        icon
                    }
                }),
            ]
        };
        let avoid_edges = self.paint.avoid_edges();
        let shift_stays_in_tile = |shift: &[f32; 2]| {
            !avoid_edges
                || super::avoid_edges::stays_within_tile(
                    layer,
                    feature,
                    &None,
                    self.view_state,
                    &self.uniforms,
                    *shift,
                )
        };
        let fits_without_overlap = |shift: &[f32; 2]| {
            shift_stays_in_tile(shift)
                && rules.visible_without_text_overlap(moved(shift), glyph_boxes, grid, viewport)[0]
        };
        // The anchor the label had is kept while it still fits, as GL JS keeps it, so a label
        // does not jump to an earlier anchor the moment that one frees up. Then every anchor is
        // tried without overlap before the first one takes the overlap the style allows.
        let index = previous
            .filter(|&index| {
                feature
                    .anchor_shifts
                    .get(index)
                    .is_some_and(fits_without_overlap)
            })
            .or_else(|| feature.anchor_shifts.iter().position(fits_without_overlap))
            .or_else(|| {
                feature.anchor_shifts.iter().position(|shift| {
                    shift_stays_in_tile(shift)
                        && rules.visible(moved(shift), glyph_boxes, grid, viewport)[0]
                })
            })
            .unwrap_or(0);
        let shift = feature
            .anchor_shifts
            .get(index)
            .copied()
            .unwrap_or([0.0, 0.0]);
        (moved(&shift), shift, index)
    }
}

/// Whether an entire symbol tile lies behind the globe horizon clipping plane.
pub(super) fn tile_culled_on_globe(
    coords: crate::coords::WorldTileCoords,
    projection: &crate::render::projection::ShaderProjectionData,
) -> bool {
    use cgmath::InnerSpace;

    if u8::from(coords.z) < 2 {
        return false;
    }
    let Some(tile) = crate::sdf::placement::canonical_tile(coords) else {
        return true;
    };
    let z = u8::from(tile.z);
    let center = crate::projection::globe::project_tile_coordinates_to_unit_sphere(
        tile.x, tile.y, z, 2048.0, 2048.0,
    );
    const SAMPLES: [[f64; 2]; 8] = [
        [-512.0, -512.0],
        [2048.0, -512.0],
        [4608.0, -512.0],
        [4608.0, 2048.0],
        [4608.0, 4608.0],
        [2048.0, 4608.0],
        [-512.0, 4608.0],
        [-512.0, 2048.0],
    ];
    let min_cos = SAMPLES
        .iter()
        .map(|&[x, y]| {
            crate::projection::globe::project_tile_coordinates_to_unit_sphere(
                tile.x, tile.y, z, x, y,
            )
            .dot(center)
        })
        .fold(1.0_f64, f64::min)
        .clamp(-1.0, 1.0);
    let Some(plane) = cgmath::Vector4::<f32>::from(projection.clipping_plane).cast::<f64>() else {
        return false;
    };
    let n = plane.truncate();
    let n_mag = n.magnitude();
    if n_mag <= f64::EPSILON {
        return false;
    }
    let cos_phi = (n.dot(center) / n_mag).clamp(-1.0, 1.0);
    // Exact upper bound of `n.dot(p)` for any `p` inside the spherical cap `p.dot(center) >= min_cos`,
    // slightly widened (`sin_theta` by 1.02) to cover spherical-rectangle sagitta.
    let max_dot_unit = if cos_phi >= min_cos {
        1.0
    } else {
        let sin_phi = (1.0 - cos_phi * cos_phi).max(0.0).sqrt();
        let sin_theta = ((1.0 - min_cos * min_cos).max(0.0).sqrt() * 1.02).min(1.0);
        (cos_phi * min_cos + sin_phi * sin_theta).min(1.0)
    };
    let upper = n_mag * max_dot_unit + plane.w;
    let clipping_transition = ((f64::from(projection.transition) - 0.2) / 0.8).clamp(0.0, 1.0);
    let distance = 1.0 * (1.0 - clipping_transition) + upper * clipping_transition;
    distance < 0.0
}

/// Whether an entire flat-Mercator or pure-globe symbol tile lies behind the camera/horizon,
/// beyond GL JS's `perspectiveRatioCutoff` (`0.6`), or strictly outside the screen guard band
/// while holding no active/fading state in `history`.
pub(super) fn tile_culled_on_flat_mercator(
    layer: &crate::sdf::SymbolLayerData,
    layer_id: StyleLayerId,
    (view_state, projection, projector): (
        &crate::render::view_state::ViewState,
        &crate::render::projection::ShaderProjectionData,
        Option<&TileProjector>,
    ),
    uniforms: &crate::sdf::paint::SymbolUniforms,
    (has_terrain_or_height, has_data_driven_icon_alignment): (bool, bool),
    history: &super::super::temporal::PlacementHistory,
) -> bool {
    if layer.features.is_empty() {
        return true;
    }
    if has_terrain_or_height {
        return false;
    }
    if projection.transition > 0.0 {
        return projection.transition >= 0.98
            && tile_culled_on_globe(layer.coords, projection)
            && !history.tile_has_active_state(layer_id, layer.coords);
    }
    let Some(mvp) = projector.and_then(|p| p.flat_mvp) else {
        return !history.tile_has_active_state(layer_id, layer.coords);
    };
    const MIN_EXTENT: f64 = -512.0;
    const MAX_EXTENT: f64 = 4608.0;
    let corners = [
        mvp * cgmath::Vector4::new(MIN_EXTENT, MIN_EXTENT, 0.0, 1.0),
        mvp * cgmath::Vector4::new(MAX_EXTENT, MIN_EXTENT, 0.0, 1.0),
        mvp * cgmath::Vector4::new(MIN_EXTENT, MAX_EXTENT, 0.0, 1.0),
        mvp * cgmath::Vector4::new(MAX_EXTENT, MAX_EXTENT, 0.0, 1.0),
    ];
    let max_w = corners
        .iter()
        .fold(f64::NEG_INFINITY, |acc, c| acc.max(c.w));
    let min_w = corners.iter().fold(f64::INFINITY, |acc, c| acc.min(c.w));
    let behind_camera = max_w <= 0.0;
    let beyond_horizon = !crate::render::projection::fixed_symbol_scale(view_state)
        && min_w > 0.0
        && min_w > 5.001 * f64::from(projection.center_clip_w);
    let map_aligned = uniforms.is_any_map_aligned() || has_data_driven_icon_alignment;
    let offscreen = if !behind_camera && !beyond_horizon && !map_aligned && min_w > 0.0 {
        let w = view_state.width();
        let h = view_state.height();
        let mut sx_min = f64::INFINITY;
        let mut sx_max = f64::NEG_INFINITY;
        let mut sy_min = f64::INFINITY;
        let mut sy_max = f64::NEG_INFINITY;
        for c in &corners {
            let sx = (c.x / c.w + 1.0) * 0.5 * w;
            let sy = (1.0 - c.y / c.w) * 0.5 * h;
            sx_min = sx_min.min(sx);
            sx_max = sx_max.max(sx);
            sy_min = sy_min.min(sy);
            sy_max = sy_max.max(sy);
        }
        sx_max < -550.0 || sx_min > w + 550.0 || sy_max < -550.0 || sy_min > h + 550.0
    } else {
        false
    };
    (behind_camera || beyond_horizon || offscreen)
        && !history.tile_has_active_state(layer_id, layer.coords)
}

/// Text, icon and per-glyph screen rectangles for `feature`.
pub(super) fn label_boxes(
    (layer, feature, ground): (&crate::sdf::SymbolLayerData, &crate::sdf::Feature, f32),
    (line, upright): (&Option<crate::sdf::placement::LinePoses>, bool),
    (view_state, projection, projector, uniforms): (
        &crate::render::view_state::ViewState,
        &crate::render::projection::ShaderProjectionData,
        Option<&TileProjector>,
        &crate::sdf::paint::SymbolUniforms,
    ),
    anchor_clip: Option<(f64, cgmath::Vector4<f64>)>,
) -> ([Option<[f64; 4]>; 2], Vec<[f64; 4]>) {
    let mut rectangles = crate::sdf::placement::screen_boxes(
        layer,
        feature,
        ground,
        (view_state, projection, projector),
        uniforms,
        anchor_clip,
    )
    .unwrap_or([None, None]);
    let Some(crate::sdf::placement::LinePoses::Poses(poses)) = line else {
        return (rectangles, Vec::new());
    };
    let image_sizes = feature
        .line
        .as_ref()
        .map_or(&[][..], |line| &line.image_sizes[..]);
    let glyphs = crate::sdf::placement::line_glyph_boxes(
        layer,
        (poses, image_sizes, upright),
        ground,
        (view_state, projection, projector),
        uniforms,
    );
    if rectangles[0].is_some() {
        rectangles[0] = glyphs.iter().copied().reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        });
    }
    (rectangles, glyphs)
}

#[cfg(test)]
mod tests;
