#![allow(clippy::expect_used, clippy::panic)]

use rustc_hash::FxHashSet;

use super::pending_layer_data;
use crate::{
    coords::WorldTileCoords,
    render::resource::OverAlignedVertexBuffer,
    sdf::SymbolLayerData,
    style::{layer::StyleLayer, StyleLayerId},
};

fn layer_data(style_layer_id: &str) -> SymbolLayerData {
    SymbolLayerData {
        atlas: None,
        coords: WorldTileCoords::default(),
        source_layer: "place".to_string(),
        style_layer_id: style_layer_id.to_string(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: Vec::new(),
    }
}

fn style_layer(id: &str) -> StyleLayer {
    serde_json::from_value(serde_json::json!({
        "id": id, "type": "symbol", "source": "openmaptiles", "source-layer": "place"
    }))
    .expect("valid style layer")
}

#[test]
fn style_layers_sharing_a_source_layer_each_get_their_own_data() {
    let layers = [layer_data("place_city"), layer_data("place_town")];

    let town = pending_layer_data(&layers, &FxHashSet::default(), &style_layer("place_town"))
        .expect("the town layer has data");
    assert_eq!(town.style_layer_id, "place_town");
    assert!(
        pending_layer_data(
            &layers,
            &FxHashSet::default(),
            &style_layer("place_village")
        )
        .is_none(),
        "a style layer without tessellated data uploads nothing"
    );
}

#[test]
fn a_layer_already_in_the_pool_is_not_uploaded_again() {
    let layers = [layer_data("place_city")];
    let loaded = FxHashSet::from_iter([StyleLayerId::intern("place_city")]);

    assert!(pending_layer_data(&layers, &loaded, &style_layer("place_city")).is_none());
}

#[test]
fn atlas_zoom_target_quantizes_to_eighth_steps_when_moving() {
    assert_eq!(super::atlas_zoom_target(14.10, true), (451, 452, 14.125));
    assert_eq!(super::atlas_zoom_target(14.10, false), (451, 451, 14.10));
}

#[test]
fn symbol_style_index_tracks_zoom_dependent_uniforms() {
    let constant_style: crate::style::Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {},
        "layers": [{
            "id": "countries",
            "type": "symbol",
            "source": "openmaptiles",
            "source-layer": "place",
            "layout": { "text-size": 14 },
            "paint": { "text-color": "rgb(17, 34, 51)", "text-opacity": 1.0 }
        }]
    }))
    .expect("constant style");
    let zoomed_style: crate::style::Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {},
        "layers": [{
            "id": "countries",
            "type": "symbol",
            "source": "openmaptiles",
            "source-layer": "place",
            "layout": { "text-size": ["interpolate", ["linear"], ["zoom"], 2, 10, 8, 16] }
        }]
    }))
    .expect("zoomed style");
    let mut index = super::SymbolStyleIndex::default();
    index.sync(&constant_style);
    assert!(!index.has_zoom_dependent_uniforms);
    index.sync(&zoomed_style);
    assert!(index.has_zoom_dependent_uniforms);
}
