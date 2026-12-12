#![allow(clippy::expect_used, clippy::panic)]
use super::*;

#[tokio::test]
async fn shared_height_uses_display_zoom_even_for_parent_symbol_geometry() {
    let mut expected = style(100., "ground");
    expected.zoom = Some(12.5);
    let expected_pixels = read_blocking(&fixture_map(expected.clone(), layers(&expected), 1).await);
    let mut value = serde_json::to_value(expected).expect("style");
    value["layers"][2]["layout"]["symbol-height-offset"] =
        serde_json::json!(["interpolate", ["linear"], ["zoom"], 12, 0, 13, 200]);
    let expression: Style = serde_json::from_value(value).expect("zoom height");
    let actual = read_blocking(&fixture_map(expression.clone(), layers(&expression), 1).await);
    assert!(colored_bounds(&actual, 0).0 > 70);
    assert_eq!(
        actual, expected_pixels,
        "parent tile zoom must not fix the symbol's height"
    );
}

#[tokio::test]
async fn rotated_text_keeps_antialiased_edges_without_msaa() {
    for angle in [0, 30, 60] {
        let mut value = serde_json::to_value(style(0., "ground")).expect("style");
        value["layers"][0]["paint"]["background-color"] = "#000000".into();
        value["layers"][2]["layout"]["text-rotate"] = angle.into();
        value["layers"][2]["paint"]["text-halo-width"] = 0.into();
        let style: Style = serde_json::from_value(value).expect("rotation");
        let pixels = read_blocking(&fixture_map(style.clone(), layers(&style), 1).await);
        assert!(
            colored_bounds(&pixels, 0).0 > 70,
            "stroke contrast at {angle} degrees"
        );
        let edges = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 110 && p[0] < 230 && p[1] < 70)
            .count();
        assert!(edges > 20, "subpixel coverage at {angle} degrees: {edges}");
    }
}

#[tokio::test]
async fn zero_width_halo_does_not_tint_antialiased_text_edges() {
    let mut value = serde_json::to_value(style(0., "ground")).expect("style");
    value["layers"][2]["paint"]["text-halo-width"] = 0.into();
    let opaque: Style = serde_json::from_value(value.clone()).expect("opaque halo");
    let opaque_pixels = read_blocking(&fixture_map(opaque.clone(), layers(&opaque), 1).await);
    value["layers"][2]["paint"]["text-halo-color"] = "transparent".into();
    let clear: Style = serde_json::from_value(value).expect("clear halo");
    let clear_pixels = read_blocking(&fixture_map(clear.clone(), layers(&clear), 1).await);
    assert_eq!(
        opaque_pixels, clear_pixels,
        "zero-width halo must not thicken the glyph edges"
    );
}

fn application_label(id: &str, zoom: f64) -> Style {
    let (size, halo_width) = match id {
        "place_other" => {
            let t = ((zoom - 14.0) / (19.0 - 14.0)).clamp(0.0, 1.0);
            (12.0 + t * (14.0 - 12.0), 1.0)
        }
        "place_city_large" => {
            let t = ((zoom - 5.0) / (10.0 - 5.0)).clamp(0.0, 1.0);
            (19.0 + t * (25.0 - 19.0), 1.2)
        }
        other => panic!("unknown place fixture: {other}"),
    };
    let mut value = serde_json::to_value(style(0., "ground")).expect("fixture");
    value["pitch"] = 0.into();
    value["layers"][0]["paint"]["background-color"] = "#889988".into();
    let label = &mut value["layers"][2];
    label["layout"]["text-size"] = size.into();
    label["layout"]
        .as_object_mut()
        .expect("layout")
        .remove("icon-image");
    label["paint"] = serde_json::json!({
        "text-color": "#243740",
        "text-halo-blur": 0.2,
        "text-halo-color": "#eef0e7",
        "text-halo-width": halo_width,
    });
    // The fixed tile and bundled glyph atlas isolate paint from network and camera coverage.
    label["layout"]["text-font"] = serde_json::json!(["Open Sans Regular"]);
    serde_json::from_value(value).expect("application label fixture")
}

#[tokio::test]
async fn application_halos_preserve_strokes_at_small_large_and_intermediate_sizes() {
    let capture = std::env::var_os("MAPLIBRE_TEST_CAPTURE_DIR").map(std::path::PathBuf::from);
    for (id, zoom) in [
        ("place_other", 14.),
        ("place_other", 16.5),
        ("place_other", 19.),
        ("place_city_large", 5.),
        ("place_city_large", 7.5),
        ("place_city_large", 10.),
    ] {
        let style = application_label(id, zoom);
        let actual = assert_halo_preserves_strokes(style, &format!("{id} at {zoom}")).await;
        if let Some(path) = &capture {
            std::fs::create_dir_all(path).expect("capture directory");
            image::save_buffer(
                path.join(format!("{id}-{zoom}.png")),
                &actual,
                SIZE,
                SIZE,
                image::ColorType::Rgba8,
            )
            .expect("label capture");
        }
    }
}

async fn assert_halo_preserves_strokes(style: Style, case: &str) -> Vec<u8> {
    let actual = read_blocking(&fixture_map(style.clone(), layers(&style), 1).await);
    let mut clear = serde_json::to_value(style).expect("style");
    clear["layers"][2]["paint"]["text-halo-width"] = 0.into();
    let clear: Style = serde_json::from_value(clear).expect("no halo");
    let baseline = read_blocking(&fixture_map(clear.clone(), layers(&clear), 1).await);
    let bg = [136_u8, 153, 136];
    let halo_rgb = [238_u8, 240, 231];
    let mut strokes = 0_usize;
    let mut halo_pixels = 0_usize;
    for (with_halo, without) in actual
        .as_chunks::<4>()
        .0
        .iter()
        .zip(baseline.as_chunks::<4>().0.iter())
    {
        // GL JS EDGE_GAMMA leaves 12px Open Sans stroke centers around 80–90% coverage over the background.
        if without[0] <= 56 && without[1] <= 75 && without[2] <= 80 {
            strokes = strokes.wrapping_add(1);
            let alpha = ((f32::from(bg[0]) - f32::from(without[0])) / f32::from(bg[0] - 36))
                .clamp(0.0, 1.0);
            for c in 0..3 {
                let max_halo_bleed =
                    ((1.0 - alpha) * f32::from(halo_rgb[c] - bg[c])).ceil() as u8 + 6;
                assert!(
                    with_halo[c] + 2 >= without[c]
                        && with_halo[c] <= without[c].saturating_add(max_halo_bleed),
                    "halo covers interior: {case}: {with_halo:?} vs {without:?}"
                );
            }
        }
        if with_halo[..3]
            .iter()
            .zip(without)
            .any(|(a, b)| a.abs_diff(*b) > 20)
        {
            halo_pixels = halo_pixels.wrapping_add(1);
        }
    }
    assert!(strokes > 0, "missing interior strokes: {case}: {strokes}");
    assert!(halo_pixels > 20, "missing halo: {case}: {halo_pixels}");
    actual
}

#[tokio::test]
async fn negative_letter_spacing_keeps_halos_below_adjacent_strokes() {
    let mut value = serde_json::to_value(application_label("place_other", 19.)).expect("style");
    value["layers"][2]["layout"]["text-letter-spacing"] = (-0.2).into();
    let style: Style = serde_json::from_value(value).expect("overlapping glyphs");
    assert_halo_preserves_strokes(style, "negative letter spacing").await;
}

#[tokio::test]
async fn translucent_halo_attenuates_ring_by_halo_alpha() {
    let mut value = serde_json::to_value(style(0., "ground")).expect("style");
    value["pitch"] = 0.into();
    value["layers"][0]["paint"]["background-color"] = "#000000".into();
    value["layers"][2]["layout"]
        .as_object_mut()
        .expect("layout")
        .remove("icon-image");
    value["layers"][2]["layout"]["text-size"] = 14.into();
    value["layers"][2]["layout"]["text-letter-spacing"] = 0.5.into();
    value["layers"][2]["paint"]["text-color"] = "rgba(255, 0, 0, 0.0)".into();
    value["layers"][2]["paint"]["text-halo-width"] = 2.0.into();
    value["layers"][2]["paint"]["text-halo-color"] = "rgba(255, 255, 255, 1.0)".into();
    let opaque: Style = serde_json::from_value(value.clone()).expect("opaque halo");
    let opaque_px = read_blocking(&fixture_map(opaque.clone(), layers(&opaque), 1).await);
    value["layers"][2]["paint"]["text-halo-color"] = "rgba(255, 255, 255, 0.5)".into();
    let half: Style = serde_json::from_value(value).expect("half halo");
    let half_px = read_blocking(&fixture_map(half.clone(), layers(&half), 1).await);
    let max_r = half_px
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0])
        .max()
        .unwrap_or(0);
    let sum_opaque: u64 = opaque_px
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u64::from(p[0]))
        .sum();
    let sum_half: u64 = half_px
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u64::from(p[0]))
        .sum();
    assert!(sum_opaque > 0 && sum_half > 800, "missing translucent halo");
    assert!(
        max_r <= 132,
        "translucent halo was not attenuated: max_r={max_r}"
    );
    let ratio = sum_half as f64 / sum_opaque as f64;
    assert!(
        (0.45..=0.55).contains(&ratio),
        "expected ~0.5x halo luminance ratio, got {ratio:.3}"
    );
}

#[tokio::test]
async fn small_rotated_text_keeps_smooth_antialiased_strokes() {
    let mut value = serde_json::to_value(style(0., "ground")).expect("style");
    value["pitch"] = 0.into();
    value["layers"][0]["paint"]["background-color"] = "#000000".into();
    value["layers"][2]["layout"]["text-size"] = 14.into();
    value["layers"][2]["layout"]["text-rotate"] = 35.into();
    value["layers"][2]["paint"]["text-color"] = "#ffffff".into();
    value["layers"][2]["paint"]["text-halo-width"] = 0.into();
    let style: Style = serde_json::from_value(value).expect("small rotated text");
    let pixels = read_blocking(&fixture_map(style.clone(), layers(&style), 1).await);
    let stroke_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 140)
        .count();
    let aa_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 40 && p[0] < 215)
        .count();
    assert!(
        stroke_pixels > 40,
        "expected visible strokes: {stroke_pixels}"
    );
    assert!(
        aa_pixels > 25,
        "expected smooth AA edge pixels: {aa_pixels}"
    );
}
