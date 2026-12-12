//! Compact 16-byte GPU vertex encoding (`GpuShaderVertex`) for vector tile pipelines.
//!
//! CPU tessellation and spatial-elevation systems operate on 32-byte `f32` [`ShaderVertex`]
//! records, while [`BufferPool`](crate::vector::BufferPool) packs them into 16-byte
//! [`GpuShaderVertex`] words on upload (`-50%` vertex VRAM and PCIe/WebGPU `writeBuffer` bytes).

use bytemuck::Pod as PodTrait;
use bytemuck_derive::{Pod, Zeroable};

use super::{formats::ShaderVertex, symbol_vertex::GpuSymbolQuad};

mod compact;
mod pack;

pub use compact::{
    can_encode_compact_extrusion, can_encode_compact_fill, encode_prepacked_vertices,
    unpack_compact_extrusion_vertices, unpack_compact_fill_vertices,
    unpack_compact_outlined_fill_vertices,
};
pub(crate) use compact::{
    encode_compact_extrusion_words, encode_compact_fill_word, encode_compact_outlined_fill_words,
    is_compact_extrusion_vertex, is_compact_fill_vertex, is_compact_outlined_fill_vertex,
    try_repack_encoded_fill_outlined, unpack_compact_extrusion_word, unpack_compact_fill_word,
    unpack_compact_outlined_fill_word,
};

/// Compact 16-byte GPU vertex record stored in [`VectorBufferPool`](crate::vector::VectorBufferPool).
/// Vertex encoding family matching WGSL vertex buffer decoding for vector geometry pipelines.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GpuVertexKind {
    /// Fill/polygon pipeline vertex encoding.
    Fill,
    /// Line/stroke pipeline vertex encoding.
    Line,
    /// Fill-extrusion pipeline vertex encoding.
    Extrusion,
}

impl GpuVertexKind {
    pub(crate) fn from_layer_type(layer_type: &str) -> Option<Self> {
        match layer_type {
            "line" => Some(Self::Line),
            "fill-extrusion" => Some(Self::Extrusion),
            "circle" | "heatmap" => None,
            _ => Some(Self::Fill),
        }
    }

    #[inline]
    pub(crate) fn encode(self, v: &ShaderVertex) -> GpuShaderVertex {
        match self {
            Self::Fill => v.encode_with_family(0),
            Self::Line => v.encode_with_family(1),
            Self::Extrusion => v.encode_with_family(2),
        }
    }
}

/// Packed GPU-ready vertex layout (`16` bytes, 4×`u32`) matching [`ShaderVertex`].
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct GpuShaderVertex(pub [u32; 4]);

/// Compact vertex packing mode stored inside 16-byte [`GpuShaderVertex`] slab words.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompactVertexFormat {
    /// Standard 16-byte [`GpuShaderVertex`] records (1 vertex per word).
    #[default]
    Standard,
    /// Two 8-byte compact `fill-extrusion` vertices per 16-byte word.
    Extrusion,
    /// Four 4-byte `[i16; 2]` compact `fill` vertices per 16-byte word.
    Fill,
    /// Two 8-byte `[i16; 4]` compact outlined `fill` vertices (position + Q11 normal) per word.
    OutlinedFill,
}

impl CompactVertexFormat {
    /// Byte stride of one logical vertex in this format.
    #[inline]
    pub const fn stride_bytes(self) -> usize {
        match self {
            Self::Standard => 16,
            Self::Extrusion | Self::OutlinedFill => 8,
            Self::Fill => 4,
        }
    }

    /// Number of logical vertices packed into one 16-byte [`GpuShaderVertex`] word.
    #[inline]
    pub const fn verts_per_word(self) -> usize {
        match self {
            Self::Standard => 1,
            Self::Extrusion | Self::OutlinedFill => 2,
            Self::Fill => 4,
        }
    }

    /// Number of 16-byte [`GpuShaderVertex`] words needed for `logical_vertices`.
    #[inline]
    pub const fn word_count(self, logical_vertices: usize) -> usize {
        logical_vertices.div_ceil(self.verts_per_word())
    }

    /// Returns `true` when this format uses any sub-16-byte compact packing.
    #[inline]
    pub const fn is_compact(self) -> bool {
        !matches!(self, Self::Standard)
    }

    /// Returns `true` when this format is 8-byte compact extrusion.
    #[inline]
    pub const fn is_extrusion(self) -> bool {
        matches!(self, Self::Extrusion)
    }

    /// Returns `true` when this format is 4-byte compact fill.
    #[inline]
    pub const fn is_fill(self) -> bool {
        matches!(self, Self::Fill)
    }

    /// Returns `true` when this format is 8-byte compact outlined fill.
    #[inline]
    pub const fn is_outlined_fill(self) -> bool {
        matches!(self, Self::OutlinedFill)
    }
}

/// Zero-byte layer metadata marker for pools (such as [`SymbolBufferPool`](crate::sdf::SymbolBufferPool))
/// that carry per-layer uniforms via bind groups rather than a Slot 2 vertex buffer.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct EmptyLayerMetadata(pub [u8; 0]);

/// Maps a CPU vertex type `Self` to its GPU-resident storage representation `Self::Gpu`.
pub trait PoolVertex: PodTrait {
    /// GPU vertex record uploaded to the vertex slab.
    type Gpu: PodTrait + std::fmt::Debug;

    /// Returns a compact tag identifying which GPU bit-layout `layer_type` produces, so shared
    /// source-layer vertex slabs only alias across compatible shader families.
    #[inline]
    fn encoding_family(layer_type: &str) -> u8 {
        let _ = layer_type;
        0
    }

    /// Required alignment of `first_vertex` in elements (`4` for quad-indexed shaders that decode
    /// corners via `@builtin(vertex_index) % 4u`, `1` otherwise).
    #[inline]
    fn vertex_element_alignment(layer_type: &str) -> u64 {
        let _ = layer_type;
        1
    }

    /// Returns `true` when `src` fits losslessly in the compact 8-byte extrusion format.
    #[inline]
    fn can_encode_compact_extrusion(layer_type: &str, src: &[Self]) -> bool {
        let _ = (layer_type, src);
        false
    }

    /// Packs `src` into two 8-byte compact extrusion vertices per `Self::Gpu` word when eligible.
    #[inline]
    fn try_encode_compact_extrusion<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<Self::Gpu>,
    ) -> Option<&'a [Self::Gpu]> {
        let _ = (layer_type, src, scratch);
        None
    }

    /// Returns `true` when `src` fits losslessly in the compact 4-byte `[i16; 2]` fill format.
    #[inline]
    fn can_encode_compact_fill(layer_type: &str, src: &[Self]) -> bool {
        let _ = (layer_type, src);
        false
    }

    /// Packs `src` into four 4-byte compact fill vertices per `Self::Gpu` word when eligible.
    #[inline]
    fn try_encode_compact_fill<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<Self::Gpu>,
    ) -> Option<&'a [Self::Gpu]> {
        let _ = (layer_type, src, scratch);
        None
    }

    /// Returns `true` when `src` fits in the compact 8-byte `[i16; 4]` outlined fill format.
    #[inline]
    fn can_encode_compact_outlined_fill(layer_type: &str, src: &[Self]) -> bool {
        let _ = (layer_type, src);
        false
    }

    /// Packs `src` into two 8-byte compact outlined fill vertices per `Self::Gpu` word.
    #[inline]
    fn try_encode_compact_outlined_fill<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<Self::Gpu>,
    ) -> Option<&'a [Self::Gpu]> {
        let _ = (layer_type, src, scratch);
        None
    }

    /// Returns `src` in `Self::Gpu` form, either by zero-copy slice borrow or by packing into `scratch`.
    fn encode_vertices<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<Self::Gpu>,
    ) -> &'a [Self::Gpu];
}

impl PoolVertex for GpuSymbolQuad {
    type Gpu = Self;

    #[inline]
    fn encode_vertices<'a>(
        _layer_type: &str,
        src: &'a [Self],
        _scratch: &'a mut Vec<Self::Gpu>,
    ) -> &'a [Self::Gpu] {
        src
    }
}

impl PoolVertex for ShaderVertex {
    type Gpu = GpuShaderVertex;

    #[inline]
    fn encoding_family(layer_type: &str) -> u8 {
        match layer_type {
            "line" => 1,
            "fill-extrusion" => 2,
            "circle" | "heatmap" => 3,
            _ => 0,
        }
    }

    #[inline]
    fn vertex_element_alignment(layer_type: &str) -> u64 {
        match layer_type {
            "circle" | "heatmap" => 4,
            _ => 1,
        }
    }

    fn encode_vertices<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<GpuShaderVertex>,
    ) -> &'a [GpuShaderVertex] {
        Self::encode_for_family(Self::encoding_family(layer_type), src, scratch);
        scratch.as_slice()
    }

    #[inline]
    fn can_encode_compact_extrusion(layer_type: &str, src: &[Self]) -> bool {
        layer_type == "fill-extrusion" && Self::can_encode_compact_slice(src)
    }

    #[inline]
    fn try_encode_compact_extrusion<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<GpuShaderVertex>,
    ) -> Option<&'a [GpuShaderVertex]> {
        if layer_type != "fill-extrusion" || !Self::can_encode_compact_slice(src) {
            return None;
        }
        Self::encode_compact_into(src, scratch);
        Some(scratch.as_slice())
    }

    #[inline]
    fn can_encode_compact_fill(layer_type: &str, src: &[Self]) -> bool {
        layer_type == "fill" && Self::can_encode_compact_fill_slice(src)
    }

    #[inline]
    fn try_encode_compact_fill<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<GpuShaderVertex>,
    ) -> Option<&'a [GpuShaderVertex]> {
        if layer_type != "fill" || !Self::can_encode_compact_fill_slice(src) {
            return None;
        }
        Self::encode_compact_fill_into(src, scratch);
        Some(scratch.as_slice())
    }

    #[inline]
    fn can_encode_compact_outlined_fill(layer_type: &str, src: &[Self]) -> bool {
        layer_type == "fill" && Self::can_encode_compact_outlined_fill_slice(src)
    }

    #[inline]
    fn try_encode_compact_outlined_fill<'a>(
        layer_type: &str,
        src: &'a [Self],
        scratch: &'a mut Vec<GpuShaderVertex>,
    ) -> Option<&'a [GpuShaderVertex]> {
        if layer_type != "fill" || !Self::can_encode_compact_outlined_fill_slice(src) {
            return None;
        }
        Self::encode_compact_outlined_fill_into(src, scratch);
        Some(scratch.as_slice())
    }
}

impl ShaderVertex {
    fn encode_for_family(family: u8, src: &[Self], scratch: &mut Vec<GpuShaderVertex>) {
        scratch.clear();
        scratch.reserve(src.len());
        scratch.extend(src.iter().map(|v| v.encode_with_family(family)));
    }

    #[inline]
    fn encode_with_family(&self, family: u8) -> GpuShaderVertex {
        GpuShaderVertex(pack::encode_shader_vertex_words(
            family,
            self.position,
            self.normal,
            self.distance,
            self.edge_distance,
            self.elevation,
            self.corner_code,
        ))
    }

    #[inline]
    fn is_compact_vertex(&self) -> bool {
        pack::is_compact_extrusion_scalars(
            self.corner_code,
            self.edge_distance,
            self.distance,
            self.elevation,
        )
    }

    #[inline]
    fn can_encode_compact_slice(src: &[Self]) -> bool {
        !src.is_empty() && src.iter().all(Self::is_compact_vertex)
    }

    #[inline]
    fn encode_compact_words(&self) -> [u32; 2] {
        pack::encode_compact_extrusion_word_pair(
            self.position,
            self.normal,
            self.distance,
            self.elevation,
        )
    }

    fn encode_compact_into(src: &[Self], out: &mut Vec<GpuShaderVertex>) {
        out.clear();
        out.reserve(src.len().div_ceil(2));
        for chunk in src.chunks(2) {
            let [first, rest @ ..] = chunk else { continue };
            let a = first.encode_compact_words();
            let b = rest.first().map_or([0, 0], Self::encode_compact_words);
            out.push(GpuShaderVertex([a[0], a[1], b[0], b[1]]));
        }
    }

    #[inline]
    fn is_compact_fill_vertex(&self) -> bool {
        pack::is_compact_fill_fields(self.position, self.normal)
    }

    #[inline]
    fn can_encode_compact_fill_slice(src: &[Self]) -> bool {
        !src.is_empty() && src.iter().all(Self::is_compact_fill_vertex)
    }

    #[inline]
    fn encode_compact_fill_word(&self) -> u32 {
        pack::encode_compact_fill_word(self.position)
    }

    fn encode_compact_fill_into(src: &[Self], out: &mut Vec<GpuShaderVertex>) {
        out.clear();
        out.reserve(src.len().div_ceil(4));
        for chunk in src.chunks(4) {
            let mut words = [0_u32; 4];
            for (dst, vertex) in words.iter_mut().zip(chunk.iter()) {
                *dst = vertex.encode_compact_fill_word();
            }
            out.push(GpuShaderVertex(words));
        }
    }

    #[inline]
    fn is_compact_outlined_fill_vertex(&self) -> bool {
        pack::is_compact_outlined_fill_fields(self.position, self.normal)
    }

    #[inline]
    fn can_encode_compact_outlined_fill_slice(src: &[Self]) -> bool {
        !src.is_empty() && src.iter().all(Self::is_compact_outlined_fill_vertex)
    }

    #[inline]
    fn encode_compact_outlined_fill_words(&self) -> [u32; 2] {
        pack::encode_compact_outlined_fill_word_pair(self.position, self.normal)
    }

    fn encode_compact_outlined_fill_into(src: &[Self], out: &mut Vec<GpuShaderVertex>) {
        out.clear();
        out.reserve(src.len().div_ceil(2));
        for chunk in src.chunks(2) {
            let [first, rest @ ..] = chunk else { continue };
            let a = first.encode_compact_outlined_fill_words();
            let b = rest
                .first()
                .map_or([0, 0], Self::encode_compact_outlined_fill_words);
            out.push(GpuShaderVertex([a[0], a[1], b[0], b[1]]));
        }
    }
}
