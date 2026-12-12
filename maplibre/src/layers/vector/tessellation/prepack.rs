//! Incremental worker-side GPU vertex encoding that compacts vertices after each polygon or
//! stroke instead of materializing multi-megabyte intermediate `Vec<ShaderVertex>` buffers.

use super::{IndexDataType, OverAlignedVertexBuffer, PrepackedGpuGeometry, ZeroTessellator};
use crate::render::{
    shaders::{
        encode_compact_extrusion_words, encode_compact_fill_word,
        encode_compact_outlined_fill_words, is_compact_extrusion_vertex, is_compact_fill_vertex,
        is_compact_outlined_fill_vertex, try_repack_encoded_fill_outlined,
        unpack_compact_extrusion_word, unpack_compact_fill_word, unpack_compact_outlined_fill_word,
        CompactVertexFormat, GpuShaderVertex, GpuVertexKind,
    },
    ShaderVertex,
};

enum PrepackStorage {
    CompactExtrusion {
        words: Vec<GpuShaderVertex>,
        half: Option<[u32; 2]>,
        logical_len: usize,
    },
    CompactFill {
        words: Vec<GpuShaderVertex>,
        pending: [u32; 3],
        pending_len: u8,
        logical_len: usize,
    },
    CompactOutlinedFill {
        words: Vec<GpuShaderVertex>,
        half: Option<[u32; 2]>,
        logical_len: usize,
    },
    Standard(Vec<GpuShaderVertex>),
}

/// Streams tessellated [`ShaderVertex`] slices directly into compact extrusion/fill words or
/// standard 16-byte [`GpuShaderVertex`] words.
pub(crate) struct StreamingPrepack {
    kind: GpuVertexKind,
    storage: PrepackStorage,
}

impl StreamingPrepack {
    /// Creates a streaming packer for `style_type`, using the requested compact mode when
    /// compatible and upgrading automatically if any vertex exceeds limits.
    pub(crate) fn new(style_type: &str, compact_mode: CompactVertexFormat) -> Option<Self> {
        let kind = GpuVertexKind::from_layer_type(style_type)?;
        let storage = match (kind, compact_mode) {
            (GpuVertexKind::Extrusion, CompactVertexFormat::Extrusion) => {
                PrepackStorage::CompactExtrusion {
                    words: Vec::new(),
                    half: None,
                    logical_len: 0,
                }
            }
            (GpuVertexKind::Fill, CompactVertexFormat::Fill) => PrepackStorage::CompactFill {
                words: Vec::new(),
                pending: [0; 3],
                pending_len: 0,
                logical_len: 0,
            },
            (GpuVertexKind::Fill, CompactVertexFormat::OutlinedFill) => {
                PrepackStorage::CompactOutlinedFill {
                    words: Vec::new(),
                    half: None,
                    logical_len: 0,
                }
            }
            _ => PrepackStorage::Standard(Vec::new()),
        };
        Some(Self { kind, storage })
    }

    #[inline]
    pub(crate) fn logical_len(&self) -> usize {
        match &self.storage {
            PrepackStorage::CompactExtrusion { logical_len, .. }
            | PrepackStorage::CompactFill { logical_len, .. }
            | PrepackStorage::CompactOutlinedFill { logical_len, .. } => *logical_len,
            PrepackStorage::Standard(verts) => verts.len(),
        }
    }

    /// Encodes `vertices` into GPU form, upgrading `Compact* -> Standard` if needed.
    pub(crate) fn push_vertices(&mut self, vertices: &[ShaderVertex]) {
        if vertices.is_empty() {
            return;
        }
        let kind = self.kind;
        let upgraded = match &mut self.storage {
            PrepackStorage::CompactExtrusion {
                words,
                half,
                logical_len,
            } => push_half_compact(
                words,
                half,
                logical_len,
                vertices,
                is_compact_extrusion_vertex,
                encode_compact_extrusion_words,
                |w, h, len, rem| {
                    upgrade_half_to_standard(w, h, len, kind, rem, unpack_compact_extrusion_word)
                },
            ),
            PrepackStorage::CompactOutlinedFill {
                words,
                half,
                logical_len,
            } => push_half_compact(
                words,
                half,
                logical_len,
                vertices,
                is_compact_outlined_fill_vertex,
                encode_compact_outlined_fill_words,
                |w, h, len, rem| {
                    upgrade_half_to_standard(
                        w,
                        h,
                        len,
                        kind,
                        rem,
                        unpack_compact_outlined_fill_word,
                    )
                },
            ),
            PrepackStorage::CompactFill {
                words,
                pending,
                pending_len,
                logical_len,
            } => {
                push_quarter_compact_fill(words, pending, pending_len, logical_len, kind, vertices)
            }
            PrepackStorage::Standard(out) => {
                out.reserve(vertices.len());
                for vertex in vertices {
                    out.push(kind.encode(vertex));
                }
                None
            }
        };
        if let Some(standard) = upgraded {
            self.storage = PrepackStorage::Standard(standard);
        }
    }

    /// Appends already-encoded 16-byte [`GpuShaderVertex`] words directly into streaming storage.
    pub(crate) fn push_encoded(&mut self, vertices: &[GpuShaderVertex]) {
        if vertices.is_empty() {
            return;
        }
        let kind = self.kind;
        match &mut self.storage {
            PrepackStorage::Standard(out) => out.extend_from_slice(vertices),
            PrepackStorage::CompactOutlinedFill {
                words,
                half,
                logical_len,
            } => {
                for (idx, &word) in vertices.iter().enumerate() {
                    if let Some(pair) = try_repack_encoded_fill_outlined(word) {
                        if let Some(first) = half.take() {
                            words.push(GpuShaderVertex([first[0], first[1], pair[0], pair[1]]));
                        } else {
                            *half = Some(pair);
                        }
                        *logical_len += 1;
                    } else {
                        let mut standard = upgrade_half_to_standard(
                            words,
                            half.take(),
                            *logical_len,
                            kind,
                            &[],
                            unpack_compact_outlined_fill_word,
                        );
                        standard.extend_from_slice(vertices.get(idx..).unwrap_or(&[]));
                        self.storage = PrepackStorage::Standard(standard);
                        return;
                    }
                }
            }
            PrepackStorage::CompactExtrusion {
                words,
                half,
                logical_len,
            } => {
                let mut standard = upgrade_half_to_standard(
                    words,
                    half.take(),
                    *logical_len,
                    kind,
                    &[],
                    unpack_compact_extrusion_word,
                );
                standard.extend_from_slice(vertices);
                self.storage = PrepackStorage::Standard(standard);
            }
            PrepackStorage::CompactFill {
                words,
                pending,
                pending_len,
                logical_len,
            } => {
                let mut standard = upgrade_fill_to_standard(
                    words,
                    pending,
                    usize::from(*pending_len),
                    *logical_len,
                    kind,
                    &[],
                );
                standard.extend_from_slice(vertices);
                self.storage = PrepackStorage::Standard(standard);
            }
        }
    }

    /// Finalizes packed GPU vertices and narrows indices to aligned `u16` when every index fits.
    pub(crate) fn finish(
        self,
        mut raw_indices: Vec<IndexDataType>,
    ) -> OverAlignedVertexBuffer<ShaderVertex, IndexDataType> {
        let logical_len = self.logical_len();
        if logical_len == 0 {
            return OverAlignedVertexBuffer::empty();
        }
        let (mut vertices, compact_format) = match self.storage {
            PrepackStorage::CompactExtrusion {
                mut words, half, ..
            } => {
                if let Some(first) = half {
                    words.push(GpuShaderVertex([first[0], first[1], 0, 0]));
                }
                (words, CompactVertexFormat::Extrusion)
            }
            PrepackStorage::CompactOutlinedFill {
                mut words, half, ..
            } => {
                if let Some(first) = half {
                    words.push(GpuShaderVertex([first[0], first[1], 0, 0]));
                }
                (words, CompactVertexFormat::OutlinedFill)
            }
            PrepackStorage::CompactFill {
                mut words,
                pending,
                pending_len,
                ..
            } => {
                let rem = usize::from(pending_len);
                if rem > 0 {
                    let mut tail = [0_u32; 4];
                    if let (Some(dst), Some(src)) = (tail.get_mut(..rem), pending.get(..rem)) {
                        dst.copy_from_slice(src);
                    }
                    words.push(GpuShaderVertex(tail));
                }
                (words, CompactVertexFormat::Fill)
            }
            PrepackStorage::Standard(verts) => (verts, CompactVertexFormat::Standard),
        };
        vertices.shrink_to_fit();

        let usable = raw_indices.len() as u32;
        let logical_vertex_count = u32::try_from(logical_len).unwrap_or(u32::MAX);
        let can_u16 =
            logical_len <= 65_536 && raw_indices.iter().all(|&idx| idx <= u32::from(u16::MAX));
        if can_u16 {
            let padded = raw_indices.len().next_multiple_of(2);
            let mut u16s = Vec::with_capacity(padded);
            u16s.extend(raw_indices.iter().map(|&idx| idx as u16));
            if u16s.len() < padded {
                u16s.push(0);
            }
            OverAlignedVertexBuffer::from_vecs(Vec::new(), Vec::new(), usable).with_prepacked_gpu(
                PrepackedGpuGeometry {
                    vertices,
                    indices_u16: Some(u16s),
                    indices_u32: None,
                    compact_format,
                    logical_vertex_count,
                },
            )
        } else {
            raw_indices.shrink_to_fit();
            OverAlignedVertexBuffer::from_vecs(Vec::new(), Vec::new(), usable).with_prepacked_gpu(
                PrepackedGpuGeometry {
                    vertices,
                    indices_u16: None,
                    indices_u32: Some(raw_indices),
                    compact_format,
                    logical_vertex_count,
                },
            )
        }
    }
}

fn push_half_compact(
    words: &mut Vec<GpuShaderVertex>,
    half: &mut Option<[u32; 2]>,
    logical_len: &mut usize,
    vertices: &[ShaderVertex],
    is_eligible: impl Fn(&ShaderVertex) -> bool,
    encode: impl Fn(&ShaderVertex) -> [u32; 2],
    upgrade: impl FnOnce(
        &[GpuShaderVertex],
        Option<[u32; 2]>,
        usize,
        &[ShaderVertex],
    ) -> Vec<GpuShaderVertex>,
) -> Option<Vec<GpuShaderVertex>> {
    for (idx, vertex) in vertices.iter().enumerate() {
        if is_eligible(vertex) {
            let pair = encode(vertex);
            if let Some(first) = half.take() {
                words.push(GpuShaderVertex([first[0], first[1], pair[0], pair[1]]));
            } else {
                *half = Some(pair);
            }
            *logical_len += 1;
        } else {
            return Some(upgrade(
                words,
                half.take(),
                *logical_len,
                vertices.get(idx..).unwrap_or(&[]),
            ));
        }
    }
    None
}

fn push_quarter_compact_fill(
    words: &mut Vec<GpuShaderVertex>,
    pending: &mut [u32; 3],
    pending_len: &mut u8,
    logical_len: &mut usize,
    kind: GpuVertexKind,
    vertices: &[ShaderVertex],
) -> Option<Vec<GpuShaderVertex>> {
    for (idx, vertex) in vertices.iter().enumerate() {
        if is_compact_fill_vertex(vertex) {
            let encoded = encode_compact_fill_word(vertex);
            let slot = usize::from(*pending_len);
            if slot == 3 {
                words.push(GpuShaderVertex([
                    pending[0], pending[1], pending[2], encoded,
                ]));
                *pending_len = 0;
            } else {
                if let Some(dst) = pending.get_mut(slot) {
                    *dst = encoded;
                }
                *pending_len += 1;
            }
            *logical_len += 1;
        } else {
            return Some(upgrade_fill_to_standard(
                words,
                pending,
                usize::from(*pending_len),
                *logical_len,
                kind,
                vertices.get(idx..).unwrap_or(&[]),
            ));
        }
    }
    None
}

fn upgrade_half_to_standard(
    words: &[GpuShaderVertex],
    half: Option<[u32; 2]>,
    logical_len: usize,
    kind: GpuVertexKind,
    remaining: &[ShaderVertex],
    unpack: impl Fn([u32; 2]) -> GpuShaderVertex,
) -> Vec<GpuShaderVertex> {
    let mut standard = Vec::with_capacity(logical_len + remaining.len());
    for word in words {
        standard.push(unpack([word.0[0], word.0[1]]));
        standard.push(unpack([word.0[2], word.0[3]]));
    }
    if let Some(pending) = half {
        standard.push(unpack(pending));
    }
    for rem in remaining {
        standard.push(kind.encode(rem));
    }
    standard
}

fn upgrade_fill_to_standard(
    words: &[GpuShaderVertex],
    pending: &[u32; 3],
    pending_len: usize,
    logical_len: usize,
    kind: GpuVertexKind,
    remaining: &[ShaderVertex],
) -> Vec<GpuShaderVertex> {
    let mut standard = Vec::with_capacity(logical_len + remaining.len());
    for word in words {
        for compact in word.0 {
            standard.push(unpack_compact_fill_word(compact));
        }
    }
    if let Some(slice) = pending.get(..pending_len) {
        for &compact in slice {
            standard.push(unpack_compact_fill_word(compact));
        }
    }
    for rem in remaining {
        standard.push(kind.encode(rem));
    }
    standard
}

impl ZeroTessellator<IndexDataType> {
    /// Finalizes tessellated geometry into an upload-ready [`OverAlignedVertexBuffer`].
    pub(crate) fn into_over_aligned_buffer(
        mut self,
    ) -> OverAlignedVertexBuffer<ShaderVertex, IndexDataType> {
        if let Some(mut prepack) = self.streaming_prepack.take() {
            if !self.buffer.vertices.is_empty() {
                prepack.push_vertices(&self.buffer.vertices);
                self.buffer.vertices = Vec::new();
            }
            return prepack.finish(self.buffer.indices);
        }
        self.buffer.vertices.shrink_to_fit();
        self.buffer.indices.shrink_to_fit();
        self.buffer.into()
    }
}

#[cfg(test)]
mod tests;
