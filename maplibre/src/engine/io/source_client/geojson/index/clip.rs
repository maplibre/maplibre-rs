//! A feature's geometry cut to the window of the tile it is drawn in.
//!
//! The renderer tessellates and, on the globe, subdivides everything a tile carries, so a
//! polygon left whole would cost each tile it touches as much as the polygon's whole area.

use geo_types::{Coord, Rect};

use super::{simplify, Geometry, Point, Ring};
use crate::coords::clip::{line_within, ring_within};

impl Geometry {
    /// Global pre-clip simplification at `sq_tol`, followed by cutting to `[west, north, east, south]`.
    pub(super) fn simplified_within(
        &self,
        weights: &simplify::GeometryWeights,
        sq_tol: f64,
        bounds: [f64; 4],
    ) -> Self {
        let [west, north, east, south] = bounds;
        let area = Rect::new(Coord { x: west, y: north }, Coord { x: east, y: south });
        let polygons = self
            .polygons
            .iter()
            .enumerate()
            .filter_map(|(poly_idx, rings)| {
                let poly_weights = weights.polygons.get(poly_idx);
                let mut cut = rings.iter().enumerate().map(|(ring_idx, ring)| {
                    let ring_weights = poly_weights
                        .and_then(|pw| pw.get(ring_idx))
                        .map_or(&[][..], Vec::as_slice);
                    let simplified = simplify::filter_by_importance(ring, ring_weights, sq_tol);
                    let clipped = ring_within(&coords(&simplified), area);
                    (clipped.len() >= 4).then(|| points(&clipped))
                });
                // Without its exterior ring a polygon has nothing for its holes to cut into.
                let exterior = cut.next()??;
                Some(std::iter::once(exterior).chain(cut.flatten()).collect())
            })
            .collect();
        let lines = self
            .lines
            .iter()
            .enumerate()
            .flat_map(|(idx, line)| {
                let line_weights = weights.lines.get(idx).map_or(&[][..], Vec::as_slice);
                let simplified = simplify::filter_by_importance(line, line_weights, sq_tol);
                line_within(coords(&simplified), area)
            })
            .map(|run| points(&run))
            .collect();
        let points = self
            .points
            .iter()
            .filter(|point| {
                (west..=east).contains(&point[0]) && (north..=south).contains(&point[1])
            })
            .copied()
            .collect();
        Self {
            points,
            lines,
            polygons,
        }
    }
}

fn coords(ring: &[Point]) -> Vec<Coord<f64>> {
    ring.iter()
        .map(|point| Coord {
            x: point[0],
            y: point[1],
        })
        .collect()
}

fn points(coords: &[Coord<f64>]) -> Ring {
    coords.iter().map(|coord| [coord.x, coord.y]).collect()
}
