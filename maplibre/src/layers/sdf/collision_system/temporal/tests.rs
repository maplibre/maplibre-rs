#![allow(clippy::expect_used, clippy::panic)]
use super::*;
use crate::{
    euclid::{Box2D, Point2D},
    render::resource::OverAlignedVertexBuffer,
};
fn layer(z: u8) -> SymbolLayerData {
    SymbolLayerData {
        atlas: None,
        coords: WorldTileCoords {
            x: 0,
            y: 0,
            z: z.into(),
        },
        source_layer: "place".into(),
        style_layer_id: "cities".into(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![],
    }
}
fn feature(anchor: f32) -> Feature {
    Feature {
        parts: [None; 3],
        data: Default::default(),
        bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(1.0, 1.0)),
        indices: 0..0,
        text_anchor: Point2D::new(anchor, anchor),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: "Innsbruck".into(),
        line: None,
    }
}
#[test]
fn parent_child_replacement_keeps_opacity_and_suppresses_the_duplicate() {
    let mut history = PlacementHistory::default();
    let parent = layer(12);
    let child = layer(13);
    let a = feature(1000.0);
    let b = feature(2000.0);
    let city_id = StyleLayerId::intern(&parent.style_layer_id);
    history.begin(Duration::ZERO);
    assert_eq!(history.opacity(&parent, &a, [true, false]), [0.0, 0.0]);
    history.begin(Duration::from_millis(350));
    assert_eq!(history.opacity(&parent, &a, [true, false]), [1.0, 0.0]);
    history.begin(Duration::from_millis(366));
    assert!(history.was_visible(city_id, child.coords, &b));
    assert!(
        !history.shown_elsewhere(city_id, child.coords, &b),
        "the first copy takes the label"
    );
    assert_eq!(history.opacity(&child, &b, [true, false]), [1.0, 0.0]);
    assert!(
        history.shown_elsewhere(city_id, parent.coords, &a),
        "the parent's copy is a duplicate this frame, so a query skips it"
    );
    assert_eq!(history.opacity(&parent, &a, [true, false]), [0.0, 0.0]);
}
#[test]
fn transient_collision_fades_instead_of_switching_off_and_history_expires() {
    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let feature = feature(1000.0);
    history.begin(Duration::ZERO);
    history.opacity(&layer, &feature, [true, false]);
    history.begin(Duration::from_millis(350));
    history.opacity(&layer, &feature, [true, false]);
    history.begin(Duration::from_millis(366));
    assert_eq!(history.opacity(&layer, &feature, [false, false])[0], 1.0);
    history.begin(Duration::from_millis(382));
    let alpha = history.opacity(&layer, &feature, [true, false])[0];
    assert!(alpha > 0.8 && alpha < 1.0);
    history.begin(Duration::from_secs(2));
    assert!(history.states.is_empty());
}
#[test]
fn distinct_features_of_one_tile_with_the_same_key_fade_on_their_own_results() {
    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let a = feature(1000.0);
    let b = feature(1002.0);
    history.begin(Duration::ZERO);
    history.opacity(&layer, &a, [true, false]);
    history.opacity(&layer, &b, [false, false]);
    history.begin(Duration::from_millis(350));
    assert_eq!(history.opacity(&layer, &a, [true, false]), [1.0, 0.0]);
    assert_eq!(
        history.opacity(&layer, &b, [false, false]),
        [0.0, 0.0],
        "a collided feature is not drawn because its neighbour was placed"
    );
}
#[test]
fn placed_features_of_one_tile_with_the_same_key_are_each_drawn() {
    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let a = feature(1000.0);
    let b = feature(1002.0);
    history.begin(Duration::ZERO);
    history.opacity(&layer, &a, [true, false]);
    history.opacity(&layer, &b, [true, false]);
    history.begin(Duration::from_millis(350));
    assert_eq!(history.opacity(&layer, &a, [true, false]), [1.0, 0.0]);
    assert_eq!(
        history.opacity(&layer, &b, [true, false]),
        [1.0, 0.0],
        "the second placed feature is not suppressed as a duplicate"
    );
}

#[test]
fn the_anchor_of_a_label_is_kept_until_it_has_faded_out() {
    let mut history = PlacementHistory::default();
    let (layer, feature) = (layer(12), feature(100.0));
    let layer_id = StyleLayerId::intern(&layer.style_layer_id);
    let mut frame = |millis: u64, shown: bool, anchor: Option<usize>| {
        history.begin(Duration::from_millis(millis));
        let previous = history.previous_anchor(layer_id, layer.coords, &feature);
        history.opacity(&layer, &feature, [shown, false]);
        history.remember_anchor(layer_id, layer.coords, &feature, anchor);
        previous
    };
    assert_eq!(frame(0, true, Some(1)), None);
    assert_eq!(frame(80, true, Some(1)), Some(1));
    assert_eq!(
        frame(96, false, None),
        Some(1),
        "a label that loses its place fades out from it"
    );
    assert_eq!(
        frame(112, false, None),
        Some(1),
        "and keeps its anchor while it fades"
    );
    assert_eq!(frame(1000, false, None), Some(1), "until it has faded out");
    assert_eq!(
        frame(1016, false, None),
        None,
        "a hidden label has no anchor to keep"
    );
}

#[test]
fn clock_rebases_when_idle_past_one_million_ms_and_keeps_settled_state() {
    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let feature = feature(1000.0);
    // Advance past 1_000_000 ms across active/settled transitions while staying continuously visible.
    let mut t = 0_u64;
    history.begin_with_duration(Duration::from_millis(t), Duration::from_millis(200));
    history.opacity(&layer, &feature, [true, false]);
    while history.clock_ms < 1_000_000.0 {
        t += 500;
        history.begin_with_duration(Duration::from_millis(t), Duration::from_millis(200));
        history.opacity(&layer, &feature, [true, false]);
    }
    assert!(history.rebase_clock_if_idle());
    assert_eq!(history.clock_ms, 0.0);
    assert_eq!(history.effective_shader_time_ms(), 4.0);
    history.begin_with_duration(Duration::from_millis(t + 16), Duration::from_millis(200));
    assert_eq!(history.opacity(&layer, &feature, [true, false]), [1.0, 0.0]);
}

#[test]
fn quantized_start_ticks_floor_and_settled_shader_time_clears_4ms_step() {
    let meta = crate::render::shaders::SDFShaderFeatureMetadata::from_placement(
        crate::render::shaders::SymbolPlacementMetadata {
            target_opacity: 0.0,
            elevation: 0.0,
            start_opacity: 1.0,
            start_time_ms: 10.9,
            shift: [0.0, 0.0],
            color: [1.0; 4],
            halo: [0.0; 4],
            params: [12.0, 0.0, 0.0, 1.0],
        },
    );
    assert_eq!(meta.start_time_ms(), 8.0, "floor(10.9 * 0.25) * 4 == 8.0");

    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let feature = feature(1000.0);
    history.begin_with_duration(Duration::ZERO, Duration::from_millis(160));
    history.opacity(&layer, &feature, [true, false]);
    history.begin_with_duration(Duration::from_millis(200), Duration::from_millis(160));
    history.opacity(&layer, &feature, [true, false]);
    assert!(history.effective_shader_time_ms() >= history.fade_until_ms + 4.0);
}

#[test]
fn fade_duration_over_one_second_retains_fading_state() {
    let mut history = PlacementHistory::default();
    let layer = layer(12);
    let feature = feature(1000.0);
    let fade = Duration::from_secs(2);
    history.begin_with_duration(Duration::ZERO, fade);
    assert_eq!(history.opacity(&layer, &feature, [true, false])[0], 0.0);
    history.begin_with_duration(Duration::from_millis(1500), fade);
    let mid = history.opacity(&layer, &feature, [true, false])[0];
    assert!(
        mid > 0.7 && mid < 0.8,
        "expected ~0.75 opacity at 1.5s/2s, got {mid}"
    );
}

fn line_feature(
    z: u8,
    tile_x: i32,
    anchor: f32,
    id: Option<u64>,
    p0: [f32; 2],
    p1: [f32; 2],
) -> (SymbolLayerData, Feature) {
    let f = Feature {
        parts: [None; 3],
        data: crate::sdf::SymbolFeatureData {
            id,
            ..Default::default()
        },
        bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(1.0, 1.0)),
        indices: 0..0,
        text_anchor: Point2D::new(anchor, anchor),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: None,
        str: "Broadway".into(),
        line: Some(crate::sdf::LineLabel {
            polyline: std::sync::Arc::from([p0, p1]),
            anchor_distance: 0.0,
            glyph_offsets: Vec::new(),
            image_sizes: Vec::new(),
            first_glyph_index: 0,
            text_offset_y: 0.0,
        }),
    };
    let mut l = layer(z);
    l.coords.x = tile_x;
    l.style_layer_id = "roads".into();
    (l, f)
}

#[test]
fn default_fade_duration_is_300ms() {
    let mut history = PlacementHistory::default();
    let layer = layer(14);
    let feat = feature(1000.0);
    history.begin(Duration::ZERO);
    assert_eq!(history.fade_duration_ms(), 300.0);
    assert_eq!(history.opacity(&layer, &feat, [true, false])[0], 0.0);
    history.begin(Duration::from_millis(150));
    let mid = history.opacity(&layer, &feat, [true, false])[0];
    assert!(
        (mid - 0.5).abs() < 0.05,
        "expected ~0.5 at 150ms/300ms, got {mid}"
    );
    history.begin(Duration::from_millis(300));
    assert_eq!(history.opacity(&layer, &feat, [true, false])[0], 1.0);
}

#[test]
fn cross_zoom_line_label_with_shifted_anchor_cross_fades_instead_of_teleporting() {
    let mut history = PlacementHistory::default();
    // Same road name on z13 -> z14 with anchor shifted far along the polyline must not inherit
    // `FadeRamp` opacity (which would teleport the label across the highway).
    let (z13, road13) = line_feature(13, 0, 100.0, Some(101), [100.0, 100.0], [3900.0, 100.0]);
    let (z14, road14) = line_feature(14, 1, 3200.0, Some(999), [0.0, 200.0], [4096.0, 200.0]);
    history.begin(Duration::ZERO);
    history.opacity(&z13, &road13, [true, false]);
    history.begin(Duration::from_millis(320));
    assert_eq!(history.opacity(&z13, &road13, [true, false])[0], 1.0);
    history.begin(Duration::from_millis(340));
    // Old z13 anchor fades out while the newly shifted z14 anchor starts at 0.0 and fades in.
    assert_eq!(history.opacity(&z14, &road14, [true, false])[0], 0.0);
    assert!(history.opacity(&z13, &road13, [false, false])[0] > 0.9);
    history.begin(Duration::from_millis(490));
    let mid_in = history.opacity(&z14, &road14, [true, false])[0];
    let mid_out = history.opacity(&z13, &road13, [false, false])[0];
    assert!(
        (mid_in - 0.5).abs() < 0.05 && (mid_out - 0.5).abs() < 0.05,
        "expected ~0.5 cross-fade, got in={mid_in}, out={mid_out}"
    );
}

#[test]
fn cross_zoom_line_label_with_matching_anchor_preserves_continuity() {
    let mut history = PlacementHistory::default();
    // Same world anchor within 1/256 tile across z13 -> z14 inherits continuous opacity.
    let (z13, road13) = line_feature(13, 0, 2000.0, Some(101), [0.0, 100.0], [4096.0, 100.0]);
    let (z14, road14) = line_feature(14, 0, 4000.0, Some(999), [0.0, 200.0], [4096.0, 200.0]);
    history.begin(Duration::ZERO);
    history.opacity(&z13, &road13, [true, false]);
    history.begin(Duration::from_millis(320));
    assert_eq!(history.opacity(&z13, &road13, [true, false])[0], 1.0);
    history.begin(Duration::from_millis(340));
    assert_eq!(history.opacity(&z14, &road14, [true, false])[0], 1.0);
}

#[test]
fn reanchor_epoch_ramps_shifts_newly_started_fades_to_commit_clock() {
    let mut history = PlacementHistory::default();
    let layer_data = layer(14);
    let older = feature(500.0);
    let newer = feature(1500.0);
    let layer_id = StyleLayerId::intern(&layer_data.style_layer_id);

    // Epoch 1 starts at 0ms and keeps an older symbol fading from 0ms.
    history.begin_with_duration(Duration::ZERO, Duration::from_millis(300));
    history.fade_ramps(layer_id, &layer_data, &older, [true, false]);

    // Epoch 2 starts at 60ms, slices across frames until 150ms, and introduces `newer`.
    history.begin_with_duration(Duration::from_millis(60), Duration::from_millis(300));
    let epoch_start = history.clock_ms();
    history.fade_ramps(layer_id, &layer_data, &older, [true, false]);
    history.fade_ramps(layer_id, &layer_data, &newer, [true, false]);
    history.advance_clock(Duration::from_millis(150));
    let commit_ms = history.reanchor_epoch_ramps_to_commit(epoch_start);
    assert_eq!(commit_ms, 150.0);

    let older_state = history
        .find_state(layer_id, layer_data.coords, &older)
        .expect("older");
    let newer_state = history
        .find_state(layer_id, layer_data.coords, &newer)
        .expect("newer");
    assert_eq!(
        older_state.ramps()[0].start_time_ms,
        0.0,
        "older ramp stays anchored"
    );
    assert_eq!(
        newer_state.ramps()[0].start_time_ms,
        150.0,
        "new ramp starts at commit"
    );
    assert_eq!(newer_state.ramps()[0].at(150.0, 300.0), 0.0);
}

#[test]
fn same_zoom_adjacent_tile_line_labels_do_not_suppress_each_other() {
    let mut history = PlacementHistory::default();
    let (west, road_w) = line_feature(14, 8191, 2048.0, None, [0.0, 2048.0], [4096.0, 2048.0]);
    let (east, road_e) = line_feature(14, 8192, 2048.0, None, [0.0, 2048.0], [4096.0, 2048.0]);
    let roads_id = StyleLayerId::intern(&west.style_layer_id);

    history.begin(Duration::ZERO);
    assert_eq!(history.opacity(&west, &road_w, [true, false]), [0.0, 0.0]);
    assert!(!history.shown_elsewhere(roads_id, east.coords, &road_e));
    assert_eq!(history.opacity(&east, &road_e, [true, false]), [0.0, 0.0]);

    history.begin(Duration::from_millis(350));
    assert_eq!(history.opacity(&west, &road_w, [true, false])[0], 1.0);
    assert!(!history.shown_elsewhere(roads_id, east.coords, &road_e));
    assert_eq!(history.opacity(&east, &road_e, [true, false])[0], 1.0);
}

#[test]
fn cross_zoom_point_label_keeps_continuity_when_feature_id_differs_or_drifts_within_cell() {
    let mut history = PlacementHistory::default();
    let mut z11 = layer(11);
    z11.coords = WorldTileCoords {
        x: 1051,
        y: 673,
        z: 11.into(),
    };
    let mut z12 = layer(12);
    z12.coords = WorldTileCoords {
        x: 2102,
        y: 1346,
        z: 12.into(),
    };
    let mut feat_z11 = feature(100.0);
    feat_z11.str = "Amsterdam".into();
    feat_z11.data.id = Some(101);

    // Child tile shifts by 12/4096 at z11 (100 -> 200 + 24 = 224 in z12) and drops feature ID.
    let mut feat_z12 = feature(224.0);
    feat_z12.str = "Amsterdam".into();
    feat_z12.data.id = None;

    history.begin(Duration::ZERO);
    history.opacity(&z11, &feat_z11, [true, false]);
    history.begin(Duration::from_millis(320));
    assert_eq!(history.opacity(&z11, &feat_z11, [true, false])[0], 1.0);
    history.begin(Duration::from_millis(340));
    assert_eq!(
        history.opacity(&z12, &feat_z12, [true, false])[0],
        1.0,
        "cross-zoom point label must not blink off to 0.0 when MVT id changes or drifts <= 1/256 tile"
    );

    // Distinct point labels on the same zoom/tile remain independent by feature ID.
    let mut other_same_zoom = feature(224.0);
    other_same_zoom.str = "Amsterdam".into();
    other_same_zoom.data.id = Some(999);
    assert_eq!(
        history.opacity(&z12, &other_same_zoom, [true, false])[0],
        0.0
    );
}

#[test]
fn cross_zoom_country_label_keeps_continuity_across_generalized_centroid_shift() {
    let mut history = PlacementHistory::default();
    let mut z3 = layer(3);
    z3.style_layer_id = "country-labels".into();
    z3.coords = WorldTileCoords {
        x: 2,
        y: 3,
        z: 3.into(),
    };
    let mut z4 = layer(4);
    z4.style_layer_id = "country-labels".into();
    z4.coords = WorldTileCoords {
        x: 4,
        y: 6,
        z: 4.into(),
    };
    let mut feat_z3 = feature(1000.0);
    feat_z3.str = "United States".into();
    feat_z3.data.id = Some(10);

    // Parent 1000/4096 maps to 2000/4096 in child z4; generalized centroid shifts by 120 child units (= 60 coarse units).
    let mut feat_z4 = feature(2120.0);
    feat_z4.str = "United States".into();
    feat_z4.data.id = Some(99);

    history.begin(Duration::ZERO);
    history.opacity(&z3, &feat_z3, [true, false]);
    history.begin(Duration::from_millis(320));
    assert_eq!(history.opacity(&z3, &feat_z3, [true, false])[0], 1.0);
    history.begin(Duration::from_millis(340));
    assert_eq!(
        history.opacity(&z4, &feat_z4, [true, false])[0],
        1.0,
        "country/state label must not blink off across zoom tiles when centroid drifts <= 1/32 tile"
    );
}
