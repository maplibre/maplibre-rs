//! The ground past the Web Mercator world's last rows, where the polar caps close the globe.

use super::{DemDetail, TerrainCoverageIndex};
use crate::{
    coords::LatLon,
    projection::{body::Body, globe::scale::MERCATOR_LATITUDE_LIMIT},
    tcs::tiles::Tiles,
    terrain::mesh::polar_cap_rings_around,
};

/// The Mercator `y` of the south edge row, the last a loaded sample can be read at.
const SOUTH_EDGE_Y: f64 = 1.0 - f64::EPSILON;

impl TerrainCoverageIndex {
    /// Height of the pole datum as the cap draws it, exaggerated, in metres.
    pub fn pole_elevation(&self, north: bool) -> f64 {
        let meters = if north {
            self.poles.north_meters
        } else {
            self.poles.south_meters
        };
        f64::from(meters) * self.exaggeration
    }

    /// The ground at a `location` past `±85.0511°` as the polar cap draws it on `body`: the
    /// edge row's height at its longitude eased toward the pole datum, on the flat triangles
    /// between the cap's rings, which sag below the sphere between them. `None` where the cap
    /// still follows the edge row and the edge row's DEM has not loaded at `detail`, and for a
    /// location inside the Mercator world.
    pub fn polar_ground_cached(
        &self,
        tiles: &Tiles,
        location: LatLon,
        (detail, body): (DemDetail, Body),
    ) -> Option<f64> {
        if location.latitude.abs() <= MERCATOR_LATITUDE_LIMIT {
            return None;
        }
        let north = location.latitude > 0.0;
        let colatitude = (90.0 - location.latitude.abs()).to_radians();
        let [outer, inner] = polar_cap_rings_around(north, colatitude);
        let pole = self.pole_elevation(north);
        let edge = if outer.1 >= 1.0 {
            pole
        } else {
            let x = (location.longitude + 180.0) / 360.0;
            let y = if north { 0.0 } else { SOUTH_EDGE_Y };
            self.loaded_ground_cached(tiles, x, y, detail)?
        };
        let height = |blend: f64| edge + (pole - edge) * blend;
        Some(on_chord(
            colatitude,
            [(outer.0, height(outer.1)), (inner.0, height(inner.1))],
            body.radius_meters,
        ))
    }
}

/// Height above the sphere of `radius` where the line from its center at `colatitude` meets
/// the chord between two points of one meridian, each a colatitude and a height.
fn on_chord(colatitude: f64, ends: [(f64, f64); 2], radius: f64) -> f64 {
    let [a, b] = ends.map(|(theta, height)| {
        let r = radius + height;
        (r * theta.sin(), r * theta.cos())
    });
    let along = (b.0 - a.0, b.1 - a.1);
    let up = (colatitude.sin(), colatitude.cos());
    let across = up.0 * along.1 - up.1 * along.0;
    if across.abs() < f64::EPSILON {
        return ends[1].1;
    }
    (a.0 * along.1 - a.1 * along.0) / across - radius
}

#[cfg(test)]
mod tests;
