//! Compact vertex encoding/unpacking helpers for extrusion, 4-byte fill, and 8-byte outlined fill.

use super::{pack, CompactVertexFormat, GpuShaderVertex, PoolVertex, ShaderVertex};

/// Encodes `src` into `out` using the most compact eligible format when `allow_compact` holds.
pub fn encode_prepacked_vertices(
    style_type: &str,
    allow_compact: bool,
    src: &[ShaderVertex],
    out: &mut Vec<GpuShaderVertex>,
) -> CompactVertexFormat {
    if allow_compact {
        if <ShaderVertex as PoolVertex>::try_encode_compact_extrusion(style_type, src, out)
            .is_some()
        {
            return CompactVertexFormat::Extrusion;
        }
        if <ShaderVertex as PoolVertex>::try_encode_compact_fill(style_type, src, out).is_some() {
            return CompactVertexFormat::Fill;
        }
        if <ShaderVertex as PoolVertex>::try_encode_compact_outlined_fill(style_type, src, out)
            .is_some()
        {
            return CompactVertexFormat::OutlinedFill;
        }
    }
    <ShaderVertex as PoolVertex>::encode_vertices(style_type, src, out);
    CompactVertexFormat::Standard
}

/// Returns `true` when `v` fits losslessly in the compact 4-byte `[i16; 2]` `fill` vertex format.
#[inline]
pub(crate) fn is_compact_fill_vertex(v: &ShaderVertex) -> bool {
    v.is_compact_fill_vertex()
}

/// Returns `true` when every vertex in `src` fits losslessly in the compact 4-byte `fill` format.
#[inline]
pub fn can_encode_compact_fill(src: &[ShaderVertex]) -> bool {
    ShaderVertex::can_encode_compact_fill_slice(src)
}

#[inline]
pub(crate) fn encode_compact_fill_word(v: &ShaderVertex) -> u32 {
    v.encode_compact_fill_word()
}

/// Expands a single 4-byte compact fill record into a standard 16-byte [`GpuShaderVertex`].
#[inline]
pub(crate) fn unpack_compact_fill_word(word: u32) -> GpuShaderVertex {
    GpuShaderVertex(pack::unpack_compact_fill_words(word))
}

/// Expands `logical_count` compact 4-byte fill vertices back into standard 16-byte
/// [`GpuShaderVertex`] records for fallback non-compact pipelines.
pub fn unpack_compact_fill_vertices(
    packed: &[GpuShaderVertex],
    logical_count: usize,
    out: &mut Vec<GpuShaderVertex>,
) {
    out.clear();
    out.reserve(logical_count);
    let mut emitted = 0_usize;
    for word in packed {
        for compact in word.0 {
            if emitted >= logical_count {
                return;
            }
            out.push(unpack_compact_fill_word(compact));
            emitted += 1;
        }
    }
}

/// Returns `true` when `v` fits in the compact 8-byte `[i16; 4]` outlined `fill` vertex format.
#[inline]
pub(crate) fn is_compact_outlined_fill_vertex(v: &ShaderVertex) -> bool {
    v.is_compact_outlined_fill_vertex()
}

/// Repacks an already-encoded 16-byte fill [`GpuShaderVertex`] into 8-byte outlined fill if eligible.
#[inline]
pub(crate) fn try_repack_encoded_fill_outlined(word: GpuShaderVertex) -> Option<[u32; 2]> {
    let pos = [f32::from_bits(word.0[0]), f32::from_bits(word.0[1])];
    let normal = [f32::from_bits(word.0[2]), f32::from_bits(word.0[3])];
    pack::is_compact_outlined_fill_fields(pos, normal)
        .then(|| pack::encode_compact_outlined_fill_word_pair(pos, normal))
}

#[inline]
pub(crate) fn encode_compact_outlined_fill_words(v: &ShaderVertex) -> [u32; 2] {
    v.encode_compact_outlined_fill_words()
}

/// Expands a single 8-byte compact outlined fill record into a standard 16-byte [`GpuShaderVertex`].
#[inline]
pub(crate) fn unpack_compact_outlined_fill_word(compact: [u32; 2]) -> GpuShaderVertex {
    GpuShaderVertex(pack::unpack_compact_outlined_fill_words(compact))
}

/// Expands `logical_count` compact 8-byte outlined fill vertices back into standard 16-byte records.
pub fn unpack_compact_outlined_fill_vertices(
    packed: &[GpuShaderVertex],
    logical_count: usize,
    out: &mut Vec<GpuShaderVertex>,
) {
    out.clear();
    out.reserve(logical_count);
    let mut emitted = 0_usize;
    for word in packed {
        for half in [[word.0[0], word.0[1]], [word.0[2], word.0[3]]] {
            if emitted >= logical_count {
                return;
            }
            out.push(unpack_compact_outlined_fill_word(half));
            emitted += 1;
        }
    }
}

/// Returns `true` when `v` fits in the compact 8-byte `fill-extrusion` vertex format.
#[inline]
pub(crate) fn is_compact_extrusion_vertex(v: &ShaderVertex) -> bool {
    v.is_compact_vertex()
}

/// Returns `true` when every vertex in `src` fits in the compact 8-byte `fill-extrusion`
/// vertex format (base in `0..=511.5` m, height in `0..=1023.5` m, zero `edge_distance`,
/// default ground-datum `0`, and zero zoom-interpolated `rise`).
#[inline]
pub fn can_encode_compact_extrusion(src: &[ShaderVertex]) -> bool {
    ShaderVertex::can_encode_compact_slice(src)
}

#[inline]
pub(crate) fn encode_compact_extrusion_words(v: &ShaderVertex) -> [u32; 2] {
    v.encode_compact_words()
}

/// Expands a single 8-byte compact extrusion record into a standard 16-byte [`GpuShaderVertex`].
#[inline]
pub(crate) fn unpack_compact_extrusion_word(compact: [u32; 2]) -> GpuShaderVertex {
    GpuShaderVertex(pack::unpack_compact_extrusion_words(compact))
}

/// Expands `logical_count` compact 8-byte extrusion vertices back into standard 16-byte
/// [`GpuShaderVertex`] records for fallback non-compact pipelines.
pub fn unpack_compact_extrusion_vertices(
    packed: &[GpuShaderVertex],
    logical_count: usize,
    out: &mut Vec<GpuShaderVertex>,
) {
    out.clear();
    out.reserve(logical_count);
    let mut emitted = 0_usize;
    for word in packed {
        for half in [[word.0[0], word.0[1]], [word.0[2], word.0[3]]] {
            if emitted >= logical_count {
                return;
            }
            out.push(unpack_compact_extrusion_word(half));
            emitted += 1;
        }
    }
}
