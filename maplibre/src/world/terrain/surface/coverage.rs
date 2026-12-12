//! Which DEM tile stands behind each rendered terrain tile, and the elevations they span.
//!
//! Mirrors GL JS `TerrainCoverageIndex`: the index is rebuilt every frame from the tiles the
//! terrain draws, so elevation queries, ray casts and tile culling all see the same surface.
//!
//! The ground at a point is asked one of two ways. The drawn ground, the triangles the frame
//! draws, is [`DrawnTerrain::ground_at`](crate::terrain::sightline::DrawnTerrain::ground_at):
//! it decides lines of sight, picking and conversion between the screen and the ground. The
//! best loaded DEM, [`TerrainCoverageIndex::loaded_ground_cached`], reads whatever DEM has
//! loaded, inside the view or not: it keeps the camera and the center above the terrain.
//! Between them sits the crate's stitched DEM sample, the height the drawn mesh's vertices
//! take, which the mesh and the flat camera's gestures are built from.

use std::sync::Arc;

use cgmath::InnerSpace;
use rustc_hash::FxHashMap as HashMap;

pub use crate::terrain::PolarPoleElevations;
use crate::{
    coords::{TileCoords, WorldTileCoords, ZoomLevel, EXTENT},
    projection::globe::covering::{TileElevationProvider, TileElevationRange},
    tcs::tiles::Tiles,
    terrain::{dem::dem_tile_coords, source::DemSource, DemTileComponent},
};

/// Metres added around the sampled minimum and maximum so ray casts bracket the surface.
const BRACKET_PADDING_METERS: f64 = 10.0;
/// How finely [`TerrainCoverageIndex::loaded_ground_cached`] reads the loaded DEM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemDetail {
    /// As the terrain tile at this zoom samples it: its DEM tile, or the nearest loaded
    /// ancestor, as GL JS lifts its center by the tile at the integer zoom.
    Tile(u8),
    /// The finest DEM loaded, down to the source's maxzoom.
    Finest,
}

/// Largest tile-local coordinate, keeping samples inside the tile that contains them.
const MAX_TILE_COORD: f64 = EXTENT * (1.0 - 1e-12);

/// Result of sampling the stitched DEM of the rendered tiles at one position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TerrainSample {
    /// Whether a rendered tile contains the position.
    pub covered: bool,
    /// Whether that tile's DEM has loaded, so the elevation is real rather than sea level.
    pub dem_loaded: bool,
    /// Exaggerated elevation in metres, zero while not loaded.
    pub elevation: f64,
}

impl TerrainSample {
    const NOT_COVERED: Self = Self {
        covered: false,
        dem_loaded: false,
        elevation: 0.0,
    };
}

/// Elevation index of the tiles rendered this frame.
#[derive(Clone, Debug, Default)]
pub struct TerrainCoverageIndex {
    /// Zoom levels of the rendered tiles, highest first.
    zooms: Vec<u8>,
    /// Rendered tile to the DEM tile it samples, `None` while that DEM is still loading.
    rendered: HashMap<WorldTileCoords, Option<WorldTileCoords>>,
    /// Interior elevation bounds of every loaded DEM tile, without exaggeration.
    dem_bounds: crate::tcs::pyramid::TilePyramid<(f64, f64)>,
    dem_bounds_sig: u64,
    min_elevation: f64,
    max_elevation: f64,
    exaggeration: f64,
    minzoom: u8,
    maxzoom: u8,
    /// Samples along a DEM tile's side.
    dem_tile_size: u32,
    /// Configured polar cap datum elevations.
    poles: crate::terrain::PolarPoleElevations,
    /// True after in-place DEM bounds sync before `coverage_system` rebuilds `rendered`.
    rendered_stale: bool,
    edges: Arc<HashMap<WorldTileCoords, Arc<surface::EdgeHeights>>>,
    edges_generation: u64,
}

impl TerrainCoverageIndex {
    /// Indexes the rendered tiles against the DEM tiles loaded in `tiles`.
    pub fn build(
        rendered: impl IntoIterator<Item = WorldTileCoords>,
        tiles: &Tiles,
        dem: &DemSource,
    ) -> Self {
        let (dem_sig, _) = dem_bounds::dem_bounds_signature(tiles);
        let bounds = dem_bounds::build_dem_bounds(tiles);
        Self::build_with_dem_bounds(rendered, bounds, dem_sig, dem)
    }

    fn build_with_dem_bounds(
        rendered: impl IntoIterator<Item = WorldTileCoords>,
        bounds: crate::tcs::pyramid::TilePyramid<(f64, f64)>,
        dem_bounds_sig: u64,
        dem: &DemSource,
    ) -> Self {
        let mut index = Self {
            dem_bounds: bounds,
            dem_bounds_sig,
            exaggeration: f64::from(dem.exaggeration),
            minzoom: dem.minzoom,
            maxzoom: dem.maxzoom,
            dem_tile_size: dem.tile_size,
            ..Self::default()
        };
        let (mut min, mut max) = (0.0_f64, 0.0_f64);
        for coords in rendered {
            let zoom = u8::from(coords.z);
            if !index.zooms.contains(&zoom) {
                index.zooms.push(zoom);
            }
            let source = index.loaded_dem_for(coords);
            if let Some((tile_min, tile_max)) = source.and_then(|dem| index.dem_bounds.get(dem)) {
                min = min.min(tile_min * index.exaggeration);
                max = max.max(tile_max * index.exaggeration);
            }
            index.rendered.insert(coords, source);
        }
        index.zooms.sort_unstable_by(|a, b| b.cmp(a));
        index.min_elevation = min - BRACKET_PADDING_METERS;
        index.max_elevation = max + BRACKET_PADDING_METERS;
        index
    }

    /// Updates loaded DEM bounds in place so `center_elevation_system` sees new tiles immediately.
    pub(super) fn sync_dem_bounds_in_place(
        &mut self,
        bounds: crate::tcs::pyramid::TilePyramid<(f64, f64)>,
        dem_bounds_sig: u64,
        dem: &DemSource,
        poles: crate::terrain::PolarPoleElevations,
    ) {
        self.dem_bounds = bounds;
        self.dem_bounds_sig = dem_bounds_sig;
        self.exaggeration = f64::from(dem.exaggeration);
        self.minzoom = dem.minzoom;
        self.maxzoom = dem.maxzoom;
        self.dem_tile_size = dem.tile_size;
        self.poles = poles;
        self.rendered_stale = true;
    }

    /// Whether any tile is rendered.
    pub fn is_empty(&self) -> bool {
        self.rendered.is_empty()
    }

    /// Lowest exaggerated elevation among the rendered tiles, minus the bracket padding.
    pub fn min_elevation(&self) -> f64 {
        self.min_elevation
    }

    /// Highest exaggerated elevation among the rendered tiles, plus the bracket padding.
    pub fn max_elevation(&self) -> f64 {
        self.max_elevation
    }

    /// Elevation multiplier of the terrain.
    pub fn exaggeration(&self) -> f64 {
        self.exaggeration
    }

    /// Configured polar cap datum elevations.
    pub fn poles(&self) -> crate::terrain::PolarPoleElevations {
        self.poles
    }

    /// Number of loaded DEM tiles indexed in `dem_bounds`.
    pub(crate) fn dem_bounds_len(&self) -> usize {
        self.dem_bounds.len()
    }

    fn matches_inputs(
        &self,
        rendered: Option<&crate::coords::ViewRegion>,
        (dem_sig, dem_count): (u64, usize),
        dem: &DemSource,
        poles: crate::terrain::PolarPoleElevations,
    ) -> bool {
        if self.exaggeration.to_bits() != f64::from(dem.exaggeration).to_bits()
            || self.minzoom != dem.minzoom
            || self.maxzoom != dem.maxzoom
            || self.dem_tile_size != dem.tile_size
            || self.poles != poles
            || self.dem_bounds_sig != dem_sig
            || self.dem_bounds.len() != dem_count
        {
            return false;
        }
        let mut rendered_count = 0usize;
        if let Some(region) = rendered {
            for coords in region.iter().filter(|c| c.build_quad_key().is_some()) {
                rendered_count += 1;
                if !self.rendered.contains_key(&coords) {
                    return false;
                }
            }
        }
        rendered_count == self.rendered.len()
    }

    /// Configures the north and south polar cap datum elevations, updating rendered bounds.
    pub fn with_poles(mut self, poles: crate::terrain::PolarPoleElevations) -> Self {
        self.poles = poles;
        if self.rendered.is_empty() {
            return self;
        }
        let mut min = self.min_elevation + BRACKET_PADDING_METERS;
        let mut max = self.max_elevation - BRACKET_PADDING_METERS;
        for coords in self.rendered.keys() {
            let max_row = 1_i32
                .checked_shl(u32::from(u8::from(coords.z)))
                .unwrap_or(1)
                - 1;
            if coords.y == 0 {
                let elev = f64::from(poles.north_meters) * self.exaggeration;
                min = min.min(elev);
                max = max.max(elev);
            }
            if coords.y == max_row {
                let elev = f64::from(poles.south_meters) * self.exaggeration;
                min = min.min(elev);
                max = max.max(elev);
            }
        }
        self.min_elevation = min - BRACKET_PADDING_METERS;
        self.max_elevation = max + BRACKET_PADDING_METERS;
        self
    }

    /// The loaded DEM tile that stands in for `coords`: its own DEM tile or the nearest ancestor.
    pub fn loaded_dem_for(&self, coords: WorldTileCoords) -> Option<WorldTileCoords> {
        let current = dem_tile_coords(coords, self.minzoom, self.maxzoom)?;
        self.dem_bounds
            .nearest_ancestor_or_self(current)
            .map(|(coords, _)| coords)
    }

    /// Exaggerated elevation bounds of a tile, from the loaded DEM that covers it.
    pub fn tile_elevation_range(&self, coords: WorldTileCoords) -> Option<TileElevationRange> {
        let current = dem_tile_coords(coords, self.minzoom, self.maxzoom)?;
        let (_, &(min, max)) = self.dem_bounds.nearest_ancestor_or_self(current)?;
        let mut min_meters = min * self.exaggeration;
        let mut max_meters = max * self.exaggeration;
        let max_row = 1_i32
            .checked_shl(u32::from(u8::from(coords.z)))
            .unwrap_or(1)
            - 1;
        if coords.y == 0 && self.poles.north_meters != 0.0 {
            let pole = f64::from(self.poles.north_meters) * self.exaggeration;
            min_meters = min_meters.min(pole);
            max_meters = max_meters.max(pole);
        }
        if coords.y == max_row && self.poles.south_meters != 0.0 {
            let pole = f64::from(self.poles.south_meters) * self.exaggeration;
            min_meters = min_meters.min(pole);
            max_meters = max_meters.max(pole);
        }
        Some(TileElevationRange {
            min_meters,
            max_meters,
        })
    }

    /// The rendered tiles.
    pub fn rendered_tiles(&self) -> impl Iterator<Item = WorldTileCoords> + '_ {
        self.rendered.keys().copied()
    }

    /// Zoom of the finest rendered tiles.
    pub fn finest_zoom(&self) -> Option<u8> {
        self.zooms.first().copied()
    }

    /// Samples along a DEM tile's side, the finest detail the terrain can have per tile.
    pub fn dem_tile_size(&self) -> u32 {
        self.dem_tile_size.max(1)
    }

    /// The rendered tile containing Mercator coordinates in `0..1`, finest first, as the
    /// stitched sample picks it.
    pub fn rendered_tile_at(&self, mercator_x: f64, mercator_y: f64) -> Option<WorldTileCoords> {
        if !(0.0..1.0).contains(&mercator_y) {
            return None;
        }
        let wrapped_x = mercator_x - mercator_x.floor();
        self.zooms.iter().find_map(|&zoom| {
            let scale = 2_f64.powi(i32::from(zoom));
            let coords = WorldTileCoords {
                x: (wrapped_x * scale).floor() as i32,
                y: (mercator_y * scale).floor() as i32,
                z: ZoomLevel::new(zoom),
            };
            self.rendered.contains_key(&coords).then_some(coords)
        })
    }

    /// Samples the stitched DEM of the rendered tile containing Mercator coordinates in `0..1`.
    pub(crate) fn sample(&self, tiles: &Tiles, mercator_x: f64, mercator_y: f64) -> TerrainSample {
        if !(0.0..1.0).contains(&mercator_y) {
            return TerrainSample::NOT_COVERED;
        }
        self.rendered_tile_at(mercator_x, mercator_y)
            .map_or(TerrainSample::NOT_COVERED, |coords| {
                self.sample_in(tiles, coords, mercator_x, mercator_y)
            })
    }

    /// Samples the DEM behind the rendered tile `coords` at Mercator coordinates in `0..1`, on
    /// or inside its edges: bilinear within the DEM tile, stitched to the neighbours' heights
    /// along the tile's edges. The drawn mesh takes these heights at its vertices and is flat
    /// between them, so away from a vertex the drawn ground can differ from this sample.
    pub(crate) fn sample_in(
        &self,
        tiles: &Tiles,
        coords: WorldTileCoords,
        mercator_x: f64,
        mercator_y: f64,
    ) -> TerrainSample {
        let not_loaded = TerrainSample {
            covered: true,
            dem_loaded: false,
            elevation: 0.0,
        };
        let Some(source) = self.rendered.get(&coords) else {
            return TerrainSample::NOT_COVERED;
        };
        let Some(dem_coords) = source else {
            return not_loaded;
        };
        let Some(DemTileComponent::Loaded(dem)) = tiles.query::<&DemTileComponent>(*dem_coords)
        else {
            return not_loaded;
        };
        // The world copy of `mercator_x` nearest the tile, so its east edge stays on the tile.
        let west = f64::from(coords.x) / 2_f64.powi(i32::from(u8::from(coords.z)));
        let wrapped_x = mercator_x - (mercator_x - west + 0.5).floor();
        let dem_scale = 2_f64.powi(i32::from(u8::from(dem_coords.z)));
        let x = ((wrapped_x * dem_scale - f64::from(dem_coords.x)) * EXTENT).min(MAX_TILE_COORD);
        let y = ((mercator_y * dem_scale - f64::from(dem_coords.y)) * EXTENT).min(MAX_TILE_COORD);
        TerrainSample {
            covered: true,
            dem_loaded: true,
            elevation: self
                .stitched_height(coords, *dem_coords, [wrapped_x, mercator_y], dem)
                .unwrap_or_else(|| dem.elevation_at_tile_coords(x, y))
                * self.exaggeration,
        }
    }

    /// Exaggerated stitched elevation of the rendered tiles at Mercator coordinates, or `None`
    /// where no DEM has loaded.
    pub(crate) fn elevation_at(
        &self,
        tiles: &Tiles,
        mercator_x: f64,
        mercator_y: f64,
    ) -> Option<f64> {
        let sample = self.sample(tiles, mercator_x, mercator_y);
        sample.dem_loaded.then_some(sample.elevation)
    }

    /// Exaggerated elevation at Mercator coordinates in `0..1` from the best loaded DEM, rendered
    /// or not, bilinear within one DEM tile; `None` where nothing covering it has loaded. This
    /// keeps the camera above the ground, including ground the frame does not draw.
    pub fn loaded_ground_cached(
        &self,
        tiles: &Tiles,
        mercator_x: f64,
        mercator_y: f64,
        detail: DemDetail,
    ) -> Option<f64> {
        let zoom = match detail {
            DemDetail::Tile(zoom) => zoom,
            DemDetail::Finest => self.maxzoom.saturating_add(1).min(24),
        };
        if !(0.0..1.0).contains(&mercator_y) {
            return None;
        }
        let wrapped_x = mercator_x - mercator_x.floor();
        let scale = 2_f64.powi(i32::from(zoom));
        let coords = WorldTileCoords {
            x: (wrapped_x * scale).floor() as i32,
            y: (mercator_y * scale).floor() as i32,
            z: ZoomLevel::new(zoom),
        };
        let dem_coords = self.loaded_dem_for(coords)?;
        let DemTileComponent::Loaded(dem) = tiles.query::<&DemTileComponent>(dem_coords)? else {
            return None;
        };
        let dem_scale = 2_f64.powi(i32::from(u8::from(dem_coords.z)));
        let x = ((wrapped_x * dem_scale - f64::from(dem_coords.x)) * EXTENT).min(MAX_TILE_COORD);
        let y = ((mercator_y * dem_scale - f64::from(dem_coords.y)) * EXTENT).min(MAX_TILE_COORD);
        Some(dem.elevation_at_tile_coords(x, y) * self.exaggeration)
    }
}

/// Per-tile culling bounds from the index, with a wide fallback where no DEM has loaded yet.
pub struct IndexedTileElevation<'a> {
    /// Index providing bounds for tiles whose DEM, or an ancestor's, has loaded.
    pub index: &'a TerrainCoverageIndex,
    /// Bounds assumed for tiles without any loaded DEM.
    pub fallback: TileElevationRange,
}

impl TileElevationProvider for IndexedTileElevation<'_> {
    fn elevation_range(&self, tile: TileCoords) -> TileElevationRange {
        let coords = WorldTileCoords {
            x: tile.x as i32,
            y: tile.y as i32,
            z: tile.z,
        };
        self.index
            .tile_elevation_range(coords)
            .unwrap_or(self.fallback)
    }
}

impl crate::render::projection::TerrainElevationSource for TerrainCoverageIndex {
    fn elevation_bounds_view(&self) -> crate::render::projection::ElevationBoundsView<'_> {
        crate::render::projection::ElevationBoundsView {
            dem_bounds: &self.dem_bounds,
            exaggeration: self.exaggeration,
            minzoom: self.minzoom,
            maxzoom: self.maxzoom,
            north_pole_meters: self.poles.north_meters,
            south_pole_meters: self.poles.south_meters,
        }
    }

    fn nadir_ground_elevation(
        &self,
        tiles: &Tiles,
        camera: &crate::projection::globe::camera::GlobeCameraState,
    ) -> f64 {
        let position = camera.camera_position();
        let len = position.magnitude();
        if len > f64::EPSILON {
            let sin_lat = position.y / len;
            let sin_limit = crate::projection::globe::scale::MERCATOR_LATITUDE_LIMIT
                .to_radians()
                .sin();
            if sin_lat > sin_limit {
                return f64::from(self.poles().north_meters) * self.exaggeration();
            }
            if sin_lat < -sin_limit {
                return f64::from(self.poles().south_meters) * self.exaggeration();
            }
        }
        let nadir = crate::projection::globe::unit_sphere_to_lat_lon(position);
        let x = nadir.longitude / 360.0 + 0.5;
        let y = (1.0 - nadir.latitude.to_radians().tan().asinh() / std::f64::consts::PI) * 0.5;
        self.loaded_ground_cached(tiles, x, y, DemDetail::Finest)
            .unwrap_or(0.0)
    }

    fn index_key(&self) -> (u64, u64, usize) {
        (
            self.min_elevation().to_bits(),
            self.max_elevation().to_bits(),
            self.dem_bounds_len(),
        )
    }
}

mod dem_bounds;
pub(crate) use dem_bounds::install_elevation_bridge;
pub use dem_bounds::{coverage_system, sync_dem_bounds_system};
mod polar;
mod prepared;
pub(crate) use prepared::{
    take_or_compute_tight_terrain_region, PreparedTerrainKey, PreparedTerrainRegion,
};

mod surface;
#[cfg(test)]
mod tests;
pub(crate) use surface::{
    draw_order_key_with_resolved, drawn_surface_tiles, EdgeHeights, SurfaceTiles,
};

/// Compares two covering slices as sets so orbit-only reordering never invalidates cached specs
/// or drape retain tracking.
pub(crate) fn same_tile_set(a: &[WorldTileCoords], b: &[WorldTileCoords]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a == b {
        return true;
    }
    a.iter().all(|t| b.contains(t)) && b.iter().all(|t| a.contains(t))
}
