//! Viewport, camera and elevation state used for projection and tile visibility.

#![deny(missing_docs, deprecated)]

use std::{
    f64::consts,
    ops::{Deref, DerefMut},
};

use cgmath::{prelude::*, *};

use crate::{
    coords::{ViewRegion, WorldCoords, Zoom, ZoomLevel, TILE_SIZE},
    projection::body::Body,
    render::camera::{
        Camera, EdgeInsets, InvertedViewProjection, Perspective, ViewProjection, FLIP_Y,
        OPENGL_TO_WGPU_MATRIX, REVERSED_Z,
    },
    util::{
        math::{bounds_from_points, Aabb2, Aabb3, Plane},
        ChangeObserver,
    },
    window::{LogicalSize, PhysicalSize},
};

const VIEW_REGION_PADDING: i32 = 1;
const MAX_N_TILES: usize = 512;

/// Authoritative source of camera pose and frustum geometry for [`ViewState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraAuthority {
    /// Standard MapLibre orbit camera constrained to the Web Mercator world (`center`, `zoom`,
    /// `bearing`, `pitch`, `roll`).
    ConstrainedMap,
    /// Unconstrained 6-DoF / polar-capable globe pose ([`GlobePose`]).
    FreeGlobe,
    /// Host-supplied external eye and frustum ([`ExternalView`]), e.g. XR or multi-view.
    ExternalEye,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Tile padding around the Mercator view's projected ground bounds.
pub enum ViewStatePadding {
    /// Include one extra row and column on each side for tile prefetching.
    Loose,
    /// Use the projected bounds without extra tile padding.
    Tight,
}

/// Camera, viewport and terrain reference state for one map view.
#[derive(Clone)]
pub struct ViewState {
    zoom: ChangeObserver<Zoom>,
    camera: ChangeObserver<Camera>,
    perspective: Perspective,

    width: f64,
    height: f64,
    edge_insets: EdgeInsets,
    /// Height of the point the camera orbits at the map center, and what decides it.
    center: center::CenterElevation,
    /// Lowest terrain elevation in metres among visible tiles, used for the far plane.
    min_elevation: f64,
    /// The free-globe camera, while navigation is free.
    free_globe: Option<navigation::FreeGlobe>,
    /// Why free navigation last ended without the host asking.
    navigation_limit: Option<navigation::NavigationLimit>,
    /// The body the map is drawn on; its radius turns metres into pixels.
    body: Body,
    /// The eye a host supplied, which replaces the map's perspective and, on the globe, its
    /// camera.
    external_eye: Option<ExternalEye>,
    /// Factor on the external eye's frustum tangents for tile requests.
    request_overscan: f64,
    opaque_environment: bool,
    bounds: CameraBounds,
}

impl ViewState {
    /// Whether an external view replaces its surroundings and needs continuous sky coverage.
    pub fn opaque_environment(&self) -> bool {
        self.has_external_view() && self.opaque_environment
    }

    /// Whether the host asked for an opaque environment, whatever view it draws.
    pub fn opaque_environment_requested(&self) -> bool {
        self.opaque_environment
    }

    /// Sets the host's background coverage intent independently of the map projection.
    pub fn set_opaque_environment(&mut self, opaque: bool) {
        if self.opaque_environment != opaque {
            self.opaque_environment = opaque;
        }
    }

    /// Creates a view with physical-pixel dimensions and a center in world pixels at `zoom`.
    /// Initial bearing, roll, padding and terrain elevations are zero; `fovy` is the full angle.
    pub fn new<F: Into<Rad<f64>>, P: Into<Deg<f64>>>(
        window_size: PhysicalSize,
        position: WorldCoords,
        zoom: Zoom,
        pitch: P,
        fovy: F,
    ) -> Self {
        let mut camera = Camera::new((position.x, position.y), Deg(0.0), pitch.into());
        camera.set_world_size(TILE_SIZE * 2.0_f64.powf(zoom.value()));

        let perspective = Perspective::new(fovy);

        Self {
            zoom: ChangeObserver::new(zoom),
            camera: ChangeObserver::new(camera),
            perspective,
            width: window_size.width() as f64,
            height: window_size.height() as f64,
            edge_insets: EdgeInsets {
                top: 0.0,
                bottom: 0.0,
                left: 0.0,
                right: 0.0,
            },
            center: center::CenterElevation::default(),
            min_elevation: 0.0,
            free_globe: None,
            navigation_limit: None,
            body: Body::default(),
            external_eye: None,
            request_overscan: 1.0,
            opaque_environment: false,
            bounds: CameraBounds::default(),
        }
    }

    /// Sets how far beyond an external eye's frustum tiles are requested, as a factor on its
    /// tangents; one requests what the frame shows.
    pub fn set_request_overscan(&mut self, factor: f64) {
        self.request_overscan = if factor.is_finite() && factor >= 1.0 {
            factor
        } else {
            1.0
        };
    }

    /// How far beyond an external eye's frustum tiles are requested.
    pub fn request_overscan(&self) -> f64 {
        self.request_overscan
    }

    /// The body the map is drawn on.
    pub fn body(&self) -> Body {
        self.body
    }

    /// Draws the map on another body; every metre-to-pixel conversion follows its radius.
    pub fn set_body(&mut self, body: Body) {
        if body.radius_meters.is_finite() && body.radius_meters > 0.0 {
            self.body = body;
        }
    }

    /// Lowest visible terrain elevation, which extends the far plane below sea level.
    pub fn min_elevation(&self) -> f64 {
        self.min_elevation
    }

    /// Sets the lowest visible terrain elevation, which extends the far plane below sea level.
    pub fn set_min_elevation(&mut self, meters: f64) {
        if meters.is_finite() {
            self.min_elevation = meters;
        }
    }

    /// Sets the largest pitch the camera accepts.
    pub fn set_max_pitch<P: Into<Rad<f64>>>(&mut self, max_pitch: P) {
        self.camera.set_max_pitch(max_pitch);
    }

    /// Pixels per metre at the map center, so elevation in metres maps onto world pixels.
    pub fn pixels_per_meter(&self) -> f64 {
        let world_size = TILE_SIZE * 2.0_f64.powf(self.zoom.value());
        let latitude = (consts::PI * (1.0 - 2.0 * self.camera.position().y / world_size))
            .sinh()
            .atan();
        world_size / (self.body.circumference_meters() * latitude.cos())
    }
    /// Sets padding in the same pixel units as the stored viewport dimensions.
    pub fn set_edge_insets(&mut self, edge_insets: EdgeInsets) {
        if edge_insets.top.is_finite()
            && edge_insets.bottom.is_finite()
            && edge_insets.left.is_finite()
            && edge_insets.right.is_finite()
        {
            self.edge_insets = edge_insets;
        }
    }

    /// Returns the padding that shifts the viewport's apparent map center.
    #[inline]
    pub fn edge_insets(&self) -> EdgeInsets {
        self.edge_insets
    }

    /// Viewport width and height in pixels.
    pub fn viewport_size(&self) -> (f64, f64) {
        (self.width, self.height)
    }

    /// Replaces the viewport dimensions with logical pixels without changing the camera or padding.
    pub fn resize(&mut self, size: LogicalSize) {
        self.width = size.width() as f64;
        self.height = size.height() as f64;
    }

    /// Covers the Mercator ground bounds at `visible_level`, with iteration capped at 512 tiles.
    /// Returns `None` if the projection cannot be inverted or has no usable ground bounds.
    pub fn create_view_region(
        &self,
        visible_level: ZoomLevel,
        padding: ViewStatePadding,
    ) -> Option<ViewRegion> {
        self.view_region_bounding_box(&self.inverted_view_projection().ok()?)
            .map(|bounding_box| {
                ViewRegion::new(
                    bounding_box,
                    match padding {
                        ViewStatePadding::Loose => VIEW_REGION_PADDING,
                        ViewStatePadding::Tight => 0,
                    },
                    MAX_N_TILES,
                    *self.zoom,
                    visible_level,
                )
            })
    }

    /// Returns which camera representation currently governs the view's pose and frustum.
    #[inline]
    pub fn camera_authority(&self) -> CameraAuthority {
        if self.external_eye.is_some() {
            CameraAuthority::ExternalEye
        } else if self.free_globe.is_some() {
            CameraAuthority::FreeGlobe
        } else {
            CameraAuthority::ConstrainedMap
        }
    }

    /// Orbit distance in pixels derived from the viewport height and vertical field of view.
    pub fn camera_to_center_distance(&self) -> f64 {
        let height = self.height;

        let fovy = self.perspective.fovy();
        let half_fovy = fovy / 2.0;

        // Camera height, such that given a certain field-of-view, exactly height/2 are visible on ground.
        let camera_to_center_distance = (height / 2.0) / (half_fovy.tan()); // We are using `height` here because this is the FOV in y direction (fovy).
        camera_to_center_distance
    }

    /// Returns the vertical field of view.
    pub fn field_of_view(&self) -> Rad<f64> {
        self.perspective.fovy()
    }

    /// Sets the full vertical field of view; angles outside `0..PI` are ignored.
    pub fn set_field_of_view(&mut self, field_of_view: Rad<f64>) {
        if field_of_view.0 > 0.0 && field_of_view.0 < consts::PI {
            self.perspective = Perspective::new(field_of_view);
        }
    }

    /// Whether projecting this view can build a finite frustum without panicking.
    pub(crate) fn has_valid_perspective(&self) -> bool {
        if self.external_projection().is_some() {
            return true;
        }
        let fovy = self.perspective.fovy().0;
        if !(self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
            && fovy.is_finite()
            && fovy > 0.0
            && fovy < consts::PI)
        {
            return false;
        }
        let (near_z, far_z) = self.depth_range(self.center_offset());
        near_z.is_finite() && far_z.is_finite() && near_z > 0.0 && far_z > near_z
    }

    /// Returns the perspective-center offset from the viewport center.
    pub fn center_offset(&self) -> Point2<f64> {
        let center = self.edge_insets.center(self.width, self.height);
        center - Vector2::new(self.width, self.height) / 2.0
    }

    /// Projects world x/y in pixels and elevation in metres into clip space with depth `[0, w]`.
    /// CPU unprojection uses this unreversed depth; GPU rendering uses [`Self::gpu_view_projection`].
    #[tracing::instrument(skip_all)]
    pub fn view_projection(&self) -> ViewProjection {
        let camera_matrix = self.camera_matrix();
        match self.external_projection() {
            // The host's projection expects a camera space with y up; the map's camera space
            // has y down and flips the clip space afterwards instead.
            Some(projection) => {
                ViewProjection(OPENGL_TO_WGPU_MATRIX * projection * FLIP_Y * camera_matrix)
            }
            None => ViewProjection(
                FLIP_Y * OPENGL_TO_WGPU_MATRIX * self.perspective_matrix() * camera_matrix,
            ),
        }
    }

    /// World to camera space: world x and y in pixels, z in metres above sea level.
    ///
    /// World z is metres above sea level: shift the center elevation to the orbit point, then
    /// scale metres to pixels before the camera transform, as GL JS does.
    fn camera_matrix(&self) -> Matrix4<f64> {
        if let Some(external) = self.external_camera_matrix() {
            return external;
        }
        self.camera.calc_matrix(self.camera_to_center_distance())
            * Matrix4::from_nonuniform_scale(1.0, 1.0, self.pixels_per_meter())
            * Matrix4::from_translation(Vector3::new(0.0, 0.0, -self.center.elevation))
    }

    /// The map's own perspective in OpenGL clip conventions, its vanishing point moved by the
    /// edge insets.
    fn perspective_matrix(&self) -> Matrix4<f64> {
        let center_offset = self.center_offset();
        let (near_z, far_z) = self.depth_range(center_offset);
        self.perspective.calc_matrix_with_center(
            self.width,
            self.height,
            near_z,
            far_z,
            center_offset,
        )
    }

    /// The camera's position in world space: x and y in world pixels, z in metres above sea
    /// level, taken from the same transform that projects the scene so it agrees with the
    /// frustum whatever the camera's angles are.
    pub fn eye_position(&self) -> Vector3<f64> {
        let eye = self
            .camera_matrix()
            .invert()
            .map_or(Vector4::new(0.0, 0.0, 0.0, 1.0), |inverse| {
                inverse * Vector4::new(0.0, 0.0, 0.0, 1.0)
            });
        Vector3::new(eye.x / eye.w, eye.y / eye.w, eye.z / eye.w)
    }

    /// Returns the view projection in GPU clip conventions, which adds reversed-Z depth.
    ///
    /// CPU unprojection keeps [`Self::view_projection`], whose far plane sits at depth one.
    pub fn gpu_view_projection(&self) -> ViewProjection {
        ViewProjection(REVERSED_Z * self.view_projection().0)
    }

    /// Returns the continuous zoom that defines the world-pixel scale.
    pub fn zoom(&self) -> Zoom {
        *self.zoom
    }

    /// Whether zoom differs from the stored reference by more than 0.05, or no reference exists.
    pub fn did_zoom_change(&self) -> bool {
        self.zoom.did_change(0.05)
    }

    /// Sets zoom without rescaling the world-pixel center; [`Self::zoom_to`] preserves its location.
    pub fn update_zoom(&mut self, new_zoom: Zoom) {
        let clamped = self.clamp_zoom(new_zoom);
        *self.zoom = clamped;
        self.camera
            .set_world_size(TILE_SIZE * 2.0_f64.powf(clamped.value()));
        tracing::debug!(zoom = clamped.value(), "zoom changed");
    }

    /// Changes the zoom while the map center stays on the same geographic location.
    ///
    /// The camera position is stored in world pixels of the current zoom, so it scales with
    /// the zoom change; [`update_zoom`](Self::update_zoom) leaves it as it is.
    pub fn zoom_to(&mut self, new_zoom: Zoom) {
        let clamped = self.clamp_zoom(new_zoom);
        let scale = self.zoom.scale_delta(&clamped);
        let position = self.camera.position().to_vec() * scale;
        self.update_zoom(clamped);
        self.camera.move_to(Point2::from_vec(position));
    }

    /// Changes zoom while preserving the geographic center without clamping zoom or world bounds.
    pub(crate) fn zoom_to_unclamped(&mut self, new_zoom: Zoom) {
        if !new_zoom.value().is_finite() {
            return;
        }
        let scale = self.zoom.scale_delta(&new_zoom);
        let position = self.camera.position().to_vec() * scale;
        *self.zoom = new_zoom;
        self.camera
            .set_world_size_unclamped(TILE_SIZE * 2.0_f64.powf(new_zoom.value()));
        self.camera.move_to_unclamped(Point2::from_vec(position));
    }

    /// Borrows the map's orbit camera, which is retained while an external view is active.
    pub fn camera(&self) -> &Camera {
        self.camera.deref()
    }

    /// Mutably borrows the orbit camera without updating the change-detection reference.
    pub fn camera_mut(&mut self) -> &mut Camera {
        self.camera.deref_mut()
    }

    /// Whether a position component or angle differs by over 0.05 pixels or radians, respectively.
    /// Returns true before a reference is stored; pitch-limit changes alone are not compared.
    pub fn did_camera_change(&self) -> bool {
        self.camera.did_change(0.05)
    }

    /// Stores the current camera and zoom as references for subsequent change detection.
    pub fn update_references(&mut self) {
        self.camera.update_reference();
        self.zoom.update_reference();
    }

    /// Viewport height: physical pixels at construction, logical pixels after [`Self::resize`].
    pub fn height(&self) -> f64 {
        self.height
    }
    /// Viewport width: physical pixels at construction, logical pixels after [`Self::resize`].
    pub fn width(&self) -> f64 {
        self.width
    }
}

mod bounds;
mod center;
mod depth;
mod external;
mod flight;
mod horizon;
mod navigation;
mod pose;
mod screen;

pub use bounds::{CameraBounds, CameraFit, EdgePadding, LatLonBounds};
use external::ExternalEye;
pub(crate) use external::EyeFogParams;
pub use external::{ExternalAnchor, ExternalView, ExternalViewError};
pub use flight::{FlightCurve, FlightPath, FlyOptions};
pub use horizon::HorizonLine;
pub use navigation::{
    globe_camera_for_view, GlobePose, NavigationError, NavigationLimit, NavigationMode, PoseView,
};
pub(crate) use navigation::{mercator_world_to_lat_lon, ResolvedJump};
pub(crate) use pose::{
    camera_direction, distance_to_center_from_altitude, DISTANCE_TO_CENTER_WHEN_LOOKING_UP_METERS,
};
pub use pose::{camera_ground_position, CameraOptions, CameraPose};
