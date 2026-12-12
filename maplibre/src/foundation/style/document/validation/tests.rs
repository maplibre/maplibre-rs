#![allow(clippy::expect_used, clippy::panic)]

use super::StyleValidationError;
use crate::style::{filter::FilterError, Style};

#[test]
fn unsupported_filters_are_reported_per_layer() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {"id": "ok", "type": "line", "filter": ["==", ["get", "level"], "low"]},
                {"id": "bad", "type": "line", "filter": ["within", 5]}
            ]
        }"#,
    )
    .expect("style parses");

    let errors = style.validate().expect_err("the within filter is rejected");
    assert_eq!(errors.len(), 1);
    let first = errors.first().expect("one error");
    assert!(
        matches!(
            first,
            StyleValidationError::Filter { layer, source: FilterError::Invalid { .. } } if layer == "bad"
        ),
        "{errors:?}"
    );
}

#[test]
fn the_default_style_validates() {
    assert_eq!(Style::default().validate(), Ok(()));
}

fn style_with_layer(layer: serde_json::Value) -> Style {
    serde_json::from_value(serde_json::json!({
        "version": 8, "sources": {}, "layers": [layer]
    }))
    .expect("style parses")
}

#[test]
fn ignored_paint_and_layout_properties_are_reported() {
    assert_eq!(
        style_with_layer(serde_json::json!({
            "id": "roads", "type": "line",
            "layout": {"line-round-limit": 1.5}
        }))
        .validate(),
        Ok(())
    );
    let style = style_with_layer(serde_json::json!({
        "id": "roads", "type": "line",
        "paint": {"line-color": "red", "line-translate-anchor-x": 2},
        "layout": {"line-unknown-layout": 1.5}
    }));
    let errors = style
        .validate()
        .expect_err("ignored properties must be reported");
    assert_eq!(errors.len(), 2, "{errors:?}");
    for path in [
        "paint.line-translate-anchor-x",
        "layout.line-unknown-layout",
    ] {
        assert!(
            errors.iter().any(|error| {
                let text = error.to_string();
                text.contains("roads") && text.contains(path)
            }),
            "missing {path}: {errors:?}"
        );
    }
}

#[test]
fn unsupported_property_expressions_include_the_layer_and_property() {
    let style = style_with_layer(serde_json::json!({
        "id": "land", "type": "fill", "paint": {"fill-color": ["not-an-operator"]}
    }));
    let errors = style
        .validate()
        .expect_err("unsupported expression must be reported");
    let first = errors.first().expect("one error");
    assert!(first.to_string().contains("land"));
    assert!(first.to_string().contains("paint.fill-color"));
    assert!(std::error::Error::source(first).is_some());
}

#[test]
fn raster_fade_duration_is_accepted_and_unknown_layer_types_are_reported() {
    let valid = style_with_layer(serde_json::json!({
        "id": "imagery",
        "type": "raster",
        "source": "sat",
        "paint": {"raster-fade-duration": 300}
    }));
    assert!(
        valid.validate().is_ok(),
        "raster-fade-duration should be accepted by validation"
    );

    let unsupported = style_with_layer(serde_json::json!({
        "id": "unsupported", "type": "model", "paint": {}
    }));
    let errors = unsupported
        .validate()
        .expect_err("unimplemented rendering must be reported");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("model")),
        "{errors:?}"
    );
}

#[test]
fn malformed_paint_does_not_discard_the_whole_paint_silently() {
    let result = serde_json::from_value::<Style>(serde_json::json!({
        "version": 8, "sources": {}, "layers": [{
            "id": "roads", "type": "line", "paint": {"line-translate-anchor": "invalid"}
        }]
    }));
    let error = result
        .expect_err("malformed paint must fail to load")
        .to_string();
    assert!(
        error.contains("roads") && error.contains("paint"),
        "{error}"
    );
}

#[test]
fn unsupported_fields_and_hidden_symbols_survive_round_trips() {
    let style = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol",
        "paint": {"text-color": "red", "text-translate": [2, 3]},
        "layout": {"text-field": "{name}", "visibility": "none", "text-variable-anchor": ["top"]}
    }));
    let encoded = serde_json::to_value(&style).expect("style serializes");
    assert_eq!(
        encoded.pointer("/layers/0/layout/text-field"),
        Some(&serde_json::json!("{name}"))
    );
    assert_eq!(
        encoded.pointer("/layers/0/layout/visibility"),
        Some(&serde_json::json!("none"))
    );
    assert_eq!(
        encoded.pointer("/layers/0/layout/text-variable-anchor"),
        Some(&serde_json::json!(["top"]))
    );
    assert_eq!(
        encoded.pointer("/layers/0/paint/text-translate"),
        Some(&serde_json::json!([2, 3]))
    );
    let reloaded: Style = serde_json::from_value(encoded).expect("round trip parses");
    assert!(reloaded.layers.first().is_some_and(|l| l.is_hidden()));
    assert_eq!(style.validate(), reloaded.validate());
}

#[test]
fn validation_observes_programmatic_property_changes() {
    use crate::style::layer::{LayerPaint, StyleProperty};
    let mut style = style_with_layer(serde_json::json!({
        "id": "land", "type": "fill", "paint": {"fill-color": ["not-an-operator"]}
    }));
    assert!(style.validate().is_err());
    let Some(LayerPaint::Fill(paint)) = style.layers.first_mut().and_then(|l| l.paint.as_mut())
    else {
        panic!("fill paint");
    };
    paint.fill_color = Some(StyleProperty::parse(&serde_json::json!("green")));
    assert_eq!(style.validate(), Ok(()));
}

#[test]
fn expression_diagnostics_follow_the_renderers_evaluation_context() {
    let style = style_with_layer(serde_json::json!({
        "id": "roads", "type": "line", "paint": {
            "line-dasharray": ["get", "width"],
            "line-color": ["get", "color"],
            "line-opacity": ["coalesce", ["global-state", "opacity"], 1]
        }
    }));
    let errors = style
        .validate()
        .expect_err("unsupported expression contexts");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors
        .iter()
        .any(|error| error.to_string().contains("paint.line-dasharray")));
    assert!(
        !errors
            .iter()
            .any(|error| error.to_string().contains("global-state")),
        "global-state evaluates to null when unset, so it is supported"
    );
}

#[test]
fn supported_symbol_expressions_and_literals_still_validate() {
    let style = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol",
        "layout": {
            "text-field": "{name}", "text-font": ["Open Sans Regular"],
            "text-size": ["interpolate", ["linear"], ["zoom"], 0, 10, 10, 20],
            "text-allow-overlap": ["==", ["get", "kind"], "airport"],
            "text-offset": [0, 2], "symbol-height-offset": ["get", "height"],
            "symbol-height-anchor": "absolute"
        },
        "paint": {"text-color": "white", "text-halo-width": 1}
    }));
    assert_eq!(style.validate(), Ok(()));
    let encoded = serde_json::to_value(&style).expect("style serializes");
    assert_eq!(
        encoded.pointer("/layers/0/layout/symbol-height-anchor"),
        Some(&serde_json::json!("absolute"))
    );
}

#[test]
fn symbol_values_that_are_not_evaluated_are_reported() {
    let style = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol",
        "paint": {"text-color": ["get", "color"]},
        "layout": {"text-field": "label", "text-transform": ["get", "case"],
            "text-keep-upright": ["get", "upright"]}
    }));
    let errors = style.validate().expect_err("unsupported symbol values");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors
        .iter()
        .any(|error| error.to_string().contains("layout.text-keep-upright")));
}

/// The style specification lets each of these follow the zoom, and only `text-transform` the
/// feature too.
#[test]
fn symbol_enumerations_take_expressions_of_what_they_may_depend_on() {
    let accepted = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol",
        "paint": {"text-translate-anchor": ["step", ["zoom"], "map", 8, "viewport"]},
        "layout": {"text-field": "label", "text-overlap": "cooperative",
            "icon-overlap": ["step", ["zoom"], "never", 8, "always"],
            "icon-text-fit": ["step", ["zoom"], "none", 8, "both"],
            "symbol-z-order": ["step", ["zoom"], "auto", 8, "source"],
            "text-transform": ["match", ["get", "kind"], "capital", "uppercase", "none"]}
    }));
    accepted
        .validate()
        .expect("expressions of the zoom and the feature are supported");
    let rejected = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol",
        "layout": {"text-field": "label", "text-overlap": ["get", "overlap"],
            "symbol-z-order": ["get", "order"], "icon-overlap": "sometimes"}
    }));
    let errors = rejected.validate().expect_err("unsupported overlap values");
    assert_eq!(errors.len(), 3, "{errors:?}");
}

/// A feature's id and geometry type reach whatever is evaluated per feature, and nothing else.
#[test]
fn feature_identity_is_read_where_features_are_evaluated() {
    let style = style_with_layer(serde_json::json!({
        "id": "roads", "type": "line", "filter": ["==", ["id"], 1],
        "paint": {"line-opacity": ["case", ["==", ["id"], 1], 1, 0],
            "line-color": ["match", ["geometry-type"], "Polygon", "#ff0000", "#000000"]}
    }));
    style
        .validate()
        .expect("paint evaluated per feature reads the id");
    let style = style_with_layer(serde_json::json!({
        "id": "ext", "type": "fill-extrusion",
        "paint": {
            "fill-extrusion-opacity": ["case", ["==", ["id"], 1], 1, 0],
            "fill-extrusion-color": [
                "interpolate", ["linear"], ["elevation"],
                0, "#224466",
                100, "#ffaa00"
            ]
        }
    }));
    style
        .validate()
        .expect("fill-extrusion evaluates opacity per feature and color by elevation");

    let combined = style_with_layer(serde_json::json!({
        "id": "ext-bad", "type": "fill-extrusion",
        "paint": {
            "fill-extrusion-color": [
                "interpolate", ["linear"], ["elevation"],
                0, ["get", "base_color"],
                100, "#ffaa00"
            ]
        }
    }));
    let combined_errors = combined
        .validate()
        .expect_err("elevation-based extrusion color cannot read feature properties");
    assert!(combined_errors
        .first()
        .is_some_and(|e| e.to_string().contains("fill-extrusion-color")));

    let bg = style_with_layer(serde_json::json!({
        "id": "bg", "type": "background",
        "paint": {"background-opacity": ["case", ["==", ["id"], 1], 1, 0]}
    }));
    let errors = bg
        .validate()
        .expect_err("a layer-wide value has no feature");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors
        .first()
        .is_some_and(|e| e.to_string().contains("background-opacity")));
}

#[test]
fn symbol_font_expressions_are_not_mistaken_for_literal_font_stacks() {
    let style = style_with_layer(serde_json::json!({
        "id": "labels", "type": "symbol", "layout": {"text-font": ["get", "fonts"]}
    }));
    let errors = style
        .validate()
        .expect_err("font expressions are not evaluated");
    assert!(errors
        .first()
        .is_some_and(|e| e.to_string().contains("layout.text-font")));
}

#[test]
fn elevation_is_only_available_to_color_relief() {
    let relief = style_with_layer(serde_json::json!({
        "id": "relief", "type": "color-relief", "paint": {
            "color-relief-color": ["interpolate", ["linear"], ["elevation"], 0, "black", 1000, "white"]
        }
    }));
    assert_eq!(relief.validate(), Ok(()));
    let fill = style_with_layer(serde_json::json!({
        "id": "land", "type": "fill", "paint": {"fill-opacity": ["elevation"]}
    }));
    let errors = fill
        .validate()
        .expect_err("fill evaluation has no elevation");
    assert!(errors
        .first()
        .is_some_and(|e| e.to_string().contains("paint.fill-opacity")));
}

#[test]
fn heatmap_properties_validate_by_their_evaluation_context() {
    let accepted = style_with_layer(serde_json::json!({
        "id": "heat", "type": "heatmap", "source": "points",
        "paint": {
            "heatmap-weight": ["get", "mag"],
            "heatmap-radius": ["*", ["get", "size"], 2],
            "heatmap-color": ["interpolate", ["linear"], ["heatmap-density"], 0, "#00f", 1, "#f00"]
        }
    }));
    accepted.validate().expect("heatmap styles are supported");
    let rejected = style_with_layer(serde_json::json!({
        "id": "heat", "type": "heatmap", "source": "points",
        "paint": {
            "heatmap-opacity": ["heatmap-density"],
            "heatmap-intensity": ["get", "size"],
            "heatmap-color": ["get", "colour"]
        }
    }));
    let errors = rejected
        .validate()
        .expect_err("misplaced inputs are reported");
    for property in ["heatmap-opacity", "heatmap-intensity"] {
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains(property)),
            "{property}: {errors:?}"
        );
    }
}

#[test]
fn fill_antialias_only_toggles_an_outline_the_renderer_does_not_draw() {
    for value in [true, false] {
        let style = style_with_layer(serde_json::json!({
            "id": "land", "type": "fill", "paint": {"fill-color": "#eee", "fill-antialias": value}
        }));
        style
            .validate()
            .expect("fill-antialias does not change the fill");
    }
}
