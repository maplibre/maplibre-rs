#![allow(clippy::expect_used, clippy::panic)]
use prost::Message;

use super::*;

#[test]
fn glyph_subset_keeps_spaces_and_unicode_metrics_without_uploading_unused_letters() {
    let mut builder = AtlasBuilder::new();
    let glyphs = crate::sdf::glyphs::Glyphs::decode(
        include_bytes!("../../../../../data/0-255.pbf").as_slice(),
    )
    .expect("font");
    builder.glyph_subset("test", &glyphs, Some(&[32, 65, 233].into_iter().collect()));
    let atlas = builder.finish();
    let font = atlas.glyphs.get("test").expect("test font");
    assert_eq!(font.len(), 3);
    assert!(
        font.get(&32).is_some_and(|g| g.metrics[2] > 0.0),
        "spaces must advance the pen"
    );
    assert!(
        font.get(&233).is_some_and(|g| g.rect[2] > 0),
        "accented glyph must have pixels"
    );
    assert_eq!(
        font.get(&65).map(|g| g.metrics[1]),
        Some(-6.0),
        "PBF metrics use the map font baseline"
    );
}

#[test]
fn packing_a_short_sprite_does_not_erase_a_tall_glyph_and_borders_stay_clear() {
    let mut builder = AtlasBuilder::new();
    let tall = builder
        .pack(8, 80, &[255, 0, 0, 255].repeat(640))
        .expect("tall glyph");
    let short = builder
        .pack(8, 8, &[0, 255, 0, 128].repeat(64))
        .expect("short icon");
    assert!(builder.pack(u32::MAX, 1, &[]).is_none());
    let atlas = builder.finish();
    let pixel = |x, y| {
        let start = ((y * atlas.size[0] + x) * 4) as usize;
        atlas.pixels.get(start..start + 4)
    };
    assert_eq!(pixel(tall[0], tall[1] + 79), Some(&[255, 0, 0, 255][..]));
    assert_eq!(pixel(short[0], short[1]), Some(&[0, 255, 0, 128][..]));
    assert_eq!(pixel(short[0] - 1, short[1]), Some(&[0, 0, 0, 0][..]));
}

#[test]
fn worker_wire_roundtrip_preserves_exact_collision_ranges_and_anchor() {
    let feature = crate::sdf::Feature {
        data: crate::sdf::SymbolFeatureData {
            id: Some(42),
            properties: std::sync::Arc::new(
                [(
                    "name".into(),
                    crate::style::expression::Value::String("Zürich".into()),
                )]
                .into_iter()
                .collect(),
            ),
            sort_key: 3.5,
            geometry_type: crate::style::filter::GeometryType::Polygon,
            source_feature_index: Some(7),
        },
        parts: [
            Some(crate::sdf::placement_geometry::SymbolBounds {
                bounds: [-12.0, -8.0, 34.0, 16.0],
                height: 24.0,
                angle: 0.2,
                text: true,
            }),
            None,
            None,
        ],
        bbox: crate::euclid::Box2D::new(
            crate::euclid::Point2D::new(-12., -8.),
            crate::euclid::Point2D::new(34., 16.),
        ),
        indices: 6..30,
        text_anchor: crate::euclid::Point2D::new(123., 456.),
        anchor_shifts: Vec::new(),
        text_sets: Vec::new(),
        anchor_sets: Vec::new(),
        text_colors: Vec::new(),
        fallback: false,
        repeat_key: Some("Zürich\u{0}shield".into()),
        str: "Zürich".into(),
        line: Some(crate::sdf::LineLabel {
            polyline: [[0.0, 0.0], [500.0, 0.0]].into(),
            anchor_distance: 250.0,
            glyph_offsets: vec![-5.0, 5.0],
            image_sizes: vec![[0.0; 2], [30.0, 20.0]],
            first_glyph_index: 12,
            text_offset_y: 0.0,
        }),
    };
    let bytes = serde_json::to_vec(&wire::SymbolFeature::from(&feature)).expect("serialize");
    let decoded: wire::SymbolFeature = serde_json::from_slice(&bytes).expect("deserialize");
    let decoded = decoded.into_feature();
    assert_eq!(decoded.indices, feature.indices);
    assert_eq!(decoded.bbox, feature.bbox);
    assert_eq!(decoded.text_anchor, feature.text_anchor);
    assert_eq!(decoded.str, feature.str);
    assert_eq!(decoded.repeat_key, feature.repeat_key);
    assert_eq!(decoded.data.id, feature.data.id);
    assert_eq!(decoded.data.properties, feature.data.properties);
    assert_eq!(decoded.data.sort_key, feature.data.sort_key);
    assert_eq!(decoded.data.geometry_type, feature.data.geometry_type);
    let line = decoded.line.expect("the line the label follows");
    assert_eq!(&*line.polyline, &[[0.0, 0.0], [500.0, 0.0]]);
    assert_eq!(line.anchor_distance, 250.0);
    assert_eq!(line.glyph_offsets, [-5.0, 5.0]);
    assert_eq!(line.image_sizes, [[0.0; 2], [30.0, 20.0]]);
    assert_eq!(line.first_glyph_index, 12);
    assert_eq!(
        decoded.parts[0].as_ref().expect("bounds").bounds,
        [-12.0, -8.0, 34.0, 16.0]
    );
}

#[test]
fn the_default_sprite_has_no_prefix_and_others_take_their_id() {
    let style: crate::style::Style = serde_json::from_value(serde_json::json!({
        "version": 8, "sources": {}, "layers": [],
        "sprite": [
            {"id": "default", "url": "https://a.test/one"},
            {"id": "night", "url": "https://a.test/two"}
        ]
    }))
    .expect("style parses");
    assert_eq!(
        super::load::sprite_sources(style.sprite.as_ref()),
        [
            (String::new(), "https://a.test/one".to_string()),
            ("night:".to_string(), "https://a.test/two".to_string())
        ]
    );
}

#[test]
fn glyph_only_atlas_stays_alpha_only_and_upgrades_cleanly_on_sprite_pack() {
    let mut builder = AtlasBuilder::new();
    let glyphs = crate::sdf::glyphs::Glyphs::decode(
        include_bytes!("../../../../../data/0-255.pbf").as_slice(),
    )
    .expect("font");
    builder.glyph_subset("test", &glyphs, Some(&[65].into_iter().collect()));
    let alpha_atlas = builder.finish();
    assert!(alpha_atlas.alpha_only);
    assert_eq!(alpha_atlas.bytes_per_pixel(), 1);
    let glyph_rect = alpha_atlas
        .glyphs
        .get("test")
        .and_then(|g| g.get(&65))
        .expect("A")
        .rect;
    let glyph_w = glyph_rect[2] as usize;
    let glyph_h = glyph_rect[3] as usize;
    assert!(glyph_w > 0 && glyph_h > 0);
    assert_eq!(
        alpha_atlas.pixels.len(),
        (alpha_atlas.size[0] * alpha_atlas.size[1]) as usize
    );
    let sample_alpha = alpha_atlas.pixels[(glyph_rect[1] + glyph_h as u32 / 2) as usize
        * alpha_atlas.size[0] as usize
        + (glyph_rect[0] + glyph_w as u32 / 2) as usize];

    let mut mixed_builder = AtlasBuilder::new();
    mixed_builder.glyph_subset("test", &glyphs, Some(&[65].into_iter().collect()));
    let sprite_rect = mixed_builder
        .pack(4, 4, &[10, 20, 30, 255].repeat(16))
        .expect("sprite fits");
    let mut mixed_atlas = std::sync::Arc::try_unwrap(mixed_builder.finish()).expect("unique atlas");
    assert!(!mixed_atlas.alpha_only);
    assert_eq!(mixed_atlas.bytes_per_pixel(), 4);
    assert_eq!(
        mixed_atlas.pixels.len(),
        (mixed_atlas.size[0] * mixed_atlas.size[1]) as usize * 4
    );
    let upgraded_px = ((glyph_rect[1] + glyph_h as u32 / 2) as usize
        * mixed_atlas.size[0] as usize
        + (glyph_rect[0] + glyph_w as u32 / 2) as usize)
        * 4;
    let expected_glyph = if sample_alpha == 0 {
        [0, 0, 0, 0]
    } else {
        [sample_alpha, sample_alpha, sample_alpha, 255]
    };
    assert_eq!(
        &mixed_atlas.pixels[upgraded_px..upgraded_px + 4],
        &expected_glyph
    );
    assert_eq!(&mixed_atlas.pixels[0..4], &[0, 0, 0, 0]);
    let sprite_px =
        (sprite_rect[1] as usize * mixed_atlas.size[0] as usize + sprite_rect[0] as usize) * 4;
    assert_eq!(
        &mixed_atlas.pixels[sprite_px..sprite_px + 4],
        &[10, 20, 30, 255]
    );

    mixed_atlas.insert_icon(
        "marker".to_owned(),
        AtlasEntry {
            rect: sprite_rect,
            metrics: [0.0, 0.0, 0.0, 1.0],
            kind: 1,
            ..Default::default()
        },
    );
    mixed_atlas.release_tessellation_tables();
    assert!(mixed_atlas.glyphs.is_empty());
    assert!(mixed_atlas.shaped_runs.is_empty());
    assert!(mixed_atlas.icon("marker").is_some());
}
