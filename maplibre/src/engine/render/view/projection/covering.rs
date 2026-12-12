//! Visible requests and speculative coverage under the active projection.
use mercator_tiles::{
    covering_tiles_with_resolved as mercator_covering_tiles, MercatorCoveringOptions,
};
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(test)]
use super::globe_camera_for_view;
use super::ProjectionStateError;
use crate::{
    coords::{ViewRegion, WorldTileCoords, ZoomLevel, TILE_SIZE},
    io::tile_sources::{covering_zoom, RasterSourceId, TileKind},
    projection::{
        globe::{
            covering::TileElevationRange,
            covering_tiles::{
                covering_tiles_with_history, elevation_for_tile_culling, lod::LodContext, FarPlane,
                GlobeCoveringOptions, SourceZoomRange, ZoomRounding,
            },
        },
        lod_history::LodHistory,
        ProjectionType,
    },
    render::{
        view_state::{ViewState, ViewStatePadding},
        xr::PrefetchView,
        DEFAULT_TILE_SIZE,
    },
    style::{source::Source, Style},
    tcs::world::World,
};

/// The tiles the previous frame drew, per covering, as one immutable snapshot every request
/// and draw of this frame selects against.
#[derive(Clone, Default)]
pub(crate) struct FrameLodHistory {
    pub(crate) view: LodHistory,
    pub(crate) raster: FxHashMap<RasterSourceId, LodHistory>,
    pub(crate) terrain: LodHistory,
}
const ASSUMED_MAX_FEATURE_HEIGHT_METERS: f64 = 500.0;
const MAX_MERCATOR_HORIZON_DEGREES: f64 = 89.25;
const TILE_CULLING_HORIZON_ONSET_DEGREES: f64 = 15.0;
/// Which tiles a covering asks for: the nominal level, the fractional zoom the distance rule
/// starts from, and the rounding and zoom range of the source the tiles come from. The view
/// and vector sources use the map zoom floored; a raster source adjusts the zoom for its tile
/// size and rounds, as GL JS gives every source its own tile manager.
#[derive(Clone, Copy, Debug)]
pub struct CoveringRequest {
    /// Level selected where the zoom does not vary per tile.
    pub level: ZoomLevel,
    /// Fractional zoom at the view center, already adjusted for the source tile size.
    pub requested_zoom: f64,
    /// How a per-tile zoom becomes a level.
    pub rounding: ZoomRounding,
    /// Levels the source serves.
    pub zoom_range: SourceZoomRange,
    /// Whether the tiles carry the terrain surface. Its silhouette against the sky runs
    /// across the line of sight, so a free-globe pose draws it at the detail its screen
    /// resolves out to the ground beyond its horizon; textures lie on the ground and
    /// foreshorten with it, so other requests keep GL JS's levels.
    pub surface: bool,
    /// Vertical headroom in metres added above ground when culling view tiles for elevated 3D
    /// volumes or elevated 3D lines (`0.0` for terrain, raster, and non-elevated styles).
    pub headroom_meters: f64,
    /// Whether this request selects raster layer tiles (whose draped textures on tilted 3D
    /// terrain should match screen resolution rather than GL JS's pitch foreshortening penalty).
    pub is_raster: bool,
}

/// Default deepest zoom view tiles subdivide to, matching GL JS's `transform.maxZoom` (22)
/// unless a source explicitly declares a deeper `maxzoom`.
const VIEW_DEFAULT_MAX_ZOOM: u8 = 22;

fn view_max_zoom(style: &Style) -> u8 {
    let declared = style
        .sources
        .values()
        .filter_map(|source| match source {
            Source::Vector(s) | Source::Raster(s) => s.maxzoom,
            Source::RasterDem(s) => s.maxzoom,
            Source::GeoJson(s) => s.maxzoom,
            Source::Image(_) | Source::Video(_) | Source::Canvas(_) => None,
        })
        .max()
        .unwrap_or(0);
    VIEW_DEFAULT_MAX_ZOOM
        .max(declared)
        .min((crate::coords::MAX_ZOOM - 1) as u8)
}

impl CoveringRequest {
    /// The request for the view tiles at `level`.
    pub fn view(level: ZoomLevel, zoom: f64) -> Self {
        Self {
            level,
            requested_zoom: zoom,
            rounding: ZoomRounding::Floor,
            zoom_range: SourceZoomRange::default(),
            surface: false,
            headroom_meters: 0.0,
            is_raster: false,
        }
    }

    /// The request for the view tiles at `level`, bounded by the deepest zoom `style` declares
    /// (at least zoom 22, matching GL JS's default `maxZoom`).
    pub fn view_for_style(style: &Style, level: ZoomLevel, zoom: f64) -> Self {
        let (max_zoom, headroom_meters) = style.cached_covering_bounds(|s| {
            (
                view_max_zoom(s),
                elevation::style_elevated_headroom_meters(s),
            )
        });
        let zoom_range = SourceZoomRange::from_style(Some(0), Some(max_zoom));
        Self {
            level: zoom_range.cap(level),
            requested_zoom: zoom,
            rounding: ZoomRounding::Floor,
            zoom_range,
            surface: false,
            headroom_meters,
            is_raster: false,
        }
    }

    /// The request for a raster source of `tile_size` pixels: 256-pixel tiles sit one level
    /// below the 512-pixel view tiles, and the level is rounded rather than floored.
    pub fn raster_source(
        zoom: f64,
        tile_size: f64,
        minzoom: Option<u8>,
        maxzoom: Option<u8>,
    ) -> Self {
        let zoom_range = SourceZoomRange::from_style(minzoom, maxzoom);
        let level = ZoomLevel::new(covering_zoom(zoom, TileKind::Raster, tile_size));
        Self {
            level: zoom_range.cap(level),
            requested_zoom: zoom + (TILE_SIZE / tile_size).log2(),
            rounding: ZoomRounding::Round,
            zoom_range,
            surface: false,
            headroom_meters: 0.0,
            is_raster: true,
        }
    }
}

/// How many levels a terrain tile sits above the DEM tile size: GL JS `TerrainTileManager`
/// covers the view with tiles of twice the DEM tile's pixels.
const TERRAIN_DELTA_ZOOM: i32 = 1;
/// The deepest level terrain tiles are drawn at; GL JS lets them overscale the DEM source.
const TERRAIN_MAX_ZOOM: u8 = 22;

impl CoveringRequest {
    /// The request for the tiles the terrain surface is drawn with, as GL JS
    /// `TerrainTileManager` covers the view: tiles of `2^TERRAIN_DELTA_ZOOM` times the DEM's
    /// `dem_tile_size` pixels, floored, from level zero to `TERRAIN_MAX_ZOOM` whatever levels
    /// the DEM source serves.
    pub fn terrain(zoom: f64, dem_tile_size: f64) -> Self {
        let tile_size = dem_tile_size * 2_f64.powi(TERRAIN_DELTA_ZOOM);
        let requested_zoom = zoom + (TILE_SIZE / tile_size).log2();
        let zoom_range = SourceZoomRange::from_style(Some(0), Some(TERRAIN_MAX_ZOOM));
        Self {
            level: zoom_range.cap(ZoomLevel::new(requested_zoom.floor().max(0.0) as u8)),
            requested_zoom,
            rounding: ZoomRounding::Floor,
            zoom_range,
            surface: true,
            headroom_meters: 0.0,
            is_raster: false,
        }
    }
}

/// The tiles the terrain surface is drawn with for a DEM source of `dem_tile_size` pixels.
pub fn terrain_region(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    dem_tile_size: u32,
    padding: ViewStatePadding,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    let history = world
        .resources
        .get::<FrameLodHistory>()
        .map(|history| &history.terrain);
    covering_region_with_history(
        style,
        view_state,
        world,
        CoveringRequest::terrain(view_state.zoom().value(), f64::from(dem_tile_size)),
        padding,
        history,
    )
}

/// Selects the visible region using the projection declared by the current style.
pub fn view_region_for_projection(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    visible_level: ZoomLevel,
    padding: ViewStatePadding,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    let view_request =
        CoveringRequest::view_for_style(style, visible_level, view_state.zoom().value());
    let capped_level = view_request.level;
    let mut region = covering_region(style, view_state, world, view_request, padding)?;
    if padding != ViewStatePadding::Loose {
        return Ok(region);
    }
    if view_state.has_external_view() && region.is_some() {
        let visible = covering_region(
            style,
            view_state,
            world,
            view_request,
            ViewStatePadding::Tight,
        )?;
        region = union_regions(visible, region, capped_level, SURROUND_MAX_TILES);
    }
    // A flight in progress requests the frame it is heading for, at that frame's own level.
    let Some(ahead) = world
        .resources
        .get::<PrefetchView>()
        .and_then(|prefetch| prefetch.view_state.as_ref())
    else {
        return Ok(region);
    };
    let level = ahead.zoom().zoom_level(DEFAULT_TILE_SIZE);
    let destination = covering_region(
        style,
        ahead,
        world,
        CoveringRequest::view_for_style(style, level, ahead.zoom().value()),
        ViewStatePadding::Tight,
    )?;
    Ok(union_regions(
        region,
        destination,
        capped_level,
        PREFETCH_MAX_TILES,
    ))
}

const MERCATOR: ProjectionType = ProjectionType::Mercator;
/// How far an eye's surround covering reaches to every side, as a multiple of its height:
/// the ground a head turn reveals nearby. Farther ground comes as coarse tiles the frame
/// shares between directions.
const SURROUND_REACH: f64 = 2.0;
/// Tiles a request may hold once the surround is added to what the eye sees; a flight
/// through several zoom levels lands every level's request, so each stays small.
const SURROUND_MAX_TILES: usize = 128;

/// Selects the tiles of a request under the projection declared by the current style.
pub fn covering_region(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    request: CoveringRequest,
    padding: ViewStatePadding,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    let history = world.resources.get::<FrameLodHistory>().map(|h| &h.view);
    covering_region_with_history(style, view_state, world, request, padding, history)
}

pub(crate) fn covering_region_with_history(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    request: CoveringRequest,
    padding: ViewStatePadding,
    history: Option<&LodHistory>,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    if !request.zoom_range.serves(request.level) {
        return Ok(None);
    }
    let mut region = covering_region_single(style, view_state, world, request, padding, history)?;
    if padding == ViewStatePadding::Loose && !view_state.has_external_view() {
        let pitch_deg = view_state.camera().get_pitch().0.to_degrees().abs();
        let has_extrusion = request.headroom_meters > 0.0;
        let needs_nadir_apron = style.terrain.is_some()
            || (has_extrusion && pitch_deg > 45.0)
            || pitch_deg
                > mercator::max_constant_zoom_pitch(view_state.field_of_view().0.to_degrees());
        if needs_nadir_apron {
            if let Some(apron) = view_state.pitched_nadir_apron() {
                let apron_region = covering_region_single(
                    style,
                    &apron,
                    world,
                    request,
                    ViewStatePadding::Tight,
                    history,
                )?;
                let apron_cap = region
                    .as_ref()
                    .map_or(0, |r| r.iter().count())
                    .saturating_add(apron_region.as_ref().map_or(0, |r| r.iter().count()))
                    .min(512);
                region = union_regions(region, apron_region, request.level, apron_cap);
            }
        }
        if let Some(ahead) = world
            .resources
            .get::<PrefetchView>()
            .and_then(|prefetch| prefetch.view_state.as_ref())
            .filter(|ahead| !ahead.has_external_view())
        {
            let ahead_region = covering_region_single(
                style,
                ahead,
                world,
                request,
                ViewStatePadding::Tight,
                history,
            )?;
            region = union_regions(region, ahead_region, request.level, PREFETCH_MAX_TILES);
        }
    }
    Ok(region)
}

fn covering_region_single(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    request: CoveringRequest,
    padding: ViewStatePadding,
    history: Option<&LodHistory>,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    if !request.zoom_range.serves(request.level) {
        return Ok(None);
    }
    // A loose covering is a request for tiles; an external eye may ask for it to reach beyond
    // the frame so tiles are ready where the head turns next, once the eye has settled.
    let widened = match padding {
        ViewStatePadding::Loose if view_state.eye_settled() => {
            view_state.overscanned(view_state.request_overscan())
        }
        ViewStatePadding::Loose | ViewStatePadding::Tight => None,
    };
    let view_state = widened.as_ref().unwrap_or(view_state);
    let projection_type = style
        .projection
        .as_ref()
        .map_or(&MERCATOR, |specification| &specification.projection_type);
    let uses_globe = projection_type.uses_globe_rendering(view_state.zoom().value());
    if !uses_globe {
        let region = mercator_view_region(style, view_state, world, request, padding, history)?;
        // A head turns faster than tiles arrive, so an eye's requests also cover what
        // surrounds it on the ground.
        let surround = match padding {
            ViewStatePadding::Loose => view_state.surround(SURROUND_REACH, projection_type),
            ViewStatePadding::Tight => None,
        };
        let Some(surround) = surround else {
            return Ok(region);
        };
        let around = mercator_view_region(style, &surround, world, request, padding, history)?;
        return Ok(union_regions(
            region,
            around,
            request.level,
            SURROUND_MAX_TILES,
        ));
    }
    globe_view_region(style, view_state, world, request, padding, history)
}

fn globe_view_region(
    style: &Style,
    view_state: &ViewState,
    world: &World,
    request: CoveringRequest,
    padding: ViewStatePadding,
    history: Option<&LodHistory>,
) -> Result<Option<ViewRegion>, ProjectionStateError> {
    let visible_level = request.level;
    let camera = crate::render::resolved_view::ResolvedFrameView::globe_camera_for_frame(
        world, style, view_state,
    )?;
    let max_tiles = if request.is_raster && style.terrain.is_some() {
        if cfg!(target_arch = "wasm32") {
            192
        } else {
            384
        }
    } else {
        512
    };
    let options = GlobeCoveringOptions {
        zoom: visible_level,
        requested_zoom: request.requested_zoom,
        variable_zoom: u8::from(visible_level) > 4
            || ((request.surface || (request.is_raster && style.terrain.is_some()))
                && u8::from(visible_level) >= 3),
        rounding: request.rounding,
        zoom_range: request.zoom_range,
        padding: match padding {
            ViewStatePadding::Loose => 1,
            ViewStatePadding::Tight => 0,
        },
        max_tiles,
    };
    let fallback = TileElevationRange {
        min_meters: 0.0,
        max_meters: elevation_for_tile_culling(&camera, view_state.center_elevation()),
    };
    let elevation = tile_elevation(style, world, fallback, request.headroom_meters);
    // Both free-globe poses and host-supplied external views stand where the eye is placed,
    // often near the ground and looking toward the horizon or distant mountains.
    let pose = view_state.pose_view().is_some() || view_state.has_external_view();
    let make_lod = || {
        if options.variable_zoom {
            LodContext::new(&camera, request.requested_zoom)
        } else {
            LodContext::uniform(request.requested_zoom)
        }
    };
    let reach = if pose && (request.surface || (request.is_raster && style.terrain.is_some())) {
        let level_offset = request.requested_zoom - view_state.zoom().value();
        let focal = view_state.external_lod_focal_pixels().unwrap_or_else(|| {
            0.5 * view_state.height() / (0.5 * camera.field_of_view_degrees()).to_radians().tan()
        });
        let lod = LodContext::screen_resolution_focal(
            &camera,
            focal,
            level_offset,
            nadir_ground_elevation(style, world, &camera),
        );
        (lod, FarPlane::HighestGround)
    } else if request.headroom_meters > 0.0 {
        (
            make_lod(),
            FarPlane::ElevatedMeters(request.headroom_meters.round() as u32),
        )
    } else {
        (make_lod(), FarPlane::Horizon)
    };
    let tiles = covering_tiles_with_history(&camera, options, reach, &elevation, history)
        .map_err(|source| ProjectionStateError::GlobeCovering { source })?;
    Ok(Some(ViewRegion::from_tiles(
        tiles,
        visible_level,
        max_tiles,
    )))
}

/// Tiles a request may hold once a flight's destination is added to what the eye sees. The
/// destination's covering comes nearest first, so this many tiles are the ground around
/// the arrival gaze; the rest load after landing, when they can be drawn.
const PREFETCH_MAX_TILES: usize = 96;

/// The tiles of both regions, those of `primary` first, as one region at `level`, at most
/// `max_tiles` of them, or all primary tiles when that view alone exceeds the limit.
fn union_regions(
    primary: Option<ViewRegion>,
    secondary: Option<ViewRegion>,
    level: ZoomLevel,
    max_tiles: usize,
) -> Option<ViewRegion> {
    match (primary, secondary) {
        (None, other) | (other, None) => other,
        (Some(primary), Some(secondary)) => {
            // Speculative padding must never evict tiles the primary view actually draws.
            let max_tiles = max_tiles.max(primary.iter().count());
            let mut seen = FxHashSet::default();
            let tiles: Vec<WorldTileCoords> = primary
                .iter()
                .chain(secondary.iter())
                .filter(|coords| seen.insert(*coords))
                .collect();
            Some(ViewRegion::from_tiles(tiles, level, max_tiles))
        }
    }
}

mod anchor;
mod elevation;
mod mercator;
pub(crate) mod mercator_tiles;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use anchor::{
    compute_globe_anchor, eligible_globe_anchor_key, needs_vector_stencil_borders,
    GlobeCoveringAnchor,
};
pub(crate) use elevation::style_elevated_headroom_meters;
use elevation::{nadir_ground_elevation, tile_elevation};
pub use elevation::{ElevationBoundsView, TerrainElevationBridge, TerrainElevationSource};
use mercator::mercator_view_region;
