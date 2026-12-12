#![allow(clippy::expect_used, clippy::panic)]
use super::*;

fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

#[test]
fn kana_and_ideographs_allow_vertical_writing_but_latin_does_not() {
    assert!(allows_vertical_writing(&chars("マップ")));
    assert!(allows_vertical_writing(&chars("一二三")));
    assert!(allows_vertical_writing(&chars("abc ボ")));
    assert!(!allows_vertical_writing(&chars("Latin 123")));
    assert!(!allows_vertical_writing(&chars("نشاط")));
}

#[test]
fn spaces_and_arabic_lie_on_their_side() {
    assert!(is_upright('a'));
    assert!(is_upright('ボ'));
    assert!(!is_upright(' '));
    assert!(!is_upright('ن'));
}

#[test]
fn a_turned_box_swaps_its_axes_about_the_anchor() {
    assert_eq!(
        turned_box([-10.0, -4.0, 30.0, 6.0]),
        [-6.0, -10.0, 4.0, 30.0]
    );
}

#[test]
fn an_anchor_shifts_the_turned_box_to_the_side_it_names() {
    let box_size = [20.0, 40.0];
    assert_eq!(anchor_shift("center", box_size, [0.0, 0.0]), [0.0, 0.0]);
    assert_eq!(anchor_shift("left", box_size, [3.0, 0.0]), [13.0, 0.0]);
    assert_eq!(anchor_shift("bottom", box_size, [0.0, -2.0]), [0.0, -22.0]);
}

#[test]
fn a_vertical_line_counts_an_em_for_an_upright_glyph() {
    use crate::sdf::assets::AtlasEntry;
    let mut glyphs = rustc_hash::FxHashMap::default();
    for c in ['ボ', 'ن'] {
        glyphs.insert(
            c as u32,
            AtlasEntry {
                metrics: [0.0, 0.0, 10.0, 1.0],
                ..AtlasEntry::default()
            },
        );
    }
    let style = CharStyle {
        scale: 1.0,
        color: None,
        glyphs: &glyphs,
        image: None,
    };
    let text = chars("ボن");
    let styles = vec![style.clone(), style];
    // One em for the upright glyph, the glyph's own advance for the one on its side.
    assert_eq!(line_length(&text, &styles, 0..2, 0.0), 24.0 + 10.0);
}

#[test]
fn text_writing_mode_parsing_and_orientation_priority() {
    use crate::style::symbol::TextWritingMode;

    let default_paint = SymbolPaint::default();
    assert_eq!(
        default_paint.text_writing_modes(),
        vec![TextWritingMode::Horizontal]
    );
    assert!(!prefers_vertical(&default_paint));
    assert_eq!(orientations(&default_paint), None);

    let mut vert_only = SymbolPaint::default();
    vert_only.properties.insert(
        "text-writing-mode".to_owned(),
        serde_json::json!(["vertical"]),
    );
    assert_eq!(
        vert_only.text_writing_modes(),
        vec![TextWritingMode::Vertical]
    );
    assert!(prefers_vertical(&vert_only));
    assert_eq!(orientations(&vert_only), None);

    let mut horiz_then_vert = SymbolPaint::default();
    horiz_then_vert.properties.insert(
        "text-writing-mode".to_owned(),
        serde_json::json!(["horizontal", "vertical", "horizontal"]),
    );
    assert_eq!(
        horiz_then_vert.text_writing_modes(),
        vec![TextWritingMode::Horizontal, TextWritingMode::Vertical]
    );
    assert!(!prefers_vertical(&horiz_then_vert));
    assert_eq!(orientations(&horiz_then_vert), Some([false, true]));

    let mut vert_then_horiz = SymbolPaint::default();
    vert_then_horiz.properties.insert(
        "text-writing-mode".to_owned(),
        serde_json::json!(["vertical", "horizontal"]),
    );
    assert!(prefers_vertical(&vert_then_horiz));
    assert_eq!(orientations(&vert_then_horiz), Some([true, false]));
}

#[test]
fn vertical_glyph_stacking_offsets_advance_downward_by_em() {
    use lyon::tessellation::VertexBuffers;

    use crate::{
        render::shaders::ShaderSymbolVertex,
        sdf::{assets::AtlasEntry, tessellation::text_layout::Emitter},
    };

    let mut glyphs = rustc_hash::FxHashMap::default();
    for c in ['東', '京', '駅'] {
        glyphs.insert(
            c as u32,
            AtlasEntry {
                rect: [0, 0, 20, 20],
                metrics: [2.0, 18.0, 24.0, 1.0],
                ..AtlasEntry::default()
            },
        );
    }
    let style = CharStyle {
        scale: 1.0,
        color: None,
        glyphs: &glyphs,
        image: None,
    };
    let text = chars("東京駅");
    let styles = vec![style.clone(), style.clone(), style];
    let mut buffer: VertexBuffers<ShaderSymbolVertex, u32> = VertexBuffers::new();
    let mut emit = Emitter {
        buffer: &mut buffer,
        anchor: geo_types::Point::new(0.0, 0.0),
        elevation: 0.0,
        angle: 0.0,
        rotation: 0.0,
        along_line: false,
        centres: Vec::new(),
        image_sizes: Vec::new(),
        colors: Vec::new(),
    };
    let spacing = 2.0;
    let placed = VerticalLine {
        baseline: 0.0,
        largest: 1.0,
        extra: 0.0,
        content: 24.0,
        pen: 0.0,
    };
    place_line(&mut emit, (&text, &styles, spacing), 0..3, &placed);

    // 3 glyphs * 4 vertices per quad = 12 vertices.
    assert_eq!(buffer.vertices.len(), 12);
    let q0 = [
        f32::from(buffer.vertices[0].a_pos_offset[2]) / 32.0,
        f32::from(buffer.vertices[0].a_pos_offset[3]) / 32.0,
    ];
    let q1 = [
        f32::from(buffer.vertices[4].a_pos_offset[2]) / 32.0,
        f32::from(buffer.vertices[4].a_pos_offset[3]) / 32.0,
    ];
    let q2 = [
        f32::from(buffer.vertices[8].a_pos_offset[2]) / 32.0,
        f32::from(buffer.vertices[8].a_pos_offset[3]) / 32.0,
    ];
    // Column x stays aligned across upright stacked glyphs.
    assert!((q0[0] - q1[0]).abs() < 1e-2);
    assert!((q1[0] - q2[0]).abs() < 1e-2);
    // Vertical y advances downward by one full em (24.0) + spacing (2.0) = 26.0 per glyph.
    assert!((q1[1] - q0[1] - 26.0).abs() < 1e-2);
    assert!((q2[1] - q1[1] - 26.0).abs() < 1e-2);
}
