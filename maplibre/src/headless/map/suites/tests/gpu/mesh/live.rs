//! Live-worker GPU tests verifying runtime `set_paint_property` replacement (T1),
//! `set_filter` clearing and restore (T2), and `set_feature_state` / `remove_feature_state` (T3).

use mlt_core::HeightMode;
use serde_json::json;

use super::fixtures::{
    base_mesh_style, build_live_mesh_map, count_green_pixels, count_red_pixels,
    encode_box_tile_with_spec, settle_live_frames, tile_point_lat_lon, tile_z15, BoxFeatureSpec,
};
use crate::style::feature_state::FeatureStateTarget;

#[tokio::test]
async fn set_paint_property_replaces_resident_mesh_color_on_gpu() {
    let coords = tile_z15();
    let bytes = encode_box_tile_with_spec(BoxFeatureSpec {
        bounds: [1880, 1880, 2216, 2216],
        z_range: [0, 40],
        mode: HeightMode::Absolute,
        override_wall_color: None,
        id: Some(1),
        kind: None,
    });
    let style = base_mesh_style(false, false, "#080808", json!({"mesh-color": "#ff0000"}));
    let mut map = build_live_mesh_map(
        style,
        coords,
        tile_point_lat_lon(coords, 2048.0, 2048.0),
        15.0,
        bytes,
    )
    .await;

    let initial = settle_live_frames(&mut map, |px| count_red_pixels(px) > 100).await;
    assert!(
        count_red_pixels(&initial) > 100 && count_green_pixels(&initial) == 0,
        "initial render must show red mesh pixels only"
    );

    map.mutate_style(|s| s.set_paint_property("landmarks-3d", "mesh-color", json!("#00ff00")))
        .expect("set mesh-color");

    let updated = settle_live_frames(&mut map, |px| {
        count_green_pixels(px) > 100 && count_red_pixels(px) == 0
    })
    .await;
    assert!(
        count_green_pixels(&updated) > 100,
        "updated render must show new green mesh color, got {}",
        count_green_pixels(&updated)
    );
    assert_eq!(
        count_red_pixels(&updated),
        0,
        "no old red mesh pixels may remain after mesh-color edit"
    );
}

#[tokio::test]
async fn set_filter_clears_resident_mesh_and_restores_when_reverted() {
    let coords = tile_z15();
    let bytes = encode_box_tile_with_spec(BoxFeatureSpec {
        bounds: [1880, 1880, 2216, 2216],
        z_range: [0, 40],
        mode: HeightMode::Absolute,
        override_wall_color: None,
        id: Some(7),
        kind: Some("tower"),
    });
    let style = base_mesh_style(false, false, "#080808", json!({"mesh-color": "#00ff00"}));
    let mut map = build_live_mesh_map(
        style,
        coords,
        tile_point_lat_lon(coords, 2048.0, 2048.0),
        15.0,
        bytes,
    )
    .await;

    let initial = settle_live_frames(&mut map, |px| count_green_pixels(px) > 100).await;
    assert!(
        count_green_pixels(&initial) > 100,
        "mesh must draw initially"
    );

    map.mutate_style(|s| {
        s.set_filter(
            "landmarks-3d",
            Some(json!(["==", ["get", "kind"], "missing"])),
        )
    })
    .expect("set rejecting filter");

    let cleared = settle_live_frames(&mut map, |px| count_green_pixels(px) == 0).await;
    assert_eq!(
        count_green_pixels(&cleared),
        0,
        "filtered-out mesh layer must leave zero drawn mesh pixels"
    );

    map.mutate_style(|s| {
        s.set_filter(
            "landmarks-3d",
            Some(json!(["==", ["get", "kind"], "tower"])),
        )
    })
    .expect("restore matching filter");

    let restored = settle_live_frames(&mut map, |px| count_green_pixels(px) > 100).await;
    assert!(
        count_green_pixels(&restored) > 100,
        "restored filter must bring mesh pixels back"
    );
}

#[tokio::test]
async fn feature_state_set_and_remove_recolors_mesh_via_worker_refresh() {
    let coords = tile_z15();
    let bytes = encode_box_tile_with_spec(BoxFeatureSpec {
        bounds: [1880, 1880, 2216, 2216],
        z_range: [0, 40],
        mode: HeightMode::Absolute,
        override_wall_color: None,
        id: Some(42),
        kind: None,
    });
    let style = base_mesh_style(
        false,
        false,
        "#080808",
        json!({
            "mesh-color": [
                "case",
                ["boolean", ["feature-state", "hover"], false],
                "#ff0000",
                "#00ff00"
            ]
        }),
    );
    let mut map = build_live_mesh_map(
        style,
        coords,
        tile_point_lat_lon(coords, 2048.0, 2048.0),
        15.0,
        bytes,
    )
    .await;

    let initial = settle_live_frames(&mut map, |px| count_green_pixels(px) > 100).await;
    assert!(
        count_green_pixels(&initial) > 100 && count_red_pixels(&initial) == 0,
        "default feature-state must render green"
    );

    let mut hover = serde_json::Map::new();
    hover.insert("hover".to_owned(), json!(true));
    map.set_feature_state(FeatureStateTarget::vector("v", "landmarks"), 42_u64, hover);

    let hovered = settle_live_frames(&mut map, |px| {
        count_red_pixels(px) > 100 && count_green_pixels(px) == 0
    })
    .await;
    assert!(
        count_red_pixels(&hovered) > 100 && count_green_pixels(&hovered) == 0,
        "setFeatureState(hover=true) must turn the mesh red"
    );

    map.remove_feature_state(
        &FeatureStateTarget::vector("v", "landmarks"),
        Some(42_u64.into()),
        Some("hover"),
    );

    let cleared = settle_live_frames(&mut map, |px| {
        count_green_pixels(px) > 100 && count_red_pixels(px) == 0
    })
    .await;
    assert!(
        count_green_pixels(&cleared) > 100 && count_red_pixels(&cleared) == 0,
        "removeFeatureState must restore the mesh back to green"
    );
}
