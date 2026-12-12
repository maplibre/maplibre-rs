//! Projection-aware pan, zoom and picking helpers for navigation gestures.

use cgmath::{EuclideanSpace, Point2, Rad, Vector2};

use crate::{
    coords::{LatLon, WorldCoords, Zoom},
    projection::globe::{
        camera::GlobeCameraState,
        interaction::{
            pan_camera_by_pixels, pan_center_to_anchor,
            zoom::{zoom_around_globe, GlobeZoomInput},
            GlobePanUpdate,
        },
    },
    render::{
        projection::globe_camera_for_view,
        view_state::{NavigationMode, ViewState},
    },
    style::Style,
    terrain::interaction::{pan_mercator_by_pixels, set_location_at_pixel, GestureAnchor},
};

/// Returns the globe camera while any globe transition is active, or `None` for an invalid view.
pub fn active_globe_camera(style: &Style, view_state: &ViewState) -> Option<GlobeCameraState> {
    uses_globe(style, view_state)
        .then(|| globe_camera_for_view(view_state).ok())
        .flatten()
}

/// Whether the selected projection retains a globe contribution at the view zoom.
pub fn uses_globe(style: &Style, view_state: &ViewState) -> bool {
    style.projection.as_ref().is_some_and(|projection| {
        projection
            .projection_type
            .globe_transition(view_state.zoom().value())
            > 0.0
    })
}

/// Projects a screen pixel onto the globe and returns world coordinates at the current zoom.
/// Returns `None` for a Mercator view, an invalid camera, or a pixel outside the globe.
pub fn globe_world_at_screen(
    style: &Style,
    view_state: &ViewState,
    screen: Vector2<f64>,
) -> Option<WorldCoords> {
    let camera = active_globe_camera(style, view_state)?;
    let pixel = Point2::new(screen.x, screen.y);
    camera
        .is_point_on_map_surface(pixel)
        .then(|| camera.screen_point_to_location(pixel))
        .flatten()
        .map(|location| WorldCoords::from_lat_lon(location, view_state.zoom()))
}

/// Returns the midpoint in the view's logical pixel coordinates.
pub fn center_pixel(view_state: &ViewState) -> Vector2<f64> {
    Vector2::new(view_state.width() / 2.0, view_state.height() / 2.0)
}

/// Pans the globe so the location that was under `cursor - delta` moves under `cursor`.
///
/// Bearing stays fixed, the grab falls back to the view center off the planet and the drag turns
/// into a dial around the pole at high latitudes, matching GL JS drag panning. Returns `false`
/// when the globe is not active so the caller pans the Mercator plane instead.
pub fn pan_globe_by_pixels(
    style: &Style,
    view_state: &mut ViewState,
    cursor: Vector2<f64>,
    delta: Vector2<f64>,
) -> bool {
    if view_state.navigation_mode() == NavigationMode::FreeGlobe {
        let to = Point2::new(cursor.x, cursor.y);
        return view_state.drag_free_globe(to - delta, to);
    }
    let Some(camera) = active_globe_camera(style, view_state) else {
        return false;
    };
    let center = center_pixel(view_state);
    if let Some(update) = pan_camera_by_pixels(
        &camera,
        Point2::new(cursor.x, cursor.y),
        Point2::new(center.x, center.y),
        delta,
    ) {
        apply_pan_update(view_state, camera.center().latitude, update);
    }
    true
}

/// Pans the Mercator plane so the point on the plane `elevation` metres up that was under
/// `cursor - delta` moves under `cursor`.
pub fn pan_plane_by_pixels(
    view_state: &mut ViewState,
    cursor: Vector2<f64>,
    delta: Vector2<f64>,
    elevation: f64,
) {
    pan_mercator_by_pixels(
        view_state,
        Point2::new(cursor.x, cursor.y),
        delta,
        elevation,
    );
}

/// Zooms the globe around a screen point with GL JS's horizon-safe pointer anchoring.
///
/// A pointer off the planet zooms around the view center, as the GL JS handler manager does
/// for globe controls. Returns `false` when the globe is not active so the caller zooms the
/// Mercator plane instead.
pub fn zoom_globe_around_pixel(
    style: &Style,
    view_state: &mut ViewState,
    screen: Vector2<f64>,
    next_zoom: Zoom,
) -> bool {
    zoom_globe_around_pixel_with_pitch(style, view_state, screen, next_zoom, None)
}

/// Zooms the globe around a screen point while optionally coupling a simultaneous pitch change
/// (used by `Auto-Tilt`), keeping the surface location under `screen` pinned.
fn globe_zoom_anchor_pixel(
    before: &GlobeCameraState,
    view_state: &ViewState,
    screen: Vector2<f64>,
) -> Point2<f64> {
    let pixel = Point2::new(screen.x, screen.y);
    if before.is_point_on_map_surface(pixel) {
        pixel
    } else {
        let center = center_pixel(view_state);
        Point2::new(center.x, center.y)
    }
}

fn resolve_globe_exact_center(
    anchor: Option<LatLon>,
    after: &GlobeCameraState,
    pixel: Point2<f64>,
) -> LatLon {
    anchor
        .zip(after.screen_point_to_location(pixel))
        .map_or(after.center(), |(anchor, cursor)| {
            pan_center_to_anchor(after.center(), after.bearing_degrees(), anchor, cursor).center
        })
}

fn apply_zoom_and_optional_pitch(
    view_state: &mut ViewState,
    next_zoom: Zoom,
    next_pitch: Option<Rad<f64>>,
) {
    view_state.zoom_to(next_zoom);
    if let Some(pitch) = next_pitch {
        view_state.camera_mut().set_pitch(pitch);
    }
}

fn can_unproject_pixel_at_plane(
    view_state: &ViewState,
    target_pixel: Point2<f64>,
    plane: f64,
) -> bool {
    view_state
        .inverted_view_projection()
        .ok()
        .and_then(|inv| {
            view_state.window_to_world_at_elevation(&target_pixel.to_vec(), &inv, plane)
        })
        .is_some()
}

/// Zooms the globe camera toward `next_zoom` (and optional `next_pitch`) while keeping the surface
/// location under `screen` anchored, returning `true` when the camera moved.
pub fn zoom_globe_around_pixel_with_pitch(
    style: &Style,
    view_state: &mut ViewState,
    screen: Vector2<f64>,
    next_zoom: Zoom,
    next_pitch: Option<Rad<f64>>,
) -> bool {
    if view_state.navigation_mode() == NavigationMode::FreeGlobe {
        let delta = next_zoom.value() - view_state.zoom().value();
        return view_state.zoom_free_globe(Point2::new(screen.x, screen.y), delta);
    }
    let Some(before) = active_globe_camera(style, view_state) else {
        return false;
    };
    let pixel = globe_zoom_anchor_pixel(&before, view_state, screen);
    let start_center = before.center();
    let anchor = before.screen_point_to_location(pixel);
    let pointer_location = anchor.unwrap_or(start_center);
    let previous_zoom = view_state.zoom().value();
    // The camera position is stored in world pixels, so it must scale with the zoom for the
    // camera built next to look at the same center.
    apply_zoom_and_optional_pitch(view_state, next_zoom, next_pitch);
    let Some(after) = active_globe_camera(style, view_state) else {
        return true;
    };
    let zoom_after_delta = view_state.zoom().value();
    let exact_center = resolve_globe_exact_center(anchor, &after, pixel);
    let Some(ray_direction) = after.ray_direction_from_pixel(pixel) else {
        set_center(view_state, exact_center, zoom_after_delta);
        return true;
    };
    let update = zoom_around_globe(GlobeZoomInput {
        start_center,
        zoom_after_delta,
        zoom_delta: zoom_after_delta - previous_zoom,
        pointer_location,
        exact_center,
        ray_origin: after.camera_position(),
        ray_direction,
        relative_globe_radius: after.globe_radius_pixels()
            / view_state.width().min(view_state.height()),
    });
    set_center(view_state, update.center, update.zoom);
    true
}

/// Zooms the flat Mercator map around `anchor` while optionally applying `next_pitch`
/// simultaneously, keeping the ground point at `anchor.pixel` pinned under the cursor.
pub fn zoom_mercator_around_with_pitch(
    view_state: &mut ViewState,
    anchor: GestureAnchor,
    next_zoom: Zoom,
    next_pitch: Option<Rad<f64>>,
) {
    let plane = anchor
        .elevation
        .unwrap_or_else(|| view_state.center_elevation());
    let Ok(inverted) = view_state.inverted_view_projection() else {
        return;
    };
    let scale = view_state.zoom().scale_delta(&next_zoom);
    let center = view_state
        .edge_insets()
        .center(view_state.width(), view_state.height());
    let (target_pixel, before) =
        match view_state.window_to_world_at_elevation(&anchor.pixel.to_vec(), &inverted, plane) {
            Some(before) => (anchor.pixel, Some(before)),
            None => (
                center,
                view_state.window_to_world_at_elevation(&center.to_vec(), &inverted, plane),
            ),
        };
    apply_zoom_and_optional_pitch(view_state, next_zoom, next_pitch);
    if let Some(before) = before {
        // If tilting up pushed `target_pixel` above the horizon, fall back to keeping the
        // center ground point steady so the camera never jumps.
        if can_unproject_pixel_at_plane(view_state, target_pixel, plane) {
            set_location_at_pixel(view_state, before * scale, plane, target_pixel);
        }
    }
}

fn apply_pan_update(view_state: &mut ViewState, current_latitude: f64, update: GlobePanUpdate) {
    let reachable = LatLon::from_mercator(update.center.to_mercator());
    let zoom = view_state.zoom().value()
        + crate::projection::globe::globe_zoom_adjustment(current_latitude, reachable.latitude);
    set_center(view_state, reachable, zoom);
}

fn set_center(view_state: &mut ViewState, center: LatLon, zoom: f64) {
    let zoom = Zoom::new(zoom);
    view_state.update_zoom(zoom);
    let center = WorldCoords::from_lat_lon(center, zoom);
    view_state
        .camera_mut()
        .move_to(Point2::new(center.x, center.y));
}

#[cfg(test)]
mod tests;
