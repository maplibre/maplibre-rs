use crate::style::expression::{FeatureProperties, Value};

#[test]
fn zoom_range_is_min_inclusive_max_exclusive() {
    let mut layer = super::StyleLayer {
        index: 0,
        id: "labels".to_string(),
        type_: "symbol".to_string(),
        filter: None,
        maxzoom: Some(6.0),
        minzoom: Some(2.0),
        metadata: None,
        paint: None,
        source: None,
        source_layer: None,
        visibility: super::LayerVisibility::Visible,
        transitions: Default::default(),
        unrecognized: Default::default(),
        input_flags: None,
    };

    assert!(!layer.is_visible_at(1.99));
    assert!(layer.is_visible_at(2.0));
    assert!(layer.is_visible_at(5.99));
    assert!(!layer.is_visible_at(6.0));

    layer.minzoom = None;
    layer.maxzoom = None;
    assert!(layer.is_visible_at(-3.0));
    assert!(layer.is_visible_at(0.0));
    assert!(layer.is_visible_at(24.0));

    layer.minzoom = Some(0.0);
    assert!(
        layer.is_visible_at(-3.0),
        "minzoom 0 stays visible at negative globe style zoom"
    );
    assert!(layer.is_visible_at(0.0));
}

#[test]
fn a_layer_with_visibility_none_is_hidden_at_every_zoom() {
    let hidden: super::StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "water", "type": "fill", "source": "s", "source-layer": "water",
        "layout": {"visibility": "none"}
    }))
    .expect("layer parses");
    assert!(hidden.is_hidden());
    assert!(!hidden.is_visible_at(0.0) && !hidden.is_visible_at(12.0));

    for layout in [
        serde_json::json!({"visibility": "visible"}),
        serde_json::json!({}),
    ] {
        let visible: super::StyleLayer = serde_json::from_value(serde_json::json!({
            "id": "water", "type": "fill", "source": "s", "source-layer": "water",
            "layout": layout
        }))
        .expect("layer parses");
        assert!(!visible.is_hidden());
        assert!(visible.is_visible_at(0.0));
    }
}

use super::*;

#[test]
fn test_evaluate_match_missing_property_returns_fallback() {
    let json = r#"
    [
        "match",
        ["get", "ADM0_A3"],
        ["ARM", "ATG"],
        "rgba(1, 2, 3, 1)",
        "rgba(9, 9, 9, 1)"
    ]
    "#;
    let expr: serde_json::Value = serde_json::from_str(json).unwrap();
    let prop: StyleProperty<csscolorparser::Color> = StyleProperty::parse(&expr);

    // Feature that does NOT have the property → should return the JSON fallback color
    let empty_props = FeatureProperties::default();
    let color = prop.evaluate_for(&empty_props, 0.0).unwrap();
    assert_eq!(color.to_rgba8(), [9, 9, 9, 255]);
}

#[test]
fn fill_and_line_layers_carry_their_opacity_property() {
    let fill: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "water", "type": "fill", "source": "s",
        "paint": {"fill-color": "#0000ff", "fill-opacity": 0.3}
    }))
    .expect("layer parses");
    let line: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "road", "type": "line", "source": "s",
        "paint": {"line-opacity": {"stops": [[0, 0.5], [1, 0.6]]}}
    }))
    .expect("layer parses");
    let plain: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "land", "type": "fill", "source": "s", "paint": {"fill-color": "#00ff00"}
    }))
    .expect("layer parses");

    let opacity = |layer: &StyleLayer| layer.paint.as_ref().and_then(LayerPaint::opacity);
    assert!(matches!(opacity(&fill), Some(StyleProperty::Constant(value)) if value == 0.3));
    assert!(
        opacity(&line)
            .expect("line opacity")
            .evaluate_at_zoom(0.5)
            .is_some_and(|value| (value - 0.55).abs() < 1e-6),
        "zoom functions evaluate at the zoom"
    );
    assert!(opacity(&plain).is_none());
}

#[test]
fn test_evaluate_match() {
    let json = r#"
    [
        "match",
        ["get", "ADM0_A3"],
        ["ARM", "ATG"],
        "rgba(1, 2, 3, 1)",
        "rgba(0, 0, 0, 1)"
    ]
    "#;
    let expr: serde_json::Value = serde_json::from_str(json).unwrap();
    let prop: StyleProperty<csscolorparser::Color> = StyleProperty::parse(&expr);

    let mut feature_properties = FeatureProperties::default();
    feature_properties.insert("ADM0_A3".to_string(), Value::from("ARM"));

    let color = prop.evaluate_for(&feature_properties, 0.0).unwrap();
    assert_eq!(color.to_rgba8(), [1, 2, 3, 255]);
}

#[test]
fn test_symbol_text_field_from_layout() {
    let json = r#"{
        "id": "countries-label",
        "type": "symbol",
        "paint": {
            "text-color": "rgba(8, 37, 77, 1)"
        },
        "layout": {
            "text-field": "{NAME}",
            "text-font": ["Open Sans Semibold"]
        },
        "source": "maplibre",
        "source-layer": "centroids"
    }"#;
    let layer: StyleLayer = serde_json::from_str(json).unwrap();
    assert_eq!(layer.type_, "symbol");
    assert!(
        matches!(&layer.paint, Some(LayerPaint::Symbol(_))),
        "expected Symbol paint, got {:?}",
        layer.paint
    );
    if let Some(LayerPaint::Symbol(sp)) = &layer.paint {
        assert_eq!(text_of(sp, 3.0).as_deref(), Some("Berlin"));
    }
}

/// The text a symbol paint produces for a feature named `Berlin` and abbreviated `BER`.
fn text_of(paint: &SymbolPaint, zoom: f64) -> Option<String> {
    let properties: crate::style::expression::FeatureProperties = [
        ("NAME".to_string(), Value::String("Berlin".to_string())),
        ("ABBREV".to_string(), Value::String("BER".to_string())),
    ]
    .into_iter()
    .collect();
    paint
        .text_field
        .as_ref()?
        .evaluate_for(&properties, zoom)
        .map(|text| text.0 .0)
}

#[test]
fn test_symbol_text_field_zoom_dependent() {
    let json = r#"{
        "id": "test-label",
        "type": "symbol",
        "paint": {},
        "layout": {
            "text-field": {"stops": [[2, "{ABBREV}"], [4, "{NAME}"]]}
        },
        "source": "maplibre",
        "source-layer": "centroids"
    }"#;
    let layer: StyleLayer = serde_json::from_str(json).unwrap();
    assert!(
        matches!(&layer.paint, Some(LayerPaint::Symbol(_))),
        "expected Symbol paint, got {:?}",
        layer.paint
    );
    if let Some(LayerPaint::Symbol(sp)) = &layer.paint {
        assert_eq!(text_of(sp, 3.0).as_deref(), Some("BER"));
        assert_eq!(text_of(sp, 5.0).as_deref(), Some("Berlin"));
    }
}

#[test]
fn test_demotiles_symbol_layers_have_text_field() {
    let style: crate::style::Style = Default::default();
    for layer in &style.layers {
        if layer.type_ == "symbol" {
            assert!(
                matches!(&layer.paint, Some(LayerPaint::Symbol(_))),
                "symbol layer '{}' has no Symbol paint",
                layer.id
            );
            if let Some(LayerPaint::Symbol(sp)) = &layer.paint {
                assert!(
                    sp.text_field.is_some(),
                    "symbol layer '{}' should have text_field parsed from layout",
                    layer.id
                );
            }
        }
    }
}

#[test]
fn parses_fill_and_line_translation_properties() {
    let style: crate::style::Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "fill",
                    "type": "fill",
                    "paint": {
                        "fill-color": "red",
                        "fill-translate": [10, 50],
                        "fill-translate-anchor": "viewport"
                    }
                },
                {
                    "id": "line",
                    "type": "line",
                    "paint": {
                        "line-color": "blue",
                        "line-translate": [2, 3]
                    }
                }
            ]
        }"#,
    )
    .unwrap();

    let [first_layer, second_layer] = style.layers.as_slice() else {
        assert_eq!(style.layers.len(), 2);
        return;
    };
    assert!(
        matches!(&first_layer.paint, Some(LayerPaint::Fill(_))),
        "first layer should be a fill"
    );
    if let Some(LayerPaint::Fill(fill)) = first_layer.paint.as_ref() {
        assert_eq!(
            fill.fill_translate.as_ref().map(|t| t.at_zoom(0.0)),
            Some([10.0, 50.0])
        );
        assert_eq!(fill.fill_translate_anchor, TranslateAnchor::Viewport);
    }

    assert!(
        matches!(&second_layer.paint, Some(LayerPaint::Line(_))),
        "second layer should be a line"
    );
    if let Some(LayerPaint::Line(line)) = second_layer.paint.as_ref() {
        assert_eq!(
            line.line_translate.as_ref().map(|t| t.at_zoom(0.0)),
            Some([2.0, 3.0])
        );
        assert_eq!(line.line_translate_anchor, TranslateAnchor::Map);
    }
}

mod document_contracts;

#[test]
fn layers_without_a_paint_block_still_get_their_type_of_paint() {
    for (kind, matches) in [
        ("fill", "Fill"),
        ("line", "Line"),
        ("background", "Background"),
        ("circle", "Circle"),
    ] {
        let layer: super::StyleLayer = serde_json::from_value(serde_json::json!({
            "id": "l", "type": kind, "source": "s"
        }))
        .expect("layer");
        let name = format!("{:?}", layer.paint.expect("a default paint"));
        assert!(name.starts_with(matches), "{kind}: {name}");
    }
}

#[test]
fn an_antialiased_fill_outlines_in_its_own_colour() {
    let outline = |paint: serde_json::Value| {
        serde_json::from_value::<super::paint::FillPaint>(paint)
            .expect("paint parses")
            .outline_color()
            .is_some()
    };
    assert!(outline(
        serde_json::json!({"fill-color": "rgba(255,0,0,0.5)"})
    ));
    assert!(outline(
        serde_json::json!({"fill-color": "red", "fill-opacity": 0.5})
    ));
    assert!(outline(serde_json::json!({"fill-color": "red"})));
    assert!(outline(serde_json::json!({})));
    assert!(!outline(
        serde_json::json!({"fill-color": "rgba(255,0,0,0.5)", "fill-antialias": false})
    ));
    assert!(outline(
        serde_json::json!({"fill-color": "red", "fill-outline-color": "blue"})
    ));
}

#[test]
fn stand_in_tiles_keep_adjacent_zoom_buildings_until_target_loads() {
    let building: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "building",
        "type": "fill",
        "source": "openmaptiles",
        "source-layer": "building",
        "minzoom": 13,
        "maxzoom": 14
    }))
    .expect("building layer parses");
    let building_3d: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "building-3d",
        "type": "fill-extrusion",
        "source": "openmaptiles",
        "source-layer": "building",
        "minzoom": 14
    }))
    .expect("building-3d layer parses");
    let low_road: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "low-road",
        "type": "line",
        "source": "openmaptiles",
        "source-layer": "transportation",
        "minzoom": 8,
        "maxzoom": 12
    }))
    .expect("low road parses");
    let hidden: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "hidden-building",
        "type": "fill",
        "source": "openmaptiles",
        "source-layer": "building",
        "minzoom": 13,
        "maxzoom": 14,
        "layout": { "visibility": "none" }
    }))
    .expect("hidden layer parses");

    // Normal target tile keeps exact style_zoom rules.
    assert!(!building.is_visible_for_tile(14.02, 14, 14));
    assert!(building_3d.is_visible_for_tile(14.02, 14, 14));

    // Parent z13 stand-in at z14.02 keeps maxzoom-exited `building`, excludes z<13-ended & hidden.
    assert!(building.is_visible_for_tile(14.02, 13, 14));
    assert!(!low_road.is_visible_for_tile(14.02, 13, 14));
    assert!(!hidden.is_visible_for_tile(14.02, 13, 14));

    // Child z14 stand-in at z13.98 keeps minzoom-entered `building-3d`, excludes hidden.
    assert!(building_3d.is_visible_for_tile(13.98, 14, 13));
    assert!(!hidden.is_visible_for_tile(13.98, 14, 13));
}

#[test]
fn perspective_density_layer_retains_maxzoom_horizon_fallback_when_pitched() {
    use crate::coords::{WorldTileCoords, ZoomLevel};

    let fallback: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "aero-point-distant-fallback",
        "type": "symbol",
        "source": "aero",
        "minzoom": 2.0,
        "maxzoom": 9.8,
        "metadata": { "maplibre-rs:perspective-density": true }
    }))
    .expect("fallback layer parses");

    // Nadir views obey maxzoom strictly.
    assert!(fallback.symbol_visible_at(9.7, 0.0));
    assert!(!fallback.symbol_visible_at(11.5, 0.0));

    // Pitched views retain up to +3.0 zoom levels above maxzoom for distant horizon fallback.
    let pitched = 60.0_f64.to_radians();
    assert!(fallback.symbol_visible_at(11.5, pitched));
    assert!(!fallback.symbol_visible_at(13.0, pitched));

    // Worker needed_for_tile includes z11..z12 tiles so horizon fallback geometry is built.
    let tile_z11 = WorldTileCoords::from((100, 100, ZoomLevel::new(11)));
    let tile_z14 = WorldTileCoords::from((100, 100, ZoomLevel::new(14)));
    assert!(fallback.needed_for_tile(false, tile_z11, 11));
    assert!(!fallback.needed_for_tile(false, tile_z14, 14));
}

#[test]
fn terrain_overview_z0_omits_high_zoom_layers_while_z8_covers_1_zoom_drape_headroom() {
    use crate::coords::{WorldTileCoords, ZoomLevel};

    let base: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "base-land",
        "type": "fill",
        "source": "base"
    }))
    .expect("base layer");
    let zero_minzoom: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "base-water",
        "type": "fill",
        "source": "base",
        "minzoom": 0.0
    }))
    .expect("minzoom 0 layer");
    let distant_sym: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "aero-point-distant-fallback",
        "type": "symbol",
        "source": "aero",
        "minzoom": 2.0,
        "maxzoom": 9.8,
        "metadata": { "maplibre-rs:perspective-density": true }
    }))
    .expect("distant symbol");
    let runways: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "aero-iac-runway-poly",
        "type": "fill",
        "source": "aero",
        "minzoom": 8.0
    }))
    .expect("runways");
    let airport_name: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "aero-airport-name-label",
        "type": "symbol",
        "source": "aero",
        "minzoom": 9.2
    }))
    .expect("airport name");
    let beacons: StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "aero-airport-beacon-physical",
        "type": "symbol",
        "source": "aero",
        "minzoom": 10.5
    }))
    .expect("beacons");

    let tile_z0 = WorldTileCoords::from((0, 0, ZoomLevel::new(0)));
    assert!(base.needed_for_tile(true, tile_z0, 0));
    assert!(zero_minzoom.needed_for_tile(true, tile_z0, 0));
    assert!(!distant_sym.needed_for_tile(true, tile_z0, 0));
    assert!(!runways.needed_for_tile(true, tile_z0, 0));
    assert!(!airport_name.needed_for_tile(true, tile_z0, 0));
    assert!(!beacons.needed_for_tile(true, tile_z0, 0));

    let tile_z8 = WorldTileCoords::from((75, 96, ZoomLevel::new(8)));
    assert!(airport_name.needed_for_tile(true, tile_z8, 0));
    assert!(!beacons.needed_for_tile(true, tile_z8, 0));
}
