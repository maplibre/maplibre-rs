#![allow(clippy::expect_used, clippy::panic)]
use std::sync::Arc;

use serde_json::{json, Value};

use super::{GeoJsonDiff, SourceUpdateError};
use crate::style::{
    source::{GeoJsonData, Source},
    Style,
};

fn style(source: Value) -> Style {
    serde_json::from_value(json!({"version": 8,
        "sources": {"places": source, "roads": {"type": "vector", "tiles": ["t/{z}/{x}/{y}"]}},
        "layers": []}))
    .expect("style")
}

fn collection(features: Value) -> Value {
    json!({"type": "FeatureCollection", "features": features})
}

fn point(id: Value, name: &str, at: [f64; 2]) -> Value {
    json!({"type": "Feature", "id": id, "properties": {"name": name},
        "geometry": {"type": "Point", "coordinates": at}})
}

fn data(style: &Style) -> Value {
    let Some(Source::GeoJson(source)) = style.sources.get("places") else {
        panic!("geojson source");
    };
    let GeoJsonData::Inline(document) = &source.data else {
        panic!("inline data");
    };
    document.as_ref().clone()
}

fn generation(style: &Style) -> u64 {
    let Some(Source::GeoJson(source)) = style.sources.get("places") else {
        panic!("geojson source");
    };
    source.generation
}

fn names(style: &Style) -> Vec<String> {
    data(style)["features"]
        .as_array()
        .expect("features")
        .iter()
        .map(|feature| {
            feature["properties"]["name"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

fn diff(value: Value) -> GeoJsonDiff {
    serde_json::from_value(value).expect("diff")
}

fn base() -> Style {
    style(json!({"type": "geojson", "data": collection(json!([
        point(json!(1), "one", [0.0, 0.0]),
        point(json!(2), "two", [1.0, 1.0])]))}))
}

#[test]
fn set_data_replaces_the_document_and_bumps_the_generation() {
    let mut style = base();
    let mut seen = vec![generation(&style)];
    let replacement = collection(json!([point(json!(9), "nine", [5.0, 5.0])]));
    style
        .set_geojson_data("places", GeoJsonData::Inline(Arc::new(replacement.clone())))
        .expect("set data");
    assert_eq!(data(&style), replacement);
    seen.push(generation(&style));
    style
        .set_geojson_data(
            "places",
            GeoJsonData::Url("https://data.invalid/a.json".into()),
        )
        .expect("switch to a URL");
    seen.push(generation(&style));
    let unique: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(
        unique.len(),
        3,
        "every version of the data has its own generation"
    );
}

#[test]
fn invalid_data_is_rejected_and_the_source_keeps_what_it_had() {
    let mut style = base();
    let (before, before_generation) = (data(&style), generation(&style));
    let bad = collection(json!([{"type": "Feature",
        "geometry": {"type": "Point", "coordinates": "nowhere"}}]));
    let error = style
        .set_geojson_data("places", GeoJsonData::Inline(Arc::new(bad)))
        .expect_err("invalid geometry");
    assert!(matches!(error, SourceUpdateError::Invalid { .. }));
    assert_eq!(
        (data(&style), generation(&style)),
        (before, before_generation)
    );
}

#[test]
fn only_geojson_sources_can_be_updated() {
    let mut style = base();
    let empty = GeoJsonData::Inline(Arc::new(collection(json!([]))));
    assert!(matches!(
        style.set_geojson_data("missing", empty.clone()),
        Err(SourceUpdateError::UnknownSource { .. })
    ));
    assert!(matches!(
        style.set_geojson_data("roads", empty),
        Err(SourceUpdateError::NotGeoJson { .. })
    ));
}

#[test]
fn a_diff_adds_replaces_updates_and_removes_features_by_id() {
    let mut style = base();
    let before_generation = generation(&style);
    style
        .update_geojson_data(
            "places",
            &diff(json!({
                "remove": [1],
                "add": [point(json!(3), "three", [2.0, 2.0]), point(json!(2), "deux", [1.0, 1.0])],
                "update": [{"id": 3, "addOrUpdateProperties": [{"key": "size", "value": 4}],
                            "removeProperties": ["name"]}]
            })),
        )
        .expect("diff applies");
    let features = data(&style)["features"].clone();
    assert_eq!(features.as_array().expect("features").len(), 2);
    assert_eq!(
        features[0]["properties"]["name"], "deux",
        "same id is replaced in place"
    );
    assert_eq!(features[1]["properties"], json!({"size": 4}));
    assert_ne!(generation(&style), before_generation);
}

#[test]
fn a_diff_can_move_a_feature_and_clear_everything() {
    let mut style = base();
    style
        .update_geojson_data(
            "places",
            &diff(json!({"update": [{"id": 1,
                "newGeometry": {"type": "Point", "coordinates": [7.0, 7.0]},
                "removeAllProperties": true}]})),
        )
        .expect("move");
    let moved = data(&style)["features"][0].clone();
    assert_eq!(moved["geometry"]["coordinates"], json!([7.0, 7.0]));
    assert_eq!(moved["properties"], json!({}));
    style
        .update_geojson_data("places", &diff(json!({"removeAll": true})))
        .expect("clear");
    assert!(names(&style).is_empty());
}

#[test]
fn promoted_properties_identify_features_for_a_diff() {
    let mut style = style(json!({"type": "geojson", "promoteId": "code",
        "data": collection(json!([{"type": "Feature", "properties": {"code": "a", "name": "A"},
            "geometry": {"type": "Point", "coordinates": [0.0, 0.0]}}]))}));
    style
        .update_geojson_data(
            "places",
            &diff(json!({"update": [{"id": "a",
                "addOrUpdateProperties": [{"key": "name", "value": "Alpha"}]}]})),
        )
        .expect("update by promoted id");
    assert_eq!(names(&style), ["Alpha"]);
}

#[test]
fn invalid_diffs_change_nothing() {
    let mut style = base();
    let (before, before_generation) = (data(&style), generation(&style));
    for bad in [
        json!({"add": [{"type": "Feature", "properties": {},
            "geometry": {"type": "Point", "coordinates": [0, 0]}}]}),
        json!({"update": [{"id": 99}]}),
        json!({"remove": [1], "add": [{"type": "Feature", "id": 5,
            "geometry": {"type": "Point", "coordinates": false}}]}),
    ] {
        style
            .update_geojson_data("places", &diff(bad))
            .expect_err("rejected");
        assert_eq!(
            (data(&style), generation(&style)),
            (before.clone(), before_generation)
        );
    }
}

#[test]
fn feature_diffs_need_inline_data() {
    let mut style = style(json!({"type": "geojson", "data": "https://data.invalid/a.json"}));
    assert!(matches!(
        style.update_geojson_data("places", &diff(json!({"removeAll": true}))),
        Err(SourceUpdateError::NotInline { .. })
    ));
}

#[test]
fn dynamic_circle_detection_checks_layer_and_source_invariants() {
    let eligible: Style = serde_json::from_value(json!({
        "version": 8,
        "sources": {
            "sensors": {"type": "geojson", "data": collection(json!([]))}
        },
        "layers": [{
            "id": "pulses",
            "type": "circle",
            "source": "sensors",
            "paint": {
                "circle-radius": ["interpolate", ["linear"], ["coalesce", ["get", "load"], 0.5], 0, 4, 1, 13],
                "circle-color": ["interpolate", ["linear"], ["coalesce", ["get", "load"], 0.5], 0, "#22d3ee", 1, "#f43f5e"],
                "circle-opacity": 0.88,
                "circle-stroke-width": 1,
                "circle-stroke-color": "#f8fafc"
            }
        }]
    }))
    .expect("eligible style");
    assert!(super::dynamic_points::uses_dynamic_circle_metadata(
        &eligible,
        &eligible.layers[0]
    ));

    let with_symbol: Style = serde_json::from_value(json!({
        "version": 8,
        "sources": {
            "sensors": {"type": "geojson", "data": collection(json!([]))}
        },
        "layers": [
            {"id": "pulses", "type": "circle", "source": "sensors", "paint": {"circle-radius": ["get", "load"]}},
            {"id": "labels", "type": "symbol", "source": "sensors"}
        ]
    }))
    .expect("mixed style");
    assert!(!super::dynamic_points::uses_dynamic_circle_metadata(
        &with_symbol,
        &with_symbol.layers[0]
    ));
}

#[test]
fn stationary_point_bytes_update_skips_generation_and_flushes_cleanly() {
    let mut s: Style = serde_json::from_value(json!({
        "version": 8,
        "sources": {
            "places": {
                "type": "geojson",
                "data": collection(json!([
                    {"type": "Feature", "id": 1, "properties": {"load": 0.1}, "geometry": {"type": "Point", "coordinates": [-122.4, 37.7]}},
                    {"type": "Feature", "id": 2, "properties": {"load": 0.2}, "geometry": {"type": "Point", "coordinates": [-122.3, 37.8]}}
                ]))
            }
        },
        "layers": [{
            "id": "pulses",
            "type": "circle",
            "source": "places",
            "paint": {"circle-radius": ["get", "load"], "circle-color": "#22d3ee"}
        }]
    }))
    .expect("style");
    let mut world = crate::tcs::world::World::default();
    let gen_before = generation(&s);
    let rev_before = s.revision();

    let next_bytes = serde_json::to_vec(&collection(json!([
        {"type": "Feature", "id": 1, "properties": {"load": 0.85}, "geometry": {"type": "Point", "coordinates": [-122.4, 37.7]}},
        {"type": "Feature", "id": 2, "properties": {"load": 0.45}, "geometry": {"type": "Point", "coordinates": [-122.3, 37.8]}}
    ])))
    .expect("json bytes");

    assert!(super::dynamic_points::try_apply_stationary_bytes(
        &s,
        &mut world,
        "places",
        std::borrow::Cow::Borrowed(&next_bytes),
    )
    .is_ok());
    assert_eq!(generation(&s), gen_before);
    assert_eq!(s.revision(), rev_before);

    let deferred =
        super::dynamic_points::deferred_inline_value(&world, "places").expect("deferred value");
    assert_eq!(deferred["features"][0]["properties"]["load"], json!(0.85));

    // Moving a coordinate rejects the stationary fast path without corrupting stored properties.
    let moved_bytes = serde_json::to_vec(&collection(json!([
        {"type": "Feature", "id": 1, "properties": {"load": 0.99}, "geometry": {"type": "Point", "coordinates": [-122.0, 37.7]}},
        {"type": "Feature", "id": 2, "properties": {"load": 0.45}, "geometry": {"type": "Point", "coordinates": [-122.3, 37.8]}}
    ])))
    .expect("moved bytes");
    assert!(super::dynamic_points::try_apply_stationary_bytes(
        &s,
        &mut world,
        "places",
        std::borrow::Cow::Borrowed(&moved_bytes),
    )
    .is_err());

    super::dynamic_points::flush_deferred_geojson_bytes(&mut s, &mut world);
    assert_eq!(data(&s)["features"][0]["properties"]["load"], json!(0.85));
}

#[test]
fn pack_dynamic_circle_radii_encodes_nonzero_zero_sentinel() {
    let zero = crate::render::shaders::pack_dynamic_circle_radii(0.0, 0.0);
    assert_eq!(u32::from_le_bytes(zero.color), 0x8000_0000);
    assert_eq!(
        u32::from_le_bytes(crate::render::shaders::pack_dynamic_circle_radius_uniform(0.0).color),
        0x8000_0000
    );
    let normal = crate::render::shaders::pack_dynamic_circle_radii(4.0, 13.0);
    let raw = u32::from_le_bytes(normal.color);
    assert_ne!(raw, 0);
    assert_ne!(raw, 0x8000_0000);
    assert_eq!(
        crate::render::shaders::pack_dynamic_circle_radius_uniform(4.0).color,
        crate::render::shaders::pack_dynamic_circle_radii(4.0, 4.0).color
    );
}

#[test]
fn non_drapeable_geojson_update_preserves_style_drape_revision() {
    let mut s: Style = serde_json::from_value(json!({
        "version": 8,
        "sources": {
            "labels": {"type": "geojson", "data": collection(json!([]))},
            "route": {"type": "geojson", "data": collection(json!([]))}
        },
        "layers": [
            {"id": "beacons", "type": "symbol", "source": "labels"},
            {"id": "corridor", "type": "line", "source": "route"}
        ]
    }))
    .expect("style");

    let rev_0 = s.revision();
    let drape_0 = s.drape_revision();

    s.set_geojson_data(
        "labels",
        GeoJsonData::Inline(Arc::new(collection(json!([point(
            json!(1),
            "beacon",
            [-74.0, 40.7]
        )])))),
    )
    .expect("update symbol source");
    assert_ne!(s.revision(), rev_0);
    assert_eq!(s.drape_revision(), drape_0);

    s.set_geojson_data(
        "route",
        GeoJsonData::Inline(Arc::new(collection(json!([point(
            json!(2),
            "leg",
            [-74.1, 40.8]
        )])))),
    )
    .expect("update drapeable line source");
    assert_ne!(s.drape_revision(), drape_0);
}

#[test]
fn prepared_geojson_swaps_inline_data_and_reuses_primed_index() {
    let s = base();
    let snapshot = s.geojson_source("places").expect("snapshot").clone();
    let payload = br#"{"type":"FeatureCollection","features":[{"type":"Feature","id":1,"properties":{"name":"moved"},"geometry":{"type":"Point","coordinates":[2.0,2.0]}}]}"#;
    let prepared = super::prepare_geojson_bytes_against(payload, &snapshot).expect("prepare");
    let expected_gen = snapshot.generation;
    assert_eq!(
        prepared.precomputed_reach.as_ref().map(|r| r.0),
        Some(expected_gen)
    );
    assert_eq!(names(&s), vec!["one", "two"]);

    let before = super::GeoJsonVersions::of(&s);
    let mut world = crate::tcs::world::World::default();
    let mut map_ctx_style = s;
    map_ctx_style
        .set_prepared_geojson("places", prepared.document.clone(), prepared.index.clone())
        .expect("swap prepared");
    assert_eq!(names(&map_ctx_style), vec!["moved"]);
    let pre = prepared
        .precomputed_reach
        .as_ref()
        .map(|(g, b)| ("places", *g, b));
    before.refresh_changed_with_reach(&map_ctx_style, &mut world, pre);
}
