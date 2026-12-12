use std::time::Duration;

use super::{PaintTransitionState, TrackedPaintProp};
use crate::style::{Style, StyleLayerId};

#[test]
fn step_zoom_crossing_smoothly_interpolates_extrusion_and_text_opacity_and_settles() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "paint": { "fill-extrusion-opacity": ["step", ["zoom"], 0.0, 14, 0.8] }
                },
                {
                    "id": "labels",
                    "type": "symbol",
                    "paint": { "text-opacity": ["step", ["zoom"], 0.0, 14, 1.0] }
                }
            ]
        }"#,
    )
    .expect("style parses");
    let b_id = StyleLayerId::intern("buildings");
    let l_id = StyleLayerId::intern("labels");
    let mut state = PaintTransitionState::default();

    assert!(!state.update(&style, 13.8, Duration::ZERO, true));
    assert!(!state.is_active());

    assert!(state.update(&style, 14.1, Duration::from_millis(100), true));
    assert!(state.is_active());
    assert_eq!(
        state.get(b_id, TrackedPaintProp::FillExtrusionOpacity),
        Some(0.0)
    );
    assert_eq!(state.get(l_id, TrackedPaintProp::TextOpacity), Some(0.0));

    assert!(state.update(&style, 14.1, Duration::from_millis(250), true));
    let b_mid = state
        .get(b_id, TrackedPaintProp::FillExtrusionOpacity)
        .expect("mid extrusion");
    let l_mid = state
        .get(l_id, TrackedPaintProp::TextOpacity)
        .expect("mid text");
    assert!((b_mid - 0.4).abs() < 1e-3, "expected ~0.4, got {b_mid}");
    assert!((l_mid - 0.5).abs() < 1e-3, "expected ~0.5, got {l_mid}");

    assert!(state.update(&style, 14.1, Duration::from_millis(400), true));
    assert!(!state.is_active());
    assert_eq!(
        state.get(b_id, TrackedPaintProp::FillExtrusionOpacity),
        None
    );
    assert!(state.touches_layer(b_id));
    assert!(state.touches_layer(l_id));

    assert!(!state.update(&style, 14.1, Duration::from_millis(416), true));
    assert!(!state.update(&style, 14.1, Duration::from_millis(432), true));
    assert!(!state.touches_layer(b_id));
}

#[test]
fn immediate_mode_snaps_all_transitions_in_zero_ms() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "minzoom": 14,
                    "paint": { "fill-extrusion-opacity": 0.8 }
                },
                {
                    "id": "labels",
                    "type": "symbol",
                    "paint": { "text-opacity": ["step", ["zoom"], 0.0, 14, 1.0] }
                }
            ]
        }"#,
    )
    .expect("style parses");
    let b_id = StyleLayerId::intern("buildings");
    let l_id = StyleLayerId::intern("labels");
    let mut state = PaintTransitionState::default();

    assert!(!state.update(&style, 13.8, Duration::ZERO, false));
    assert!(!state.update(&style, 14.2, Duration::from_millis(16), false));
    assert!(!state.is_active());
    assert_eq!(
        state.get(b_id, TrackedPaintProp::FillExtrusionOpacity),
        None
    );
    assert_eq!(state.get(l_id, TrackedPaintProp::TextOpacity), None);
}

#[test]
fn continuous_zoom_interpolate_does_not_add_transition_lag() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "water",
                    "type": "fill",
                    "paint": { "fill-opacity": ["interpolate", ["linear"], ["zoom"], 13, 0.0, 15, 1.0] }
                }
            ]
        }"#,
    )
    .expect("style parses");
    let w_id = StyleLayerId::intern("water");
    let mut state = PaintTransitionState::default();

    assert!(!state.update(&style, 13.5, Duration::ZERO, true));
    assert!(!state.update(&style, 14.5, Duration::from_millis(16), true));
    assert!(!state.is_active());
    assert_eq!(state.get(w_id, TrackedPaintProp::FillOpacity), None);
}

#[test]
fn fill_extrusion_minzoom_entry_fades_in_smoothly_and_reports_progress() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "minzoom": 14,
                    "paint": { "fill-extrusion-opacity": 0.8 }
                }
            ]
        }"#,
    )
    .expect("style parses");
    let b_id = StyleLayerId::intern("buildings");
    let mut state = PaintTransitionState::default();

    assert!(!state.update(&style, 13.8, Duration::ZERO, true));
    assert_eq!(state.extrusion_opacity_progress(), None);

    assert!(state.update(&style, 14.1, Duration::from_millis(100), true));
    assert_eq!(
        state.get(b_id, TrackedPaintProp::FillExtrusionOpacity),
        Some(0.0)
    );
    assert_eq!(state.extrusion_opacity_progress(), Some(0.0));

    assert!(state.update(&style, 14.1, Duration::from_millis(250), true));
    let val = state
        .get(b_id, TrackedPaintProp::FillExtrusionOpacity)
        .expect("mid extrusion opacity");
    let prog = state.extrusion_opacity_progress().expect("mid progress");
    assert!((val - 0.4).abs() < 1e-3, "expected ~0.4, got {val}");
    assert!((prog - 0.5).abs() < 1e-3, "expected ~0.5, got {prog}");

    assert!(state.update(&style, 14.1, Duration::from_millis(400), true));
    assert!(!state.is_active());
    assert_eq!(state.extrusion_opacity_progress(), None);
}

#[test]
fn layer_and_root_transition_spec_precedence_and_delay() {
    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "transition": { "duration": 400, "delay": 0 },
            "sources": {},
            "layers": [
                {
                    "id": "delayed",
                    "type": "fill",
                    "paint": {
                        "fill-opacity": ["step", ["zoom"], 0.0, 10, 1.0],
                        "fill-opacity-transition": { "duration": 200, "delay": 100 }
                    }
                },
                {
                    "id": "snap",
                    "type": "line",
                    "paint": {
                        "line-opacity": ["step", ["zoom"], 0.0, 10, 1.0],
                        "line-opacity-transition": { "duration": 0, "delay": 0 }
                    }
                }
            ]
        }"#,
    )
    .expect("style parses");
    let delayed_id = StyleLayerId::intern("delayed");
    let snap_id = StyleLayerId::intern("snap");
    let mut state = PaintTransitionState::default();

    assert!(!state.update(&style, 9.5, Duration::ZERO, true));
    assert!(state.update(&style, 10.5, Duration::from_millis(100), true));
    assert_eq!(state.get(snap_id, TrackedPaintProp::LineOpacity), None);
    assert_eq!(
        state.get(delayed_id, TrackedPaintProp::FillOpacity),
        Some(0.0)
    );

    assert!(state.update(&style, 10.5, Duration::from_millis(180), true));
    assert_eq!(
        state.get(delayed_id, TrackedPaintProp::FillOpacity),
        Some(0.0),
        "must stay at start during 100ms delay"
    );

    assert!(state.update(&style, 10.5, Duration::from_millis(300), true));
    let mid = state
        .get(delayed_id, TrackedPaintProp::FillOpacity)
        .expect("midway after delay");
    assert!((mid - 0.5).abs() < 1e-3, "expected ~0.5, got {mid}");

    assert!(state.update(&style, 10.5, Duration::from_millis(400), true));
    assert!(!state.is_active());
    assert_eq!(state.get(delayed_id, TrackedPaintProp::FillOpacity), None);
}

#[test]
fn building_2d_to_3d_handoff_ramps_from_zero_and_defers_until_extrusion_is_resident() {
    let style: Style = serde_json::from_str(
        r##"{
            "version": 8,
            "sources": {},
            "layers": [
                {
                    "id": "building",
                    "type": "fill",
                    "source": "openmaptiles",
                    "source-layer": "building",
                    "minzoom": 13,
                    "maxzoom": 14,
                    "paint": { "fill-color": "#d8d4cd" }
                },
                {
                    "id": "building-3d",
                    "type": "fill-extrusion",
                    "source": "openmaptiles",
                    "source-layer": "building",
                    "minzoom": 14,
                    "paint": { "fill-extrusion-opacity": 0.8 }
                }
            ]
        }"##,
    )
    .expect("style parses");
    let b3d_id = StyleLayerId::intern("building-3d");
    let mut state = PaintTransitionState::default();

    assert!(!state.update_with_resident(&style, 13.91, Duration::ZERO, true, |_| false));

    // Crossing z=14.0 before z14 tiles upload holds pending state without active animation spin,
    // keeping 2D handoff active and building-3d at 0.0 until a resident z14 tile arrives.
    assert!(!state.update_with_resident(&style, 14.02, Duration::from_millis(100), true, |_| false));
    assert!(!state.is_active());
    assert!(state.has_pending_extrusion());
    assert!(state.is_extrusion_handoff_active());
    assert_eq!(
        state.get(b3d_id, TrackedPaintProp::FillExtrusionOpacity),
        Some(0.0)
    );

    // 400ms later (longer than a full 300ms fade!) the first z14 tile becomes resident: the
    // ramp re-anchors at t=500ms instead of having expired during tile loading.
    assert!(
        state.update_with_resident(&style, 14.02, Duration::from_millis(500), true, |id| id
            == b3d_id)
    );
    assert!(state.is_active());
    assert!(!state.has_pending_extrusion());
    assert!(state.is_extrusion_handoff_active());
    assert_eq!(
        state.get(b3d_id, TrackedPaintProp::FillExtrusionOpacity),
        Some(0.0)
    );
    assert_eq!(state.extrusion_opacity_progress(), Some(0.0));

    assert!(
        state.update_with_resident(&style, 14.02, Duration::from_millis(650), true, |id| id
            == b3d_id)
    );
    let mid = state
        .get(b3d_id, TrackedPaintProp::FillExtrusionOpacity)
        .expect("mid handoff opacity");
    let prog = state.extrusion_opacity_progress().expect("mid progress");
    assert!((mid - 0.4).abs() < 1e-3, "expected ~0.4, got {mid}");
    assert!((prog - 0.5).abs() < 1e-3, "expected ~0.5, got {prog}");

    assert!(
        state.update_with_resident(&style, 14.02, Duration::from_millis(800), true, |id| id
            == b3d_id)
    );
    assert!(!state.is_active());
    assert!(!state.is_extrusion_handoff_active());
    assert_eq!(
        state.get(b3d_id, TrackedPaintProp::FillExtrusionOpacity),
        None
    );
}

#[test]
fn rapid_zoom_past_minzoom_completes_extrusion_fade_without_ghosting() {
    let style: Style = serde_json::from_str(
        r##"{
            "version": 8,
            "sources": {},
            "layers": [{
                "id": "building-3d",
                "type": "fill-extrusion",
                "source": "openmaptiles",
                "source-layer": "building",
                "minzoom": 14,
                "paint": { "fill-extrusion-opacity": 0.8 }
            }]
        }"##,
    )
    .expect("style parses");
    let b3d_id = StyleLayerId::intern("building-3d");
    let mut state = PaintTransitionState::default();

    assert!(!state.update_with_resident(&style, 13.5, Duration::ZERO, true, |id| id == b3d_id));
    // Rapid jump straight into deep street zoom (>= minzoom + 1.0) renders solid immediately.
    state.update_with_resident(&style, 15.5, Duration::from_millis(16), true, |id| {
        id == b3d_id
    });
    assert!(!state.is_active());
    assert_eq!(
        state.get(b3d_id, TrackedPaintProp::FillExtrusionOpacity),
        None
    );

    // When a gentle cross into 14.02 begins fading, zooming quickly to z >= 15.0 completes it.
    let mut state2 = PaintTransitionState::default();
    state2.update_with_resident(&style, 13.95, Duration::ZERO, true, |id| id == b3d_id);
    assert!(
        state2.update_with_resident(&style, 14.02, Duration::from_millis(100), true, |id| id
            == b3d_id)
    );
    assert!(state2.is_active());
    state2.update_with_resident(&style, 15.1, Duration::from_millis(116), true, |id| {
        id == b3d_id
    });
    assert!(!state2.is_active());
    assert_eq!(
        state2.get(b3d_id, TrackedPaintProp::FillExtrusionOpacity),
        None
    );
}
