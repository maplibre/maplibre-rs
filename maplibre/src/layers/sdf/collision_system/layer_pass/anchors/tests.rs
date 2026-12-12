use super::tile_culled_on_globe;
use crate::{
    coords::{LatLon, WorldCoords, WorldTileCoords, Zoom, ZoomLevel},
    projection::ProjectionType,
    render::{projection::projection_data_for_view, view_state::ViewState},
    style::{expression::projection::ProjectionSpecification, Style, StyleDocument},
    window::PhysicalSize,
};

#[test]
fn globe_tile_culling_culls_backside_and_keeps_visible_and_coarse_tiles() {
    let style = Style::from_document(StyleDocument {
        projection: Some(ProjectionSpecification {
            projection_type: ProjectionType::Globe,
        }),
        ..Default::default()
    });
    let view = ViewState::new(
        PhysicalSize::new(800, 600).expect("viewport"),
        WorldCoords::from_lat_lon(LatLon::new(0.0, 0.0), Zoom::new(2.0)),
        Zoom::new(2.0),
        cgmath::Deg(0.0),
        cgmath::Rad(0.6435011087932844),
    );
    let projection = projection_data_for_view(&style, &view).expect("projection");
    let front_z2 = WorldTileCoords::from((2, 2, ZoomLevel::new(2)));
    let back_z3 = WorldTileCoords::from((0, 4, ZoomLevel::new(3)));
    let root_z0 = WorldTileCoords::from((0, 0, ZoomLevel::new(0)));

    assert!(!tile_culled_on_globe(front_z2, &projection));
    assert!(tile_culled_on_globe(back_z3, &projection));
    assert!(!tile_culled_on_globe(root_z0, &projection));
}

#[test]
fn perspective_density_attenuation_matches_nadir_oblique_and_horizon() {
    let projection = crate::render::projection::ShaderProjectionData {
        center_clip_w: 100.0,
        ..Default::default()
    };

    let nadir = cgmath::Vector4::new(0.0, 0.0, 0.0, 100.0);
    assert!(
        (super::perspective::perspective_local_zoom_offset(nadir, &projection) - 0.0).abs() < 1e-12
    );
    assert!((super::perspective_horizon_fade(nadir, &projection) - 1.0).abs() < 1e-6);

    let oblique = cgmath::Vector4::new(0.0, 0.0, 0.0, 400.0);
    assert!(
        (super::perspective::perspective_local_zoom_offset(oblique, &projection) - (-3.0)).abs()
            < 1e-12
    );
    let mid_fade = super::perspective_horizon_fade(oblique, &projection);
    assert!(mid_fade > 0.0 && mid_fade < 1.0, "fade={mid_fade}");

    let foreground_2x = cgmath::Vector4::new(0.0, 0.0, 0.0, 50.0);
    assert!(
        (super::perspective::perspective_local_zoom_offset(foreground_2x, &projection) - 1.0).abs()
            < 1e-12
    );
    let foreground_4x = cgmath::Vector4::new(0.0, 0.0, 0.0, 25.0);
    assert!(
        (super::perspective::perspective_local_zoom_offset(foreground_4x, &projection) - 2.0).abs()
            < 1e-12
    );

    let horizon = cgmath::Vector4::new(0.0, 0.0, 0.0, 500.0);
    assert_eq!(super::perspective_horizon_fade(horizon, &projection), 0.0);
}

#[test]
fn perspective_density_layer_admits_pitched_foreground_and_orders_closest_first() {
    use crate::{
        euclid::{Box2D, Point2D},
        render::resource::OverAlignedVertexBuffer,
        sdf::{Feature, SymbolLayerData},
        style::{Style, StyleLayerId},
    };

    let style: Style = serde_json::from_str(
        r#"{
            "version": 8,
            "sources": {},
            "layers": [{
                "id": "aero-local",
                "type": "symbol",
                "source": "aero",
                "minzoom": 6.5,
                "metadata": { "maplibre-rs:perspective-density": true }
            }]
        }"#,
    )
    .expect("style parses");
    let layer_spec = &style.layers[0];
    assert!(!layer_spec.symbol_visible_at(5.5, 0.0));
    assert!(layer_spec.symbol_visible_at(5.5, 50.0_f64.to_radians()));

    let view = ViewState::new(
        PhysicalSize::new(800, 600).expect("viewport"),
        WorldCoords::from_lat_lon(LatLon::new(40.0, -75.0), Zoom::new(6.0)),
        Zoom::new(6.0),
        cgmath::Deg(60.0),
        cgmath::Rad(0.6435011087932844),
    );
    let flat_style = Style::default();
    let projection = projection_data_for_view(&flat_style, &view).expect("projection");
    let coords = WorldTileCoords::from((18, 24, ZoomLevel::new(6)));

    let feature_at = |x: f32, y: f32| {
        let mut feat = Feature {
            parts: [None; 3],
            data: Default::default(),
            bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(1.0, 1.0)),
            indices: 0..0,
            text_anchor: Point2D::new(x, y),
            anchor_shifts: Vec::new(),
            text_sets: Vec::new(),
            anchor_sets: Vec::new(),
            text_colors: Vec::new(),
            fallback: false,
            repeat_key: None,
            str: "KABE".into(),
            line: None,
        };
        feat.data.sort_key = 40.0;
        feat
    };
    // Horizon north (smaller tile Y) first in tile order, foreground south (larger tile Y) second.
    let data = SymbolLayerData {
        atlas: None,
        coords,
        source_layer: String::new(),
        style_layer_id: "aero-local".into(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![feature_at(2048.0, 400.0), feature_at(2048.0, 3600.0)],
    };
    let history = super::super::super::temporal::PlacementHistory::default();
    let projectors = [None];
    let ordered = super::ordered_features(
        &[&data],
        StyleLayerId::intern("aero-local"),
        &[false],
        &history,
        Some((&view, &projection, &projectors)),
    );
    assert_eq!(
        ordered.len(),
        2,
        "both horizon and foreground features should be ordered"
    );
    assert_eq!(
        ordered[0].1, 1,
        "closer foreground feature must place before equal-priority horizon feature"
    );
}

#[test]
fn coarse_ancestor_does_not_outrank_or_duplicate_finer_tile_when_pitched() {
    use crate::{
        euclid::{Box2D, Point2D},
        render::resource::OverAlignedVertexBuffer,
        sdf::{Feature, SymbolLayerData},
        style::StyleLayerId,
    };

    let view = ViewState::new(
        PhysicalSize::new(1024, 705).expect("viewport"),
        WorldCoords::from_lat_lon(LatLon::new(39.3584, -120.2356), Zoom::new(10.5)),
        Zoom::new(10.5),
        cgmath::Deg(3.24),
        cgmath::Rad(81.86_f64.to_radians()),
    );
    let flat_style = Style::default();
    let projection = projection_data_for_view(&flat_style, &view).expect("projection");

    let fine_coords = WorldTileCoords::from((169, 390, ZoomLevel::new(10)));
    let coarse_coords = WorldTileCoords::from((0, 0, ZoomLevel::new(0)));

    let make_feat = |name: &str, sort_key: f32, x: f32, y: f32| {
        let mut feat = Feature {
            parts: [None; 3],
            data: Default::default(),
            bbox: Box2D::new(Point2D::new(0.0, 0.0), Point2D::new(1.0, 1.0)),
            indices: 0..0,
            text_anchor: Point2D::new(x, y),
            anchor_shifts: Vec::new(),
            text_sets: Vec::new(),
            anchor_sets: Vec::new(),
            text_colors: Vec::new(),
            fallback: false,
            repeat_key: None,
            str: name.into(),
            line: None,
        };
        feat.data.sort_key = sort_key;
        feat
    };

    // In fine tile (169, 390, z10), exact SWR is at tile center (2048, 2048).
    // Its z0 quantized copy at (676 + 1, 1560 + 2) is inside (169, 390, z10) (norm_x=677/4096 ->
    // 169.25 -> tile 169) and rounded south (+y, closer to camera -> smaller clip.w / eff_key).
    // A second border feature quantized across C's east edge into unloaded (170, 390, z10)
    // (x=680, y=1563 -> closer to camera) must still sort strictly AFTER fine_tile.
    // A third uncovered feature far south-east (x=720, y=1620) must be preserved.
    let fine_layer = SymbolLayerData {
        atlas: None,
        coords: fine_coords,
        source_layer: String::new(),
        style_layer_id: "aero-point-navaids".into(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![make_feat("SWR_EXACT", 228.0, 2048.0, 2048.0)],
    };
    let coarse_layer = SymbolLayerData {
        atlas: None,
        coords: coarse_coords,
        source_layer: String::new(),
        style_layer_id: "aero-point-navaids".into(),
        buffer: OverAlignedVertexBuffer::empty(),
        features: vec![
            make_feat("SWR_HIJACK", 228.0, 677.0, 1562.0),
            make_feat("BORDER_SNAP", 228.0, 680.0, 1563.0),
            make_feat("UNCOVERED", 228.0, 720.0, 1620.0),
        ],
    };

    let history = super::super::super::temporal::PlacementHistory::default();
    let projectors = [None, None];
    let layers = [&fine_layer, &coarse_layer];
    let layer_id = StyleLayerId::intern("aero-point-navaids");

    let ordered_pitched = super::ordered_features(
        &layers,
        layer_id,
        &[false, false],
        &history,
        Some((&view, &projection, &projectors)),
    );
    let pitched_names: Vec<&str> = ordered_pitched
        .iter()
        .map(|(_, _, f, _)| f.str.as_ref())
        .collect();
    assert!(
        !pitched_names.contains(&"SWR_HIJACK"),
        "covered coarse feature inside finer tile domain must be masked: {pitched_names:?}"
    );
    assert_eq!(
        pitched_names.first().copied(),
        Some("SWR_EXACT"),
        "finer leaf tile must place strictly before covered coarse ancestor: {pitched_names:?}"
    );
    assert!(
        pitched_names.contains(&"BORDER_SNAP") && pitched_names.contains(&"UNCOVERED"),
        "uncovered coarse fallback features should remain available: {pitched_names:?}"
    );

    let ordered_plain = super::ordered_features(&layers, layer_id, &[false, false], &history, None);
    let plain_names: Vec<&str> = ordered_plain
        .iter()
        .map(|(_, _, f, _)| f.str.as_ref())
        .collect();
    assert_eq!(plain_names, vec!["SWR_EXACT", "BORDER_SNAP", "UNCOVERED"]);
}
