//! 3D landmark triangle mesh shader for MLT v2 `Meshes` layers.

use super::{
    attribute, FillShaderFeatureMetadata, MeshVertex, Shader, ShaderLayerMetadata,
    ShaderTileMetadata,
};
use crate::render::resource::{FragmentState, VertexBufferLayout, VertexState};

/// Which pass of a 3D landmark mesh a pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshPass {
    /// Single-pass opaque draw writing reversed-Z depth and lit colour directly.
    Opaque,
    /// Depth pre-pass for translucent meshes so only the nearest surface shades once.
    Depth,
    /// Lit colour pass for translucent meshes matching the nearest depth with `STENCIL_MARK`.
    Color,
}

/// 3D landmark triangle mesh shader lit by the style's root directional light (`ExtrusionLight`).
pub struct MeshShader {
    /// Format of the colour attachment used by the render pipeline.
    pub format: wgpu::TextureFormat,
    /// Which pass of the mesh pipeline this shader describes.
    pub pass: MeshPass,
}

fn mesh_vertex_source() -> &'static str {
    concat!(
        include_str!(concat!(
            env!("OUT_DIR"),
            "/wgsl/engine/render/gpu/shaders/projection.vertex.wgsl"
        )),
        include_str!(concat!(
            env!("OUT_DIR"),
            "/wgsl/engine/render/gpu/shaders/mesh.vertex.wgsl"
        ))
    )
}

fn mesh_vertex_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<MeshVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![
            attribute(
                std::mem::offset_of!(MeshVertex, position) as u64,
                wgpu::VertexFormat::Float32x2,
                0,
            ),
            attribute(
                std::mem::offset_of!(MeshVertex, elevation) as u64,
                wgpu::VertexFormat::Float32,
                1,
            ),
            attribute(
                std::mem::offset_of!(MeshVertex, normal_oct) as u64,
                wgpu::VertexFormat::Snorm16x2,
                3,
            ),
        ],
    }
}

fn mesh_layer_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<ShaderLayerMetadata>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: vec![
            attribute(
                std::mem::offset_of!(ShaderLayerMetadata, translate) as u64,
                wgpu::VertexFormat::Float32x2,
                15,
            ),
            attribute(
                std::mem::offset_of!(ShaderLayerMetadata, stroke_color) as u64,
                wgpu::VertexFormat::Float32x4,
                12,
            ),
            attribute(
                std::mem::offset_of!(ShaderLayerMetadata, circle_params) as u64,
                wgpu::VertexFormat::Float32x4,
                13,
            ),
            attribute(
                std::mem::offset_of!(ShaderLayerMetadata, circle_flags) as u64,
                wgpu::VertexFormat::Float32x4,
                14,
            ),
        ],
    }
}

fn mesh_feature_layout() -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: std::mem::size_of::<FillShaderFeatureMetadata>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: vec![attribute(0, wgpu::VertexFormat::Unorm8x4, 8)],
    }
}

impl MeshShader {
    /// Selects either flat Mercator or globe-aware vertex entry points.
    pub fn describe_vertex_for_globe(&self, globe: bool) -> VertexState {
        let mut vertex = self.describe_vertex();
        if !globe {
            vertex.entry_point = match self.pass {
                MeshPass::Depth => "flat_depth_main",
                MeshPass::Opaque | MeshPass::Color => "flat_main",
            };
        }
        vertex
    }

    /// Selects either flat Mercator or globe-clipped fragment entry points.
    pub fn describe_fragment_for_globe(&self, globe: bool) -> FragmentState {
        let entry_point = match (self.pass, globe) {
            (MeshPass::Depth, true) => "depth_globe",
            (MeshPass::Depth, false) => "depth_flat",
            (MeshPass::Opaque | MeshPass::Color, true) => "main",
            (MeshPass::Opaque | MeshPass::Color, false) => "main_flat",
        };
        let (blend, write_mask) = match self.pass {
            MeshPass::Depth => (
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                wgpu::ColorWrites::empty(),
            ),
            MeshPass::Opaque => (None, wgpu::ColorWrites::ALL),
            MeshPass::Color => (
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                wgpu::ColorWrites::ALL,
            ),
        };
        FragmentState {
            source: include_str!(concat!(
                env!("OUT_DIR"),
                "/wgsl/engine/render/gpu/shaders/mesh.fragment.wgsl"
            )),
            entry_point,
            targets: vec![Some(wgpu::ColorTargetState {
                format: self.format,
                blend,
                write_mask,
            })],
        }
    }
}

impl Shader for MeshShader {
    fn describe_vertex(&self) -> VertexState {
        VertexState {
            source: mesh_vertex_source(),
            entry_point: match self.pass {
                MeshPass::Depth => "depth_main",
                MeshPass::Opaque | MeshPass::Color => "main",
            },
            buffers: vec![
                mesh_vertex_layout(),
                ShaderTileMetadata::basic_layout(),
                mesh_layer_layout(),
                mesh_feature_layout(),
            ],
        }
    }

    fn describe_fragment(&self) -> FragmentState {
        self.describe_fragment_for_globe(true)
    }
}
