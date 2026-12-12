use super::VectorQueueScratch;
use crate::style::Style;

#[test]
fn zoom_interval_cache_reuses_within_half_open_breakpoints_and_recomputes_at_edges() {
    let style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {},
        "layers": [
            { "id": "mid", "type": "fill", "minzoom": 5, "maxzoom": 10 }
        ]
    }))
    .expect("style");
    let mut scratch = VectorQueueScratch::default();
    let d_below = scratch.sync_style_sets(&style, 4.5, None);
    assert_eq!(scratch.valid_zoom_interval, Some((f64::NEG_INFINITY, 5.0)));
    assert_eq!(scratch.sync_style_sets(&style, 4.99, None), d_below);

    let d_at_min = scratch.sync_style_sets(&style, 5.0, None);
    assert_ne!(d_at_min, d_below);
    assert_eq!(scratch.valid_zoom_interval, Some((5.0, 10.0)));
    assert_eq!(scratch.sync_style_sets(&style, 7.5, None), d_at_min);

    let d_at_max = scratch.sync_style_sets(&style, 10.0, None);
    assert_eq!(d_at_max, d_below);
    assert_eq!(scratch.valid_zoom_interval, Some((10.0, f64::INFINITY)));
}

#[test]
fn scratch_style_sets_reuse_cache_and_refresh_on_revision_or_zoom() {
    let mut style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": { "v": { "type": "vector", "tiles": ["https://example.invalid/{z}/{x}/{y}.pbf"] } },
            "layers": [
                { "id": "hidden", "type": "fill", "source": "v", "source-layer": "s", "paint": { "fill-opacity": 0.0 } },
                { "id": "glass", "type": "fill-extrusion", "source": "v", "source-layer": "s", "paint": { "fill-extrusion-translucent": true } }
            ]
        }"#,
    )
    .expect("valid style");
    let mut scratch = VectorQueueScratch::default();
    scratch.sync_style_sets(&style, 12.0, None);
    assert!(scratch.zero_opacity_layers.contains(&"hidden".into()));
    assert!(scratch
        .translucent_extrusion_layers
        .contains(&"glass".into()));
    assert!(scratch.unclipped_3d_layers.contains(&"glass".into()));

    style.layers[0].paint = Some(crate::style::layer::LayerPaint::Fill(Default::default()));
    scratch.sync_style_sets(&style, 12.0, None);
    assert!(scratch.zero_opacity_layers.contains(&"hidden".into()));

    style.bump_revision();
    let d_after = scratch.sync_style_sets(&style, 12.0, None);
    assert!(!scratch.zero_opacity_layers.contains(&"hidden".into()));
    assert_ne!(d_after, 0);
}

#[test]
fn digest_stays_constant_within_zoom_band_and_changes_on_transition() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": { "v": { "type": "vector", "tiles": ["https://example.invalid/{z}/{x}/{y}.pbf"] } },
            "layers": [
                { "id": "roads", "type": "line", "source": "v", "source-layer": "road", "minzoom": 10, "maxzoom": 16 }
            ]
        }"#,
    )
    .expect("valid style");
    let mut scratch = VectorQueueScratch::default();
    let d1 = scratch.sync_style_sets(&style, 12.15, None);
    let d2 = scratch.sync_style_sets(&style, 13.75, None);
    let d3 = scratch.sync_style_sets(&style, 9.5, None);
    assert_eq!(d1, d2);
    assert_ne!(d1, d3);
}

#[test]
fn extrusion_handoff_keeps_paired_2d_fill_visible_until_fade_settles() {
    use std::time::Duration;

    use crate::style::paint_transitions::PaintTransitionState;

    let style: Style = serde_json::from_str(
        r##"{
            "version": 8,
            "sources": { "v": { "type": "vector", "tiles": ["https://example.invalid/{z}/{x}/{y}.pbf"] } },
            "layers": [
                {
                    "id": "building",
                    "type": "fill",
                    "source": "v",
                    "source-layer": "building",
                    "minzoom": 13,
                    "maxzoom": 14,
                    "paint": { "fill-color": "#d8d4cd" }
                },
                {
                    "id": "building-3d",
                    "type": "fill-extrusion",
                    "source": "v",
                    "source-layer": "building",
                    "minzoom": 14,
                    "paint": { "fill-extrusion-opacity": 0.8 }
                }
            ]
        }"##,
    )
    .expect("valid style");
    let mut transitions = PaintTransitionState::default();
    let mut scratch = VectorQueueScratch::default();

    assert!(!transitions.update(&style, 13.9, Duration::ZERO, true));
    assert!(transitions.update(&style, 14.05, Duration::from_millis(100), true));
    let d_mid = scratch.sync_style_sets(&style, 14.05, Some(&transitions));
    assert!(scratch
        .extrusion_handoff_fill_layers
        .contains(&"building".into()));
    assert!(scratch.zero_opacity_layers.contains(&"building-3d".into()));

    assert!(transitions.update(&style, 14.05, Duration::from_millis(400), true));
    let d_done = scratch.sync_style_sets(&style, 14.05, Some(&transitions));
    assert_ne!(d_done, d_mid);
    assert!(!scratch
        .extrusion_handoff_fill_layers
        .contains(&"building".into()));
}

#[test]
fn overzoomed_source_maxzoom_caps_target_z_so_layer_maxzoom_stops_leaking() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {
                "aero": {
                    "type": "geojson",
                    "maxzoom": 12,
                    "data": { "type": "FeatureCollection", "features": [] }
                }
            },
            "layers": [
                {
                    "id": "aero-iac-runway-line",
                    "type": "line",
                    "source": "aero",
                    "minzoom": 8.0,
                    "maxzoom": 12.2
                }
            ]
        }"#,
    )
    .expect("valid style");
    let mut scratch = VectorQueueScratch::default();
    scratch.sync_style_sets(&style, 16.0, None);
    let layer_id = crate::style::StyleLayerId::intern("aero-iac-runway-line");
    assert_eq!(scratch.source_maxzoom_by_layer.get(&layer_id), Some(&12));
    let layer = &style.layers[0];
    let target_z = 16_u8;
    let effective_target_z = scratch
        .source_maxzoom_by_layer
        .get(&layer_id)
        .copied()
        .map_or(target_z, |max_z| target_z.min(max_z));
    assert!(!layer.is_visible_for_tile(12.5, 12, effective_target_z));
    assert!(!layer.is_visible_for_tile(16.0, 12, effective_target_z));
}
