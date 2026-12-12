//! How high the ground is at a place, as the map knows it: for picking, standing markers on
//! the ground and keeping cameras above it.

use crate::{
    context::MapContext,
    coords::{LatLon, WorldCoords, Zoom, TILE_SIZE},
    projection::body::Body,
    terrain::{
        coverage::TerrainCoverageIndex,
        sightline::{DrawnTerrain, TerrainUnknown},
        DemDetail,
    },
};

impl MapContext {
    /// Sets the ground heights in metres, above the datum, at `90° N` and `90° S`, where the polar
    /// caps close the globe past `±85.0511°`; both `0` until set.
    pub fn set_polar_pole_elevations(&mut self, poles: crate::terrain::PolarPoleElevations) {
        self.world.resources.insert(poles);
        crate::render::frame_signals::mark_dirty(&mut self.world);
    }

    /// Ground height in metres at a location from the finest DEM tile loaded so far, drawn or
    /// not; `None` without terrain or before any tile covering the location has arrived. The
    /// answer improves as finer tiles load, so read it again rather than keeping it. Past
    /// `±85.0511°` it is the ground the polar cap draws.
    pub fn loaded_ground_cached(&self, position: LatLon) -> Option<f64> {
        let index = self.world.resources.get::<TerrainCoverageIndex>()?;
        if position.latitude.abs() > crate::projection::globe::scale::MERCATOR_LATITUDE_LIMIT {
            return index.polar_ground_cached(
                &self.world.tiles,
                position,
                (DemDetail::Finest, self.view_state.body()),
            );
        }
        let mercator = WorldCoords::from_lat_lon(position, Zoom::new(0.0));
        index.loaded_ground_cached(
            &self.world.tiles,
            mercator.x / TILE_SIZE,
            mercator.y / TILE_SIZE,
            DemDetail::Finest,
        )
    }

    /// Height of the ground the last frame drew at a location, for converting between the
    /// screen and the ground: `Ok(None)` without terrain or outside the drawn tiles, and
    /// [`TerrainUnknown`] over a drawn tile whose DEM has not loaded. A DEM loaded elsewhere
    /// in the cache does not stand in for it.
    pub fn drawn_ground_cached(&self, position: LatLon) -> Result<Option<f64>, TerrainUnknown> {
        self.drawn_terrain(self.view_state.body())
            .map_or(Ok(None), |terrain| terrain.ground_at(position))
    }

    /// The terrain the last frame drew, for following lines of sight across it with
    /// [`target_view`](crate::terrain::sightline::target_view); `None` without terrain or
    /// before any of it is drawn. `body` is the camera's
    /// ([`GlobeCameraState::body`](crate::projection::globe::camera::GlobeCameraState::body)).
    pub fn drawn_terrain(&self, body: Body) -> Option<DrawnTerrain<'_>> {
        let index = self
            .world
            .resources
            .get::<TerrainCoverageIndex>()
            .filter(|index| !index.is_empty())?;
        Some(DrawnTerrain {
            index,
            tiles: &self.world.tiles,
            body,
        })
    }
}
