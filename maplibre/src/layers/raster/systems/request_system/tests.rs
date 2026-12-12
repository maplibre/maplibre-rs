#![allow(clippy::expect_used)]

use super::*;
use crate::{
    raster::{AvailableRasterLayerData, MissingRasterLayerData, RasterLayerData},
    style::Style,
    tcs::world::World,
};

fn source_results(missing: &str, available: &str) -> (Style, World, WorldTileCoords) {
    let style = serde_json::from_value(serde_json::json!({
        "version":8,
        "sources":{
            "a":{"type":"raster","tiles":["offline://a"],"minzoom":12},
            "b":{"type":"raster","tiles":["offline://b"],"minzoom":10}
        },
        "layers":[{"id":"a","type":"raster","source":"a"},
            {"id":"b","type":"raster","source":"b"}]
    }))
    .expect("style");
    let coords = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let mut world = World::default();
    let mut data = RasterLayersDataComponent::default();
    data.record(RasterLayerData::Available(AvailableRasterLayerData {
        coords,
        source: available.into(),
        image: image::RgbaImage::new(1, 1),
    }));
    data.record(RasterLayerData::Missing(MissingRasterLayerData {
        coords,
        source: missing.into(),
    }));
    world.tiles.spawn_mut(coords).expect("tile").insert(data);
    (style, world, coords)
}

#[test]
fn another_sources_image_and_minzoom_do_not_suppress_missing_source_fallback() {
    let (style, world, coords) = source_results("b", "a");
    assert_eq!(
        wanted_tiles(
            vec![("a".into(), vec![coords]), ("b".into(), vec![coords])],
            Vec::new(),
            &style,
            &world
        ),
        vec![coords, coords, coords.get_parent().expect("parent")],
    );
}

#[test]
fn another_sources_lower_minzoom_does_not_extend_missing_source_fallback() {
    let (style, world, coords) = source_results("a", "b");
    assert_eq!(
        wanted_tiles(
            vec![("a".into(), vec![coords]), ("b".into(), vec![coords])],
            Vec::new(),
            &style,
            &world
        ),
        vec![coords, coords],
    );
}

/// An eye in flight never finishes loading the detail under a terrain tile, so the tile that
/// fills the whole terrain tile must not queue behind that detail.
#[test]
fn a_drape_targets_own_tile_is_requested_before_the_detail_under_it() {
    let (style, world, coords) = source_results("a", "b");
    let target = coords.get_parent().expect("parent");
    assert_eq!(
        wanted_tiles(
            vec![("a".into(), vec![coords]), ("b".into(), vec![coords])],
            vec![target],
            &style,
            &world
        ),
        vec![target, coords, coords],
        "once, from the source whose zoom range holds it, ahead of every wanted tile"
    );
}

#[test]
fn a_stand_in_stays_within_the_levels_its_source_serves() {
    let target = WorldTileCoords::from((9692, 5556, 14_u8.into()));
    assert_eq!(stand_in_tile(target, 0, 18), Some(target));
    assert_eq!(
        stand_in_tile(target, 0, 12),
        Some(WorldTileCoords::from((2423, 1389, 12_u8.into()))),
        "a source that stops above the terrain tile fills it from its deepest level"
    );
    assert_eq!(stand_in_tile(target, 15, 18), None);
}

#[test]
fn non_terrain_raster_requests_coarse_overview_until_ancestor_or_target_loads() {
    let style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": { "ne2": { "type": "raster", "tiles": ["offline://ne2"], "minzoom": 0, "maxzoom": 6 } },
        "layers": [{ "id": "natural_earth", "type": "raster", "source": "ne2" }]
    }))
    .expect("style");
    let mut world = World::default();
    let child_a = WorldTileCoords::from((11, 5, 4_u8.into()));
    let child_b = WorldTileCoords::from((12, 6, 4_u8.into()));
    let expected_coarse = WorldTileCoords::from((1, 0, 1_u8.into()));
    assert_eq!(
        wanted_tiles(
            vec![("ne2".into(), vec![child_a, child_b])],
            Vec::new(),
            &style,
            &world,
        ),
        vec![expected_coarse, child_a, child_b],
    );

    let mut data = RasterLayersDataComponent::default();
    data.record(RasterLayerData::Available(AvailableRasterLayerData {
        coords: expected_coarse,
        source: "ne2".into(),
        image: image::RgbaImage::new(1, 1),
    }));
    world
        .tiles
        .spawn_mut(expected_coarse)
        .expect("coarse")
        .insert(data);
    assert_eq!(
        wanted_tiles(
            vec![("ne2".into(), vec![child_a, child_b])],
            Vec::new(),
            &style,
            &world,
        ),
        vec![child_a, child_b],
    );
}

#[test]
fn multiple_raster_sources_interleave_by_foreground_tile_rank() {
    let style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "a": { "type": "raster", "tiles": ["offline://a"], "minzoom": 10 },
            "b": { "type": "raster", "tiles": ["offline://b"], "minzoom": 10 }
        },
        "layers": [
            { "id": "a", "type": "raster", "source": "a" },
            { "id": "b", "type": "raster", "source": "b" }
        ]
    }))
    .expect("style");
    let world = World::default();
    let t0 = WorldTileCoords::from((100, 100, 10_u8.into()));
    let t1 = WorldTileCoords::from((101, 100, 10_u8.into()));
    let t2 = WorldTileCoords::from((102, 100, 10_u8.into()));
    let b0 = WorldTileCoords::from((200, 200, 10_u8.into()));
    let b1 = WorldTileCoords::from((201, 200, 10_u8.into()));
    let b2 = WorldTileCoords::from((202, 200, 10_u8.into()));
    assert_eq!(
        wanted_tiles(
            vec![
                ("a".into(), vec![t0, t1, t2]),
                ("b".into(), vec![b0, b1, b2])
            ],
            Vec::new(),
            &style,
            &world,
        ),
        vec![t0, b0, t1, b1, t2, b2],
    );
}

#[test]
fn skips_coarse_stand_in_when_complete_finer_children_are_ready() {
    let style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": { "chart": { "type": "raster", "tiles": ["offline://chart"], "minzoom": 0, "maxzoom": 12 } },
        "layers": [{ "id": "chart", "type": "raster", "source": "chart" }]
    }))
    .expect("style");
    let target = WorldTileCoords::from((292, 390, 10_u8.into()));
    let z11_children = target.get_children();
    let z12_first = z11_children[0].get_children()[0];

    let mut world = World::default();
    for child in z11_children {
        let mut data = RasterLayersDataComponent::default();
        data.record(RasterLayerData::Available(AvailableRasterLayerData {
            coords: child,
            source: "chart".into(),
            image: image::RgbaImage::new(1, 1),
        }));
        world.tiles.spawn_mut(child).expect("child").insert(data);
    }

    let wanted = wanted_tiles(
        vec![("chart".into(), vec![z12_first])],
        vec![target],
        &style,
        &world,
    );
    assert_eq!(wanted, vec![z12_first]);
}
