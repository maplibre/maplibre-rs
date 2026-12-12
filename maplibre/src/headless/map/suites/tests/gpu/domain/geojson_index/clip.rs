#![allow(clippy::expect_used, clippy::panic)]
use geozero::mvt::{tile::GeomType, Message, Tile};
use serde_json::json;

use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::source_client::geojson::index::{GeoJsonIndex, EXTENT},
    style::source::GeoJsonSource,
};

const BUFFER: i32 = 128;

fn tile(z: u8, x: i32, y: i32) -> WorldTileCoords {
    WorldTileCoords {
        x,
        y,
        z: ZoomLevel::from(z),
    }
}

fn index(geometry: serde_json::Value) -> GeoJsonIndex {
    let source: GeoJsonSource = serde_json::from_value(json!({"data": geometry})).expect("source");
    GeoJsonIndex::from_value(&geometry, &source).expect("indexes")
}

/// A box from `west`,`south` to `east`,`north` in degrees.
fn rectangle(west: f64, south: f64, east: f64, north: f64) -> serde_json::Value {
    json!({"type": "Polygon", "coordinates": [[
        [west, south], [east, south], [east, north], [west, north], [west, south]]]})
}

/// The rings of the tile's polygon features, in tile units.
fn rings(bytes: &[u8]) -> Vec<Vec<(i32, i32)>> {
    let zigzag = |value: u32| ((value >> 1) as i32) ^ -((value & 1) as i32);
    let layer = Tile::decode(bytes).expect("tile").layers.remove(0);
    let mut rings = Vec::new();
    let mut cursor = (0, 0);
    for feature in &layer.features {
        assert_eq!(feature.r#type, Some(GeomType::Polygon as i32));
        let mut commands = feature.geometry.iter().copied();
        while let Some(command) = commands.next() {
            let (id, count) = (command & 7, command >> 3);
            if id == 1 {
                rings.push(Vec::new());
            }
            for _ in 0..if id == 7 { 0 } else { count } {
                let dx = zigzag(commands.next().expect("dx"));
                let dy = zigzag(commands.next().expect("dy"));
                cursor = (cursor.0 + dx, cursor.1 + dy);
                rings.last_mut().expect("ring").push(cursor);
            }
        }
    }
    rings
}

#[test]
fn a_tile_inside_a_large_polygon_carries_only_its_own_square() {
    let index = index(rectangle(-170.0, -80.0, 170.0, 80.0));
    let rings = rings(&index.tile(tile(4, 5, 6)));
    assert_eq!(rings.len(), 1, "one ring: {rings:?}");
    let edge = BUFFER;
    let far = EXTENT as i32 + edge;
    let mut corners = rings[0].clone();
    corners.sort_unstable();
    assert_eq!(
        corners,
        [(-edge, -edge), (-edge, far), (far, -edge), (far, far)],
        "the ring is the tile and its buffer"
    );
}

#[test]
fn a_cut_polygon_keeps_its_pole_edges_where_the_globe_extends_them() {
    let index = index(rectangle(-170.0, -89.0, 170.0, 89.0));
    let extent = EXTENT as i32;
    let north = rings(&index.tile(tile(2, 1, 0)));
    assert!(
        north[0]
            .windows(2)
            .any(|edge| edge[0].1 == 0 && edge[1].1 == 0),
        "the clamped northern edge lies on the top row's top edge: {north:?}"
    );
    let south = rings(&index.tile(tile(2, 1, 3)));
    assert!(
        south[0]
            .windows(2)
            .any(|edge| edge[0].1 == extent && edge[1].1 == extent),
        "the clamped southern edge lies on the bottom row's bottom edge: {south:?}"
    );
}

#[test]
fn a_polygon_left_outside_the_tile_window_is_not_encoded() {
    // The polygon's bounds reach the tile, its area does not.
    let index = index(json!({"type": "Polygon", "coordinates": [[
        [-170.0, -80.0], [170.0, -80.0], [-170.0, 80.0], [-170.0, -80.0]]]}));
    assert!(rings(&index.tile(tile(3, 7, 1))).is_empty());
}

#[cfg(feature = "headless")]
#[test]
fn a_tile_inside_a_large_polygon_tessellates_to_its_own_area_on_the_globe() {
    let index = index(rectangle(-170.0, -80.0, 170.0, 80.0));
    let style: crate::style::Style = serde_json::from_value(json!({"version": 8,
        "sources": {}, "layers": [{"id": "land", "type": "fill", "source-layer": "_geojson",
            "paint": {"fill-color": "#ff0000"}}]}))
    .expect("style");
    let layers = crate::headless::map::process_tile_layers(
        &index.tile(tile(4, 5, 6)),
        &style.layers[0],
        tile(4, 5, 6),
        crate::projection::ProjectionType::VerticalPerspective,
    )
    .expect("tessellates");
    let indices: usize = layers
        .vector
        .iter()
        .map(|layer| layer.buffer.usable_indices as usize)
        .sum();
    // The buffered tile meets ten subdivision cells per side. Each of the square's two
    // triangles cuts a cell into a polygon of at most five corners, three triangles.
    assert!(
        (1..=10 * 10 * 2 * 3 * 3).contains(&indices),
        "{indices} indices for one tile's square"
    );
}

fn line_coords(bytes: &[u8]) -> Vec<Vec<(i32, i32)>> {
    let zigzag = |value: u32| ((value >> 1) as i32) ^ -((value & 1) as i32);
    let mut tile = Tile::decode(bytes).expect("tile");
    let Some(layer) = tile.layers.pop() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let mut cursor = (0, 0);
    for feature in &layer.features {
        assert_eq!(feature.r#type, Some(GeomType::Linestring as i32));
        let mut commands = feature.geometry.iter().copied();
        while let Some(command) = commands.next() {
            let (id, count) = (command & 7, command >> 3);
            if id == 1 {
                lines.push(Vec::new());
            }
            for _ in 0..count {
                let dx = zigzag(commands.next().expect("dx"));
                let dy = zigzag(commands.next().expect("dy"));
                cursor = (cursor.0 + dx, cursor.1 + dy);
                lines.last_mut().expect("line").push(cursor);
            }
        }
    }
    lines
}

fn y_at_vertical_seam(lines: &[Vec<(i32, i32)>], seam_x: i32) -> Option<f64> {
    for line in lines {
        for pair in line.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            let crosses = (x0 <= seam_x && seam_x <= x1) || (x1 <= seam_x && seam_x <= x0);
            if crosses && x0 != x1 {
                let t = f64::from(seam_x - x0) / f64::from(x1 - x0);
                return Some(f64::from(y0) + t * f64::from(y1 - y0));
            }
        }
    }
    None
}

#[test]
fn great_circle_line_matches_across_shared_tile_seams() {
    let arc: Vec<[f64; 2]> = (0..=48)
        .map(|i| {
            let t = f64::from(i) / 48.0;
            let lon = -120.1322 + (-74.1687 + 120.1322) * t;
            let lat = 39.1803 + (40.6895 - 39.1803) * t + 4.2 * (std::f64::consts::PI * t).sin();
            [lon, lat]
        })
        .collect();
    let index = index(json!({"type": "LineString", "coordinates": arc}));
    let extent = EXTENT as i32;
    for (z, left_x, y) in [(2, 0, 1), (3, 1, 2), (4, 3, 5)] {
        let left = line_coords(&index.tile(tile(z, left_x, y)));
        let right = line_coords(&index.tile(tile(z, left_x + 1, y)));
        let left_y = y_at_vertical_seam(&left, extent);
        let right_y = y_at_vertical_seam(&right, 0);
        assert!(
            left_y
                .zip(right_y)
                .is_some_and(|(left_y, right_y)| (left_y - right_y).abs() <= 1.5),
            "seam mismatch at z={z}: left_y={left_y:?} vs right_y={right_y:?} \
             in {left:?} and {right:?}"
        );
    }
}
