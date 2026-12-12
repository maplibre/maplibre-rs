use geozero::GeomProcessor;

use super::*;
use crate::{
    render::shaders::{
        unpack_compact_fill_vertices, unpack_compact_outlined_fill_vertices, CompactVertexFormat,
        PoolVertex,
    },
    vector::tessellation::{ExtrusionOptions, ZeroTessellator},
};

fn assert_outlined_fill_close(actual: &[GpuShaderVertex], expected: &[GpuShaderVertex]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected.iter()) {
        assert_eq!(a.0[0], e.0[0], "exact x");
        assert_eq!(a.0[1], e.0[1], "exact y");
        let nx_err = (f32::from_bits(a.0[2]) - f32::from_bits(e.0[2])).abs();
        let ny_err = (f32::from_bits(a.0[3]) - f32::from_bits(e.0[3])).abs();
        assert!(nx_err <= 0.0005, "nx error {nx_err}");
        assert!(ny_err <= 0.0005, "ny error {ny_err}");
    }
}

#[test]
fn streaming_fill_and_line_match_batch_prepack_bit_for_bit() {
    for (layer_type, is_line) in [("fill", false), ("line", true)] {
        let mut batch = ZeroTessellator::<IndexDataType> {
            is_line_layer: is_line,
            ..Default::default()
        };

        let mut streaming = ZeroTessellator::<IndexDataType> {
            is_line_layer: is_line,
            ..Default::default()
        };
        streaming.enable_streaming_prepack(layer_type, CompactVertexFormat::Standard);

        for t in [&mut batch, &mut streaming] {
            for offset in [100.0_f64, 500.0_f64] {
                if is_line {
                    t.linestring_begin(true, 3, 0).expect("line begin");
                    t.xy(offset, 100.0, 0).expect("xy0");
                    t.xy(offset + 80.0, 140.0, 1).expect("xy1");
                    t.xy(offset + 120.0, 220.0, 2).expect("xy2");
                    t.linestring_end(true, 0).expect("line end");
                } else {
                    t.polygon_begin(true, 4, 0).expect("poly begin");
                    t.xy(offset, 100.0, 0).expect("xy0");
                    t.xy(offset + 80.0, 100.0, 1).expect("xy1");
                    t.xy(offset + 80.0, 180.0, 2).expect("xy2");
                    t.xy(offset, 180.0, 3).expect("xy3");
                    t.polygon_end(true, 0).expect("poly end");
                }
                t.finish_feature();
            }
        }

        assert_eq!(batch.feature_indices, streaming.feature_indices);
        let mut expected = Vec::new();
        ShaderVertex::encode_vertices(layer_type, &batch.buffer.vertices, &mut expected);
        let packed = streaming.into_over_aligned_buffer();
        let pre = packed.prepacked_gpu().expect("streaming prepacked");
        assert_eq!(pre.compact_format, CompactVertexFormat::Standard);
        assert_eq!(pre.vertices, expected);
        assert_eq!(
            pre.indices_u16.as_ref().expect("u16")[..batch.buffer.indices.len()]
                .iter()
                .copied()
                .map(u32::from)
                .collect::<Vec<_>>(),
            batch.buffer.indices
        );
    }
}

#[test]
fn streaming_compact_extrusion_upgrades_cleanly_for_tall_skyscrapers() {
    let mut t = ZeroTessellator::<IndexDataType> {
        extrusion: Some(ExtrusionOptions {
            height: None,
            base: None,
            base_datum: None,
            height_datum: None,
            part: None,
            rounded_corner_distance: None,
            translucent: false,
            clip_buffer: None,
            has_pattern: false,
            overscale: 0,
        }),
        ..Default::default()
    };
    t.enable_streaming_prepack("fill-extrusion", CompactVertexFormat::Extrusion);

    t.polygon_begin(true, 4, 0).expect("poly");
    t.xy(100.0, 100.0, 0).expect("p0");
    t.xy(150.0, 100.0, 1).expect("p1");
    t.xy(150.0, 150.0, 2).expect("p2");
    t.xy(100.0, 150.0, 3).expect("p3");
    t.polygon_end(true, 0).expect("end");
    t.finish_feature();

    let compact_buf = t.into_over_aligned_buffer();
    let compact_pre = compact_buf.prepacked_gpu().expect("compact prepack");
    assert_eq!(compact_pre.compact_format, CompactVertexFormat::Extrusion);
    assert!(compact_pre.logical_vertex_count > 0);
    assert_eq!(
        compact_pre.vertices.len(),
        (compact_pre.logical_vertex_count as usize).div_ceil(2)
    );

    let mut packer =
        StreamingPrepack::new("fill-extrusion", CompactVertexFormat::Extrusion).expect("packer");
    let small = ShaderVertex::new([20.0, 30.0], [1.0, 0.0]);
    let mut tall = ShaderVertex::new([40.0, 50.0], [0.0, 1.0]);
    tall.elevation = 1500.0;
    packer.push_vertices(&[small, tall]);
    let upgraded = packer.finish(vec![0, 1, 0]);
    let up_pre = upgraded.prepacked_gpu().expect("upgraded prepack");
    assert_eq!(up_pre.compact_format, CompactVertexFormat::Standard);
    assert_eq!(up_pre.logical_vertex_count, 2);
    assert_eq!(up_pre.vertices.len(), 2);
    assert_eq!(up_pre.vertices[1], GpuVertexKind::Extrusion.encode(&tall));
}

#[test]
fn streaming_compact_fill_packs_losslessly_with_poles_and_upgrades_on_fractional_or_normal() {
    let mut packer = StreamingPrepack::new("fill", CompactVertexFormat::Fill).expect("fill packer");
    let vertices = [
        ShaderVertex::new([-32768.0, 32767.0], [0.0, 0.0]),
        ShaderVertex::new([0.0, 4096.0], [0.0, 0.0]),
        ShaderVertex::new([32767.0, -32768.0], [0.0, 0.0]),
        ShaderVertex::new([1234.0, -5678.0], [0.0, 0.0]),
        ShaderVertex::new([512.0, 1024.0], [0.0, 0.0]),
    ];
    packer.push_vertices(&vertices);
    let buf = packer.finish(vec![0, 1, 2, 2, 3, 4]);
    let pre = buf.prepacked_gpu().expect("compact fill prepack");
    assert_eq!(pre.compact_format, CompactVertexFormat::Fill);
    assert_eq!(pre.logical_vertex_count, 5);
    assert_eq!(pre.vertices.len(), 2);

    let mut unpacked = Vec::new();
    unpack_compact_fill_vertices(&pre.vertices, 5, &mut unpacked);
    let mut expected = Vec::new();
    ShaderVertex::encode_vertices("fill", &vertices, &mut expected);
    assert_eq!(unpacked, expected);

    for bad in [
        ShaderVertex::new([100.5, 200.0], [0.0, 0.0]),
        ShaderVertex::new([100.0, 200.0], [1.0, 0.0]),
        ShaderVertex::new([32768.0, 0.0], [0.0, 0.0]),
    ] {
        let mut p = StreamingPrepack::new("fill", CompactVertexFormat::Fill).expect("fill packer");
        let good = ShaderVertex::new([10.0, -20.0], [0.0, 0.0]);
        p.push_vertices(&[good, bad]);
        let upgraded = p.finish(vec![0, 1, 0]);
        let up_pre = upgraded.prepacked_gpu().expect("upgraded fill");
        assert_eq!(up_pre.compact_format, CompactVertexFormat::Standard);
        assert_eq!(up_pre.logical_vertex_count, 2);
        assert_eq!(up_pre.vertices.len(), 2);
        assert_eq!(up_pre.vertices[0], GpuVertexKind::Fill.encode(&good));
        assert_eq!(up_pre.vertices[1], GpuVertexKind::Fill.encode(&bad));
    }
}

#[test]
fn streaming_fill_with_outline_uses_compact_outlined_when_uniform_and_standard_when_colored() {
    use geozero::FeatureProcessor;

    use crate::style::layer::StyleProperty;

    for omit_feature_colors in [false, true] {
        let mut batch = ZeroTessellator::<IndexDataType> {
            style_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
                240, 232, 224, 255,
            ))),
            outline_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
                220, 212, 204, 255,
            ))),
            omit_feature_colors,
            ..Default::default()
        };

        let mut streaming = ZeroTessellator::<IndexDataType> {
            style_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
                240, 232, 224, 255,
            ))),
            outline_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
                220, 212, 204, 255,
            ))),
            omit_feature_colors,
            record_outline_entries: true,
            ..Default::default()
        };
        streaming.maybe_enable_streaming_prepack("fill");

        for t in [&mut batch, &mut streaming] {
            for (feat_idx, x0) in [100.0_f64, 400.0_f64].into_iter().enumerate() {
                t.feature_begin(feat_idx as u64).expect("feat begin");
                t.geometry_begin().expect("geom begin");
                t.polygon_begin(true, 4, 0).expect("poly begin");
                t.xy(x0, 100.0, 0).expect("p0");
                t.xy(x0 + 80.0, 100.0, 1).expect("p1");
                t.xy(x0 + 80.0, 180.0, 2).expect("p2");
                t.xy(x0, 180.0, 3).expect("p3");
                t.polygon_end(true, 0).expect("poly end");
                t.geometry_end().expect("geom end");
                t.feature_end(feat_idx as u64).expect("feat end");
            }
        }

        assert_eq!(batch.feature_indices, streaming.feature_indices);
        assert_eq!(batch.feature_colors, streaming.feature_colors);
        assert_eq!(streaming.outline_entries, vec![false, true, false, true]);
        let mut expected = Vec::new();
        ShaderVertex::encode_vertices("fill", &batch.buffer.vertices, &mut expected);
        let packed = streaming.into_over_aligned_buffer();
        let pre = packed
            .prepacked_gpu()
            .expect("streaming fill outline prepack");
        if omit_feature_colors {
            assert_eq!(pre.compact_format, CompactVertexFormat::OutlinedFill);
            assert_eq!(pre.vertices.len(), expected.len().div_ceil(2));
            let mut unpacked = Vec::new();
            unpack_compact_outlined_fill_vertices(&pre.vertices, expected.len(), &mut unpacked);
            assert_outlined_fill_close(&unpacked, &expected);
        } else {
            assert_eq!(pre.compact_format, CompactVertexFormat::Standard);
            assert_eq!(pre.vertices, expected);
        }
        assert_eq!(
            pre.indices_u16.as_ref().expect("u16")[..batch.buffer.indices.len()]
                .iter()
                .copied()
                .map(u32::from)
                .collect::<Vec<_>>(),
            batch.buffer.indices
        );
    }
}

#[test]
fn streaming_multipolygon_outline_compacts_without_buffering_vertices() {
    use geozero::FeatureProcessor;

    use crate::style::layer::StyleProperty;

    let mut batch = ZeroTessellator::<IndexDataType> {
        style_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
            240, 232, 224, 255,
        ))),
        outline_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
            220, 212, 204, 255,
        ))),
        omit_feature_colors: true,
        ..Default::default()
    };

    let mut streaming = ZeroTessellator::<IndexDataType> {
        style_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
            240, 232, 224, 255,
        ))),
        outline_property: Some(StyleProperty::Constant(csscolorparser::Color::from_rgba8(
            220, 212, 204, 255,
        ))),
        omit_feature_colors: true,
        record_outline_entries: true,
        ..Default::default()
    };
    streaming.maybe_enable_streaming_prepack("fill");

    for t in [&mut batch, &mut streaming] {
        t.feature_begin(0).expect("feat 0 begin");
        t.geometry_begin().expect("geom 0 begin");
        t.multipolygon_begin(80, 0).expect("multipoly begin");
        for poly_idx in 0..80 {
            let x0 = f64::from(poly_idx) * 80.0;
            t.polygon_begin(false, 4, poly_idx as usize)
                .expect("poly begin");
            t.xy(x0, 50.0, 0).expect("p0");
            t.xy(x0 + 60.0, 50.0, 1).expect("p1");
            t.xy(x0 + 60.0, 110.0, 2).expect("p2");
            t.xy(x0 + 20.0, 90.0, 3).expect("p3");
            t.polygon_end(false, poly_idx as usize).expect("poly end");
        }
        t.multipolygon_end(0).expect("multipoly end");
        t.geometry_end().expect("geom 0 end");
        t.feature_end(0).expect("feat 0 end");

        t.feature_begin(1).expect("feat 1 begin");
        t.geometry_begin().expect("geom 1 begin");
        t.polygon_begin(true, 4, 0).expect("poly 1 begin");
        t.xy(500.0, 200.0, 0).expect("p0");
        t.xy(560.0, 200.0, 1).expect("p1");
        t.xy(560.0, 260.0, 2).expect("p2");
        t.xy(500.0, 260.0, 3).expect("p3");
        t.polygon_end(true, 0).expect("poly 1 end");
        t.geometry_end().expect("geom 1 end");
        t.feature_end(1).expect("feat 1 end");
    }

    assert!(batch.buffer.vertices.len() > 640);
    assert!(streaming.buffer.vertices.capacity() <= 512);
    assert!(streaming.outline.vertices.capacity() <= 512);
    assert_eq!(batch.feature_indices, streaming.feature_indices);
    assert_eq!(streaming.outline_entries, vec![false, true, false, true]);
    let mut expected = Vec::new();
    ShaderVertex::encode_vertices("fill", &batch.buffer.vertices, &mut expected);
    let packed = streaming.into_over_aligned_buffer();
    let pre = packed.prepacked_gpu().expect("multipolygon prepack");
    assert_eq!(pre.compact_format, CompactVertexFormat::OutlinedFill);
    assert_eq!(pre.vertices.len(), expected.len().div_ceil(2));
    let mut unpacked = Vec::new();
    unpack_compact_outlined_fill_vertices(&pre.vertices, expected.len(), &mut unpacked);
    assert_outlined_fill_close(&unpacked, &expected);
    assert_eq!(
        pre.indices_u16.as_ref().expect("u16")[..batch.buffer.indices.len()]
            .iter()
            .copied()
            .map(u32::from)
            .collect::<Vec<_>>(),
        batch.buffer.indices
    );
}
