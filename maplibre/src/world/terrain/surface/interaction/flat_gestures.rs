//! Pointer-anchored movement on the Mercator ground plane.

use super::*;
use crate::render::camera::InvertedViewProjection;

/// Maximum ground pixels per screen pixel along the camera's forward axis for flat-map panning.
const MAX_PAN_VERTICAL_GAIN: f64 = 3.0;
/// Maximum ground pixels per screen pixel across the horizon for flat-map panning.
const MAX_PAN_HORIZONTAL_GAIN: f64 = 2.0;

/// Moves the center so the world position `target` (pixels at the current zoom) at `elevation`
/// metres sits under `pixel`, as GL JS `setLocationAtPoint` does on the flat map.
pub fn set_location_at_pixel(
    view_state: &mut ViewState,
    target: Vector2<f64>,
    elevation: f64,
    pixel: Point2<f64>,
) {
    let Ok(inverted) = view_state.inverted_view_projection() else {
        return;
    };
    let Some(under_pixel) =
        view_state.window_to_world_at_elevation(&pixel.to_vec(), &inverted, elevation)
    else {
        return;
    };
    view_state.camera_mut().move_relative(target - under_pixel);
}

/// Zooms the flat map around a gesture anchor, keeping its ground point under its pixel.
pub fn zoom_mercator_around(view_state: &mut ViewState, anchor: GestureAnchor, next_zoom: Zoom) {
    let plane = anchor
        .elevation
        .unwrap_or_else(|| view_state.center_elevation());
    let Ok(inverted) = view_state.inverted_view_projection() else {
        return;
    };
    let scale = view_state.zoom().scale_delta(&next_zoom);
    let before = view_state.window_to_world_at_elevation(&anchor.pixel.to_vec(), &inverted, plane);
    view_state.zoom_to(next_zoom);
    if let Some(before) = before {
        set_location_at_pixel(view_state, before * scale, plane, anchor.pixel);
    }
}

fn world_on_plane_in_front(
    view_state: &ViewState,
    window: &Vector2<f64>,
    inverted: &InvertedViewProjection,
    elevation: f64,
) -> Option<Vector2<f64>> {
    let near = view_state.window_to_world_at_depth(window, 0.0, inverted);
    let far = view_state.window_to_world_at_depth(window, 1.0, inverted);
    let dz = far.z - near.z;
    if dz.abs() <= f64::EPSILON {
        return None;
    }
    let t = (elevation - near.z) / dz;
    if t < 0.0 {
        return None;
    }
    let hit = near + t * (far - near);
    (hit.x.is_finite() && hit.y.is_finite()).then_some(Vector2::new(hit.x, hit.y))
}

fn bounded_flat_ground_delta(
    (u1, v1): (f64, f64),
    (u2, v2): (f64, f64),
    (d, h0, pitch): (f64, f64, f64),
) -> (f64, f64) {
    let (sin_p, cos_p) = pitch.sin_cos();
    if sin_p.abs() < 1e-9 {
        let scale = h0 / cos_p;
        return ((u2 - u1) * scale, (v2 - v1) * scale);
    }
    let q = |v: f64| cos_p - (v / d) * sin_p;
    let (q1, q2) = (q(v1), q(v2));
    let q_y_min = (h0 / MAX_PAN_VERTICAL_GAIN).sqrt();
    let q_x_min = h0 / MAX_PAN_HORIZONTAL_GAIN;

    let v_y0 = d * (cos_p - q_y_min) / sin_p;
    let y_at = |v: f64, qv: f64| {
        if qv >= q_y_min {
            h0 * d / (sin_p * qv)
        } else {
            h0 * d / (sin_p * q_y_min) + MAX_PAN_VERTICAL_GAIN * (v - v_y0)
        }
    };
    let dy = y_at(v2, q2) - y_at(v1, q1);

    let gx = |qv: f64| h0 / qv.max(q_x_min);
    let dx_horiz = 0.5 * (gx(q1) + gx(q2)) * (u2 - u1);

    let conv_at = |qv: f64| {
        if qv >= q_y_min {
            h0 / qv
        } else if qv > 0.0 {
            h0 / q_y_min + 0.5 * MAX_PAN_VERTICAL_GAIN * (q_y_min * q_y_min - qv * qv) / q_y_min
        } else {
            1.5 * h0 / q_y_min
        }
    };
    let dx_conv = 0.5 * (u1 + u2) * (conv_at(q2) - conv_at(q1));
    (dx_horiz + dx_conv, dy)
}

/// Pans the flat map so the point on the plane `elevation` metres up that was under
/// `cursor - delta` moves under `cursor`, smoothly capping gain near and across the horizon.
pub fn pan_mercator_by_pixels(
    view_state: &mut ViewState,
    cursor: Point2<f64>,
    delta: Vector2<f64>,
    elevation: f64,
) {
    let previous = cursor.to_vec() - delta;
    let current = cursor.to_vec();
    if !previous.x.is_finite()
        || !previous.y.is_finite()
        || !current.x.is_finite()
        || !current.y.is_finite()
    {
        return;
    }
    let Ok(inverted) = view_state.inverted_view_projection() else {
        return;
    };
    let tan_half_fov = (view_state.field_of_view().0 * 0.5).tan();
    if view_state.height() <= 0.0
        || tan_half_fov <= 1e-9
        || view_state.has_external_view()
        || view_state.camera().get_yaw().0.abs() > 1e-9
    {
        if let (Some(prev), Some(curr)) = (
            world_on_plane_in_front(view_state, &previous, &inverted, elevation),
            world_on_plane_in_front(view_state, &current, &inverted, elevation),
        ) {
            view_state.camera_mut().move_relative(prev - curr);
        }
        return;
    }

    let d = 0.5 * view_state.height() / tan_half_fov;
    let eye_height_px = (view_state.eye_position().z - elevation) * view_state.pixels_per_meter();
    let h0 = eye_height_px / d;
    if !h0.is_finite() || h0 <= 0.0 {
        return;
    }

    let center = center_pixel(view_state);
    let (sin_r, cos_r) = view_state.camera().get_roll().0.sin_cos();
    let unrolled = |p: Vector2<f64>| {
        let sx = p.x - center.x;
        let sy = center.y - p.y;
        (sx * cos_r + sy * sin_r, -sx * sin_r + sy * cos_r)
    };
    let p1 = unrolled(previous);
    let p2 = unrolled(current);
    let pitch = view_state.camera().get_pitch().0;
    let (sin_p, cos_p) = pitch.sin_cos();
    let q_exact_min = (h0 / MAX_PAN_VERTICAL_GAIN)
        .sqrt()
        .max(h0 / MAX_PAN_HORIZONTAL_GAIN);
    let q = |v: f64| cos_p - (v / d) * sin_p;

    if (sin_p.abs() < 1e-9 || (q(p1.1) >= q_exact_min && q(p2.1) >= q_exact_min))
        && let (Some(prev), Some(curr)) = (
            world_on_plane_in_front(view_state, &previous, &inverted, elevation),
            world_on_plane_in_front(view_state, &current, &inverted, elevation),
        )
    {
        view_state.camera_mut().move_relative(prev - curr);
        return;
    }

    let (dx_ground, dy_ground) = bounded_flat_ground_delta(p1, p2, (d, h0, pitch));
    let (sin_b, cos_b) = view_state.camera().get_bearing().0.sin_cos();
    let world_dx = -dx_ground * cos_b - dy_ground * sin_b;
    let world_dy = -dx_ground * sin_b + dy_ground * cos_b;
    view_state
        .camera_mut()
        .move_relative(Vector2::new(world_dx, world_dy));
}

#[cfg(test)]
mod tests {
    use cgmath::{Deg, EuclideanSpace, Point2, Rad, Vector2};

    use super::{pan_mercator_by_pixels, world_on_plane_in_front};
    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        render::view_state::ViewState,
        window::PhysicalSize,
    };

    fn test_view(pitch_deg: f64, bearing_rad: f64, roll_rad: f64) -> ViewState {
        let zoom = Zoom::new(14.0);
        let mut view = ViewState::new(
            PhysicalSize::new(1200, 800).expect("size"),
            WorldCoords::from_lat_lon(LatLon::new(40.7128, -74.0060), zoom),
            zoom,
            Deg(pitch_deg),
            Rad(0.6435011087932844),
        );
        view.set_max_pitch(Deg(85.0));
        view.camera_mut().set_pitch(Deg(pitch_deg));
        view.camera_mut().set_bearing(Rad(bearing_rad));
        view.camera_mut().set_roll(Rad(roll_rad));
        view
    }

    #[test]
    fn foreground_pan_with_bearing_and_roll_matches_exact_ray_intersection() {
        let mut view = test_view(45.0, 0.65, 0.2);
        let before = view.camera().position();
        let cursor = Point2::new(620.0, 560.0);
        let delta = Vector2::new(14.0, -18.0);
        let inverted = view.inverted_view_projection().expect("invertible");
        let prev = world_on_plane_in_front(&view, &(cursor.to_vec() - delta), &inverted, 0.0)
            .expect("prev");
        let curr = world_on_plane_in_front(&view, &cursor.to_vec(), &inverted, 0.0).expect("curr");

        let d = 0.5 * view.height() / (view.field_of_view().0 * 0.5).tan();
        let h0 = (view.eye_position().z * view.pixels_per_meter()) / d;
        let center = super::center_pixel(&view);
        let (sin_r, cos_r) = view.camera().get_roll().0.sin_cos();
        let unroll = |p: Vector2<f64>| {
            let sx = p.x - center.x;
            let sy = center.y - p.y;
            (sx * cos_r + sy * sin_r, -sx * sin_r + sy * cos_r)
        };
        let (dx_ground, dy_ground) = super::bounded_flat_ground_delta(
            unroll(cursor.to_vec() - delta),
            unroll(cursor.to_vec()),
            (d, h0, view.camera().get_pitch().0),
        );
        let (sin_b, cos_b) = view.camera().get_bearing().0.sin_cos();
        let analytic_world_dx = -dx_ground * cos_b - dy_ground * sin_b;
        let analytic_world_dy = -dx_ground * sin_b + dy_ground * cos_b;
        let exact = prev - curr;
        assert!((analytic_world_dx - exact.x).abs() < 1e-6);
        assert!((analytic_world_dy - exact.y).abs() < 1e-6);

        pan_mercator_by_pixels(&mut view, cursor, delta, 0.0);
        let exact_after = before + exact;
        let actual = view.camera().position();
        assert!((actual.x - exact_after.x).abs() < 1e-6);
        assert!((actual.y - exact_after.y).abs() < 1e-6);
    }

    #[test]
    fn tilted_flat_pan_caps_gain_smoothly_across_horizon_with_zero_sky_sideways_drift() {
        let baseline = test_view(85.0, 0.0, 0.0);
        let d = 0.5 * baseline.height() / (baseline.field_of_view().0 * 0.5).tan();
        let p = baseline.camera().get_pitch().0;
        let horizon_sy = d * (p.cos() / p.sin());
        let horizon_y = baseline.height() * 0.5 - horizon_sy;

        // Vertical drag upward (delta.y < 0) straddling the horizon pans south bounded by <= 3.0x.
        let mut crossed = baseline.clone();
        pan_mercator_by_pixels(
            &mut crossed,
            Point2::new(720.0, horizon_y - 5.0),
            Vector2::new(0.0, -10.0),
            0.0,
        );
        let moved = crossed.camera().position() - baseline.camera().position();
        assert!(
            moved.y > 0.0 && moved.y <= 30.0 + 1e-9,
            "vertical gain must stay bounded (got {})",
            moved.y
        );

        // Pure vertical drag downward (delta.y > 0) above the horizon pans north with zero drift.
        let mut sky = baseline.clone();
        pan_mercator_by_pixels(
            &mut sky,
            Point2::new(780.0, horizon_y - 25.0),
            Vector2::new(0.0, 10.0),
            0.0,
        );
        let sky_moved = sky.camera().position() - baseline.camera().position();
        assert!(
            sky_moved.x.abs() < 1e-9,
            "sky vertical drag drifted sideways by {}",
            sky_moved.x
        );
        assert!(sky_moved.y < 0.0 && sky_moved.y.abs() <= 30.0 + 1e-9);

        // Horizontal drag near horizon stays bounded by <= 2.0x.
        let mut horiz = baseline.clone();
        pan_mercator_by_pixels(
            &mut horiz,
            Point2::new(600.0, horizon_y + 1.0),
            Vector2::new(10.0, 0.0),
            0.0,
        );
        let horiz_moved = horiz.camera().position() - baseline.camera().position();
        assert!(
            horiz_moved.x < 0.0 && horiz_moved.x.abs() <= 20.0 + 1e-9,
            "horizontal gain must stay bounded (got {})",
            horiz_moved.x
        );
    }
}
