use super::{attribute, FillShaderFeatureMetadata, GpuShaderVertex, Shader, ShaderTileMetadata};
use crate::render::resource::{FragmentState, VertexBufferLayout, VertexState};

/// The fill shader with the fill replaced by a repeating image.
pub struct FillPatternShader {
    /// Format of the color attachment used by the render pipeline.
    pub format: wgpu::TextureFormat,
}

impl Shader for FillPatternShader {
    fn describe_vertex(&self) -> VertexState {
        VertexState {
            source: concat!(
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/projection.vertex.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/fill_pattern.vertex.wgsl"
                ))
            ),
            ..FillShader {
                format: self.format,
            }
            .describe_vertex()
        }
    }

    fn describe_fragment(&self) -> FragmentState {
        FragmentState {
            source: include_str!(concat!(
                env!("OUT_DIR"),
                "/wgsl/engine/render/gpu/shaders/fill_pattern.fragment.wgsl"
            )),
            ..FillShader {
                format: self.format,
            }
            .describe_fragment()
        }
    }
}

/// Polygon-fill shader with premultiplied-alpha output.
pub struct FillShader {
    /// Format of the color attachment used by the render pipeline.
    pub format: wgpu::TextureFormat,
}

fn fill_flat_tile_layout() -> VertexBufferLayout {
    let mut attrs = ShaderTileMetadata::transform_attributes().to_vec();
    attrs.push(attribute(
        std::mem::offset_of!(ShaderTileMetadata, zoom_factor) as u64,
        wgpu::VertexFormat::Float32,
        9,
    ));
    ShaderTileMetadata::instance_layout(attrs)
}

impl FillShader {
    /// Returns either the globe-aware vertex descriptor or the lean flat-Mercator variant.
    pub fn describe_vertex_for_globe(&self, globe: bool) -> VertexState {
        if globe {
            self.describe_vertex()
        } else {
            VertexState {
                source: include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/fill_flat.vertex.wgsl"
                )),
                entry_point: "main",
                buffers: vec![
                    fill_vertex_layout(),
                    fill_flat_tile_layout(),
                    fill_layer_layout(),
                    fill_feature_layout(),
                ],
            }
        }
    }

    /// Returns the compact 4-byte `[i16; 2]` vertex descriptor for uniform-color fills without
    /// per-vertex normals or feature metadata slot 3.
    pub fn describe_vertex_compact(&self, globe: bool) -> VertexState {
        self.describe_vertex_compact_mode(globe, false)
    }

    /// Returns the compact 8-byte `[i16; 4]` vertex descriptor for uniform-color antialiased fills
    /// carrying `[x, y]` and Q11 `[nx, ny]` normals without feature metadata slot 3.
    pub fn describe_vertex_compact_outlined(&self, globe: bool) -> VertexState {
        self.describe_vertex_compact_mode(globe, true)
    }

    fn describe_vertex_compact_mode(&self, globe: bool, outlined: bool) -> VertexState {
        let source = if globe {
            concat!(
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/projection.vertex.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/fill.vertex.wgsl"
                ))
            )
        } else {
            include_str!(concat!(
                env!("OUT_DIR"),
                "/wgsl/engine/render/gpu/shaders/fill_flat.vertex.wgsl"
            ))
        };
        let tile_layout = if globe {
            ShaderTileMetadata::basic_layout()
        } else if outlined {
            fill_flat_tile_layout()
        } else {
            ShaderTileMetadata::instance_layout(ShaderTileMetadata::transform_attributes().to_vec())
        };
        let (entry_point, vertex_layout) = if outlined {
            (
                "main_compact_outlined",
                fill_compact_outlined_vertex_layout(),
            )
        } else {
            ("main_compact", fill_compact_vertex_layout())
        };
        VertexState {
            source,
            entry_point,
            buffers: vec![vertex_layout, tile_layout, fill_compact_layer_layout()],
        }
    }

    /// Returns the opaque fragment state (`blend: None`) for fills whose alpha is `1.0`, enabling
    /// Apple Silicon TBDR hardware hidden-surface removal.
    pub fn describe_fragment_opaque(&self) -> FragmentState {
        FragmentState {
            targets: vec![Some(wgpu::ColorTargetState {
                format: self.format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            ..self.describe_fragment()
        }
    }

    /// Returns the fragment state with WGSL `[0, 4096)` tile-bounds clipping for no-stencil flat draws.
    pub fn describe_fragment_clipped(&self, opaque: bool) -> FragmentState {
        let mut frag = if opaque {
            self.describe_fragment_opaque()
        } else {
            self.describe_fragment()
        };
        frag.entry_point = "main_clipped";
        frag
    }
}

fn fill_vertex_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<GpuShaderVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![
            attribute(0, wgpu::VertexFormat::Float32x2, 0),
            attribute(
                wgpu::VertexFormat::Float32x2.size(),
                wgpu::VertexFormat::Float32x2,
                1,
            ),
        ],
    }
}

fn fill_compact_vertex_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: 4,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![attribute(0, wgpu::VertexFormat::Sint16x2, 0)],
    }
}

fn fill_compact_outlined_vertex_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: 8,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![attribute(0, wgpu::VertexFormat::Sint16x4, 0)],
    }
}

fn fill_compact_layer_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<super::ShaderLayerMetadata>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: vec![
            attribute(
                2 * wgpu::VertexFormat::Float32.size(),
                wgpu::VertexFormat::Float32x2,
                15,
            ),
            attribute(
                std::mem::offset_of!(super::ShaderLayerMetadata, uniform_color) as u64,
                wgpu::VertexFormat::Float32x4,
                8,
            ),
        ],
    }
}

fn fill_layer_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<super::ShaderLayerMetadata>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: vec![attribute(
            2 * wgpu::VertexFormat::Float32.size(),
            wgpu::VertexFormat::Float32x2,
            15,
        )],
    }
}

fn fill_feature_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<FillShaderFeatureMetadata>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![attribute(0, wgpu::VertexFormat::Unorm8x4, 8)],
    }
}

impl Shader for FillShader {
    fn describe_vertex(&self) -> VertexState {
        VertexState {
            source: concat!(
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/projection.vertex.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/fill.vertex.wgsl"
                ))
            ),
            entry_point: "main",
            buffers: vec![
                fill_vertex_layout(),
                ShaderTileMetadata::basic_layout(),
                fill_layer_layout(),
                fill_feature_layout(),
            ],
        }
    }

    fn describe_fragment(&self) -> FragmentState {
        FragmentState {
            source: include_str!(concat!(
                env!("OUT_DIR"),
                "/wgsl/engine/render/gpu/shaders/fill.fragment.wgsl"
            )),
            entry_point: "main",
            targets: vec![Some(wgpu::ColorTargetState {
                format: self.format,
                // Fill colours arrive premultiplied; blending them over what is already drawn
                // keeps translucent fills composited and the target's alpha at one where the
                // background covers, which the terrain drape relies on to stay opaque.
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }
    }
}
