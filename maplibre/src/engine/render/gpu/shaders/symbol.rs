//! Symbol pipeline vertex buffers and premultiplied color blending.
use super::*;

/// Text and icon shader with atlas sampling, collision opacity and terrain occlusion.
pub struct SymbolShader {
    /// Format of the color attachment used by the render pipeline.
    pub format: wgpu::TextureFormat,
}

impl SymbolShader {
    /// Returns the globe-aware vertex descriptor or the lean flat-Mercator variant (`flat_main`).
    pub fn describe_vertex_for_globe(&self, globe: bool) -> VertexState {
        let mut vertex = self.describe_vertex();
        if !globe {
            vertex.entry_point = "flat_main";
        }
        vertex
    }
}

impl Shader for SymbolShader {
    fn describe_vertex(&self) -> VertexState {
        VertexState {
            source: concat!(
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/projection.vertex.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/symbol_uniforms.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/sdf.vertex.wgsl"
                ))
            ),
            entry_point: "main",
            buffers: vec![
                VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuSymbolQuad>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: wgpu::vertex_attr_array![
                        0 => Sint16x4,
                        1 => Sint16x4,
                        2 => Uint16x4,
                        3 => Sint32x2,
                        4 => Uint32x2
                    ]
                    .to_vec(),
                },
                VertexBufferLayout {
                    array_stride: std::mem::size_of::<SDFShaderFeatureMetadata>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: wgpu::vertex_attr_array![
                        5 => Uint32x4,
                        6 => Float32x2,
                        7 => Unorm8x4,
                        8 => Unorm8x4
                    ]
                    .to_vec(),
                },
            ],
        }
    }

    fn describe_fragment(&self) -> FragmentState {
        FragmentState {
            source: concat!(
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/symbol_uniforms.wgsl"
                )),
                include_str!(concat!(
                    env!("OUT_DIR"),
                    "/wgsl/engine/render/gpu/shaders/sdf.fragment.wgsl"
                ))
            ),
            entry_point: "main",
            targets: vec![Some(wgpu::ColorTargetState {
                format: self.format,
                write_mask: wgpu::ColorWrites::ALL,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            })],
        }
    }
}
