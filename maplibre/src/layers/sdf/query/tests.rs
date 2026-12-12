#![allow(clippy::expect_used, clippy::panic)]
use super::*;
use crate::{
    euclid::{Box2D, Point2D},
    render::resource::OverAlignedVertexBuffer,
    sdf::{Feature, ShaderSymbolVertex, SymbolFeatureData, SymbolLayerData},
};

#[test]
fn a_map_without_placement_returns_no_hits() {
    let world = World::default();
    let style = Style::default();
    assert!(query_rendered_symbols(&world, &style, [0.0, 0.0], None).is_empty());
    assert!(query_rendered_symbols(&world, &style, [f64::NAN, 0.0], None).is_empty());
}

fn coords(x: i32, y: i32, z: u8) -> WorldTileCoords {
    WorldTileCoords {
        x,
        y,
        z: crate::coords::ZoomLevel::from(z),
    }
}

fn style() -> Style {
    serde_json::from_value(serde_json::json!({"version": 8, "sources": {},
        "layers": [
            {"id": "low", "type": "symbol", "source": "s", "source-layer": "places"},
            {"id": "high", "type": "symbol", "source": "s", "source-layer": "places"},
            {"id": "off", "type": "symbol", "source": "s", "source-layer": "places",
             "layout": {"visibility": "none"}}]}))
    .expect("style")
}

fn label(id: u64, sort_key: f32, at: [f32; 2]) -> Feature {
    Feature {
        parts: [None, None, None],
        data: SymbolFeatureData {
            id: Some(id),
            properties: Default::default(),
            sort_key,
            geometry_type: crate::style::filter::GeometryType::Point,
            source_feature_index: None,
        },
        bbox: Box2D::zero(),
        indices: 0..0,
        text_anchor: Point2D::new(at[0], at[1]),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: format!("label {id}"),
        line: None,
    }
}

fn bucket(at: WorldTileCoords, layer: &str, features: Vec<Feature>) -> SymbolLayerData {
    SymbolLayerData {
        atlas: None,
        coords: at,
        source_layer: "places".into(),
        style_layer_id: layer.into(),
        buffer: OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
            Vec::new(),
            Vec::new(),
            0,
        ),
        features,
    }
}

/// A world holding `buckets`, every label placed at the same screen rectangle.
fn placed(buckets: Vec<SymbolLayerData>) -> World {
    let mut world = World::default();
    let mut placed = PlacedSymbols::default();
    let mut by_tile: std::collections::BTreeMap<(i32, i32, u8), Vec<SymbolLayerData>> =
        Default::default();
    for bucket in buckets {
        for feature in 0..bucket.features.len() {
            placed.0.push(PlacedSymbol {
                coords: bucket.coords,
                layer: bucket.style_layer_id.clone(),
                feature,
                rectangles: [Some([100.0, 100.0, 200.0, 140.0]), None],
                glyph_boxes: Vec::new(),
                ground: 0.0,
            });
        }
        let key = (bucket.coords.x, bucket.coords.y, u8::from(bucket.coords.z));
        by_tile.entry(key).or_default().push(bucket);
    }
    for (_, layers) in by_tile {
        let Some(first_layer) = layers.first() else {
            continue;
        };
        let at = first_layer.coords;
        world
            .tiles
            .spawn_mut(at)
            .expect("tile")
            .insert(SymbolLayersDataComponent {
                pending_assets: false,
                layers,
                ..Default::default()
            });
    }
    world.resources.insert(placed);
    world
}

fn ids(found: &[RenderedSymbol]) -> Vec<u64> {
    found.iter().filter_map(|symbol| symbol.id).collect()
}

const HERE: QueryGeometry = QueryGeometry::Point([150.0, 120.0]);

#[test]
fn results_run_from_the_topmost_style_layer_and_by_descending_sort_key_within_one() {
    let at = coords(0, 0, 0);
    let world = placed(vec![
        bucket(
            at,
            "low",
            vec![label(1, 1.0, [0.0, 0.0]), label(2, 5.0, [0.0, 0.0])],
        ),
        bucket(at, "high", vec![label(3, 0.0, [0.0, 0.0])]),
    ]);
    let found =
        query_rendered_symbols_in(&world, &style(), HERE, &QueryOptions::default()).expect("query");
    assert_eq!(
        ids(&found),
        [3, 2, 1],
        "high layer first, then the larger sort key"
    );
}

#[test]
fn hidden_layers_and_unloaded_tiles_are_not_queryable() {
    let world = placed(vec![bucket(
        coords(0, 0, 0),
        "off",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    let found =
        query_rendered_symbols_in(&world, &style(), HERE, &QueryOptions::default()).expect("query");
    assert!(found.is_empty(), "the layer is switched off");

    let mut world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    world.tiles.remove(coords(0, 0, 0));
    let found =
        query_rendered_symbols_in(&world, &style(), HERE, &QueryOptions::default()).expect("query");
    assert!(
        found.is_empty(),
        "a placement whose tile was evicted is skipped"
    );
}

#[test]
fn coordinates_are_normalized_into_one_world() {
    // The tile store holds canonical tiles only, so a wrapped view reads the same records; the
    // reported longitude must therefore stay inside one world however far east the tile lies.
    let far_east = coords(3, 1, 2);
    let world = placed(vec![bucket(
        far_east,
        "low",
        vec![label(1, 0.0, [2048.0, 2048.0])],
    )]);
    let found = query_rendered_symbols_in(&world, &style(), HERE, &QueryOptions::default())
        .expect("query")
        .remove(0);
    assert!(
        (found.coordinates[0] - (-45.0)).abs() < 1e-9,
        "{:?}",
        found.coordinates
    );
    assert!((-180.0..180.0).contains(&found.coordinates[0]));
    assert!(found.coordinates[1].abs() < 90.0);
}

#[test]
fn boxes_enclosing_crossing_or_touching_only_the_second_rectangle_all_find_the_label() {
    let world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    let query = |min: [f64; 2], max: [f64; 2]| {
        query_rendered_symbols_in(
            &world,
            &style(),
            QueryGeometry::Box { min, max },
            &QueryOptions::default(),
        )
        .expect("query")
        .len()
    };
    // The label rectangle is x 100..200, y 100..140.
    assert_eq!(
        query([0.0, 0.0], [400.0, 400.0]),
        1,
        "a box enclosing the label"
    );
    assert_eq!(
        query([150.0, 0.0], [160.0, 400.0]),
        1,
        "a strip crossing with no corner inside"
    );
    assert_eq!(
        query([0.0, 120.0], [400.0, 125.0]),
        1,
        "a band crossing the label"
    );
    assert_eq!(
        query([0.0, 0.0], [99.0, 400.0]),
        0,
        "a box entirely to the left"
    );
    assert_eq!(
        query([201.0, 0.0], [400.0, 400.0]),
        0,
        "a box entirely to the right"
    );
}

#[test]
fn only_the_second_rectangle_of_a_symbol_can_be_the_one_hit() {
    let mut world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    world.resources.insert(PlacedSymbols(vec![PlacedSymbol {
        coords: coords(0, 0, 0),
        layer: "low".into(),
        feature: 0,
        rectangles: [None, Some([300.0, 300.0, 340.0, 320.0])],
        glyph_boxes: Vec::new(),
        ground: 0.0,
    }]));
    let at = |point: [f64; 2]| {
        query_rendered_symbols_in(
            &world,
            &style(),
            QueryGeometry::Point(point),
            &QueryOptions::default(),
        )
        .expect("query")
        .len()
    };
    assert_eq!(at([310.0, 310.0]), 1);
    assert_eq!(at([150.0, 120.0]), 0);
}

#[test]
fn a_filter_selects_by_property_and_id_and_an_empty_layer_list_selects_nothing() {
    let mut rank_two = label(2, 0.0, [0.0, 0.0]);
    std::sync::Arc::make_mut(&mut rank_two.data.properties)
        .insert("rank".into(), crate::style::expression::Value::Number(2.0));
    let mut rank_nine = label(9, 0.0, [0.0, 0.0]);
    std::sync::Arc::make_mut(&mut rank_nine.data.properties)
        .insert("rank".into(), crate::style::expression::Value::Number(9.0));
    let world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![rank_two, rank_nine],
    )]);
    let with = |options: QueryOptions| {
        ids(&query_rendered_symbols_in(&world, &style(), HERE, &options).expect("query"))
    };
    let filtered = |filter: serde_json::Value| QueryOptions {
        layers: None,
        filter: Some(filter),
    };
    assert_eq!(
        with(filtered(serde_json::json!([">", ["get", "rank"], 5]))),
        [9]
    );
    assert_eq!(with(filtered(serde_json::json!(["==", "rank", 2]))), [2]);
    assert_eq!(with(filtered(serde_json::json!(["==", "$id", 9]))), [9]);
    assert!(with(filtered(serde_json::json!(["==", "$id", 5]))).is_empty());
    assert_eq!(
        with(QueryOptions {
            layers: Some(Vec::new()),
            filter: None
        }),
        Vec::<u64>::new(),
        "an empty layer list matches no layer"
    );
}

#[test]
fn a_box_overlapping_only_the_edge_of_a_label_still_finds_it() {
    let world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    let edge = QueryGeometry::Box {
        min: [190.0, 130.0],
        max: [260.0, 200.0],
    };
    let miss = QueryGeometry::Box {
        min: [201.0, 141.0],
        max: [260.0, 200.0],
    };
    let query = |geometry| {
        query_rendered_symbols_in(&world, &style(), geometry, &QueryOptions::default())
            .expect("query")
            .len()
    };
    assert_eq!(query(edge), 1);
    assert_eq!(query(miss), 0);
}

#[test]
fn a_line_label_is_hit_on_its_glyphs_and_not_in_the_gap_between_them() {
    let mut world = placed(vec![bucket(
        coords(0, 0, 0),
        "low",
        vec![label(1, 0.0, [0.0, 0.0])],
    )]);
    world.resources.insert(PlacedSymbols(vec![PlacedSymbol {
        coords: coords(0, 0, 0),
        layer: "low".into(),
        feature: 0,
        // The box around the whole curved text spans the gap; only the glyphs count.
        rectangles: [Some([100.0, 100.0, 300.0, 200.0]), None],
        glyph_boxes: vec![[100.0, 100.0, 130.0, 130.0], [270.0, 170.0, 300.0, 200.0]],
        ground: 0.0,
    }]));
    let at = |point: [f64; 2]| {
        query_rendered_symbols_in(
            &world,
            &style(),
            QueryGeometry::Point(point),
            &QueryOptions::default(),
        )
        .expect("query")
        .len()
    };
    assert_eq!(at([115.0, 115.0]), 1, "on the first glyph");
    assert_eq!(at([285.0, 185.0]), 1, "on the last glyph");
    assert_eq!(at([200.0, 150.0]), 0, "in the gap under the curve");
}

#[test]
fn labels_that_may_overlap_come_in_the_order_drawn_on_the_rotated_screen() {
    let style: Style = serde_json::from_value(serde_json::json!({"version": 8, "sources": {},
        "layers": [{"id": "overlap", "type": "symbol", "source": "s", "source-layer": "places",
            "layout": {"text-allow-overlap": true}}]}))
    .expect("style");
    let tile = coords(0, 0, 0);
    let labels = || {
        vec![
            label(1, 0.0, [0.0, 0.0]),
            label(2, 0.0, [100.0, 0.0]),
            label(3, 0.0, [0.0, 100.0]),
        ]
    };
    let screen = QueryGeometry::Box {
        min: [0.0, 0.0],
        max: [512.0, 512.0],
    };
    // Unrotated, the lowest label is drawn last and found first; of the two level ones the
    // earlier feature is drawn last.
    let mut world = placed(vec![bucket(tile, "overlap", labels())]);
    let found =
        query_rendered_symbols_in(&world, &style, screen, &QueryOptions::default()).expect("query");
    assert_eq!(ids(&found), [3, 1, 2]);
    // Turned a quarter, height runs along the tile's x axis.
    world
        .resources
        .insert(PlacementBearing(std::f64::consts::FRAC_PI_2));
    let found =
        query_rendered_symbols_in(&world, &style, screen, &QueryOptions::default()).expect("query");
    assert_eq!(ids(&found), [1, 3, 2]);
}

#[test]
fn query_rendered_symbols_resolves_pruned_properties_and_filters_from_geometry_index() {
    use std::sync::Arc;

    use crate::{
        io::geometry_index::{ExactGeometry, IndexedGeometry, TileIndex},
        style::expression::{FeatureProperties, Value, FEATURE_STATE_PREFIX},
    };

    let style = style();
    let tile = coords(0, 0, 0);
    let mut pruned_props = FeatureProperties::default();
    pruned_props.insert(format!("{FEATURE_STATE_PREFIX}hover"), Value::Bool(true));

    let mut feat = label(99, 0.0, [100.0, 100.0]);
    feat.data.properties = Arc::new(pruned_props);
    feat.data.source_feature_index = Some(5);

    let mut world = placed(vec![bucket(tile, "low", vec![feat])]);

    let mut full_props = FeatureProperties::default();
    full_props.insert("name".into(), Value::String("Zürich".into()));
    full_props.insert("class".into(), Value::String("city".into()));
    world.tiles.geometry_index.index_tile(
        &tile,
        Some("s".to_owned()),
        TileIndex::Linear {
            list: vec![IndexedGeometry {
                bounds: rstar::AABB::from_point(geo_types::Point::new(100.0, 100.0)),
                exact: ExactGeometry::Point(geo_types::Point::new(100.0, 100.0)),
                properties: Arc::new(full_props),
                source_layer: Arc::from("places"),
                id: Some(99),
                feature_index: 5,
            }],
        },
    );

    let options = QueryOptions {
        layers: None,
        filter: Some(serde_json::json!(["==", ["get", "class"], "city"])),
    };
    let found = query_rendered_symbols_in(
        &world,
        &style,
        QueryGeometry::Point([150.0, 120.0]),
        &options,
    )
    .expect("query succeeds");
    let [first] = found.as_slice() else {
        panic!("expected 1 rendered symbol, got {}", found.len());
    };
    assert_eq!(
        first.properties.get("name"),
        Some(&serde_json::json!("Zürich"))
    );
    assert_eq!(
        first.properties.get("class"),
        Some(&serde_json::json!("city"))
    );
    assert_eq!(first.state.get("hover"), Some(&serde_json::json!(true)));
}
