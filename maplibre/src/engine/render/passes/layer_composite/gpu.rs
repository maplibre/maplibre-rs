//! GPU pipelines, static mode uniform slots, and lazy offscreen render targets for `*-layer-blend`.

use crate::{
    render::{
        resource::{create_shader_module_from_wgsl, Texture},
        settings::Msaa,
        upload_queue::UploadQueue,
    },
    style::layer::LayerBlend,
};

const COMPOSITE_SHADER_SOURCE: &str = include_str!(concat!(
    env!("OUT_DIR"),
    "/wgsl/engine/render/gpu/shaders/layer_composite.wgsl"
));
const MAX_SHADER_MODE: u32 = 14;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CompositeUniform {
    mode: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PipelineKey {
    pub(super) format: wgpu::TextureFormat,
    pub(super) depth_format: wgpu::TextureFormat,
    pub(super) samples: u32,
}

pub(crate) struct LayerCompositePipelines {
    pub(super) key: PipelineKey,
    bind_group_layout: wgpu::BindGroupLayout,
    mode_buffer: wgpu::Buffer,
    pub(crate) mode_stride: u32,
    screen: wgpu::RenderPipeline,
    plus_lighter: wgpu::RenderPipeline,
    shader_blend: wgpu::RenderPipeline,
    blit_to_target: wgpu::RenderPipeline,
}

pub(crate) struct FrameCopyTargets {
    pub(crate) frame_color: Texture,
    pub(crate) backdrop_color: Texture,
    pub(crate) blit_bind_group: wgpu::BindGroup,
}

pub(crate) struct LayerCompositeTargets {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: wgpu::TextureFormat,
    pub(super) samples: u32,
    pub(crate) layer_color: Texture,
    pub(crate) layer_msaa: Option<Texture>,
    pub(crate) frame_copy: Option<FrameCopyTargets>,
    pub(crate) composite_bind_group: wgpu::BindGroup,
}

impl LayerCompositePipelines {
    pub(super) fn new(device: &wgpu::Device, queue: &UploadQueue, key: PipelineKey) -> Self {
        let bind_group_layout = create_composite_bind_group_layout(device);
        let (mode_buffer, mode_stride) = create_mode_uniform_buffer(device, queue);
        let shader = create_shader_module_from_wgsl(
            device,
            Some("layer composite"),
            COMPOSITE_SHADER_SOURCE,
        );
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layer composite"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let screen = build_composite_pipeline(
            device,
            &pipeline_layout,
            &shader,
            key,
            "layer composite screen",
            Some(screen_blend_state()),
            true,
        );
        let plus_lighter = build_composite_pipeline(
            device,
            &pipeline_layout,
            &shader,
            key,
            "layer composite plus-lighter",
            Some(plus_lighter_blend_state()),
            true,
        );
        let shader_blend = build_composite_pipeline(
            device,
            &pipeline_layout,
            &shader,
            key,
            "layer composite shader blend",
            Some(wgpu::BlendState::REPLACE),
            true,
        );
        let blit_to_target = build_composite_pipeline(
            device,
            &pipeline_layout,
            &shader,
            PipelineKey { samples: 1, ..key },
            "layer composite blit",
            Some(wgpu::BlendState::REPLACE),
            false,
        );
        Self {
            key,
            bind_group_layout,
            mode_buffer,
            mode_stride,
            screen,
            plus_lighter,
            shader_blend,
            blit_to_target,
        }
    }

    pub(crate) fn pipeline_for(&self, blend: LayerBlend) -> &wgpu::RenderPipeline {
        match blend {
            LayerBlend::Screen => &self.screen,
            LayerBlend::PlusLighter => &self.plus_lighter,
            _ => &self.shader_blend,
        }
    }

    #[inline]
    pub(super) fn draw_blit<'a>(
        &'a self,
        pass: &mut crate::render::tracked_pass::TrackedRenderPass<'a>,
        bind_group: &wgpu::BindGroup,
    ) {
        pass.set_pipeline(&self.blit_to_target);
        pass.set_bind_group(0, bind_group, &[0]);
        pass.draw(0..3, 0..1);
    }

    pub(super) fn create_bind_group(
        &self,
        device: &wgpu::Device,
        layer_view: &wgpu::TextureView,
        backdrop_view: &wgpu::TextureView,
        label: &str,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(layer_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(backdrop_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.mode_buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(size_of::<CompositeUniform>() as u64),
                    }),
                },
            ],
        })
    }
}

impl LayerCompositeTargets {
    pub(super) fn new(
        device: &wgpu::Device,
        pipelines: &LayerCompositePipelines,
        width: u32,
        height: u32,
        key: PipelineKey,
        needs_frame_copy: bool,
    ) -> Self {
        let msaa_one = Msaa { samples: 1 };
        let layer_color = Texture::new(
            Some("layer composite color"),
            device,
            key.format,
            width,
            height,
            msaa_one,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let layer_msaa = (key.samples > 1).then(|| {
            Texture::new(
                Some("layer composite msaa"),
                device,
                key.format,
                width,
                height,
                Msaa {
                    samples: key.samples,
                },
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
        });
        let frame_copy = needs_frame_copy
            .then(|| create_frame_copy_targets(device, pipelines, width, height, key.format));
        let backdrop_view = frame_copy
            .as_ref()
            .map_or(&*layer_color, |copy| &*copy.backdrop_color);
        let composite_bind_group = pipelines.create_bind_group(
            device,
            &layer_color,
            backdrop_view,
            "layer composite bind group",
        );
        Self {
            width,
            height,
            format: key.format,
            samples: key.samples,
            layer_color,
            layer_msaa,
            frame_copy,
            composite_bind_group,
        }
    }
}

fn create_frame_copy_targets(
    device: &wgpu::Device,
    pipelines: &LayerCompositePipelines,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> FrameCopyTargets {
    let msaa_one = Msaa { samples: 1 };
    let frame_color = Texture::new(
        Some("layer composite frame"),
        device,
        format,
        width,
        height,
        msaa_one,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );
    let backdrop_color = Texture::new(
        Some("layer composite backdrop"),
        device,
        format,
        width,
        height,
        msaa_one,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    let blit_bind_group = pipelines.create_bind_group(
        device,
        &frame_color,
        &frame_color,
        "layer composite blit bind group",
    );
    FrameCopyTargets {
        frame_color,
        backdrop_color,
        blit_bind_group,
    }
}

fn screen_blend_state() -> wgpu::BlendState {
    wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrc,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    }
}

fn plus_lighter_blend_state() -> wgpu::BlendState {
    wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    }
}

fn create_mode_uniform_buffer(device: &wgpu::Device, queue: &UploadQueue) -> (wgpu::Buffer, u32) {
    let align = device.limits().min_uniform_buffer_offset_alignment.max(16);
    let stride = align as usize;
    let slot_count = (MAX_SHADER_MODE as usize) + 1;
    let mut uniform_bytes = vec![0_u8; slot_count * stride];
    for mode in 0..=MAX_SHADER_MODE {
        let entry = CompositeUniform {
            mode,
            pad0: 0,
            pad1: 0,
            pad2: 0,
        };
        let offset = (mode as usize) * stride;
        if let Some(dst) = uniform_bytes.get_mut(offset..offset + size_of::<CompositeUniform>()) {
            dst.copy_from_slice(bytemuck::bytes_of(&entry));
        }
    }
    let buffer = queue.create_buffer_init(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("layer composite uniform modes"),
            contents: &uniform_bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        },
    );
    (buffer, align)
}

fn create_composite_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("layer composite"),
        entries: &[
            texture_entry(0),
            texture_entry(1),
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(
                        size_of::<CompositeUniform>() as u64
                    ),
                },
                count: None,
            },
        ],
    })
}

fn build_composite_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    key: PipelineKey,
    label: &str,
    blend: Option<wgpu::BlendState>,
    with_depth_stencil: bool,
) -> wgpu::RenderPipeline {
    let depth_stencil = with_depth_stencil.then_some(wgpu::DepthStencilState {
        format: key.depth_format,
        depth_write_enabled: Some(false),
        depth_compare: Some(wgpu::CompareFunction::Always),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: key.format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil,
        multisample: wgpu::MultisampleState {
            count: key.samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}
