//! Per-layer elevation ramp uniform buffers and bind groups for `fill-extrusion-color`.

use bytemuck::{Pod, Zeroable};
use rustc_hash::FxHashMap;

use crate::{
    render::upload_queue::UploadQueue,
    style::{hillshade::MAX_RAMP_STOPS, layer::LayerPaint, Style, StyleLayerId},
};

/// GPU uniform layout for evaluating an elevation ramp on extruded geometry in the fragment stage.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub(crate) struct ExtrusionElevationUniforms {
    /// Active stop count in `[1, MAX_RAMP_STOPS]`.
    pub stop_count: u32,
    /// Padding aligning `elevations` to 16 bytes.
    pub _pad: [u32; 3],
    /// Ascending stop elevations in metres, packed four per `vec4<f32>`.
    pub elevations: [[f32; 4]; MAX_RAMP_STOPS / 4],
    /// Premultiplied RGBA stop colours matching [`Self::elevations`].
    pub colors: [[f32; 4]; MAX_RAMP_STOPS],
}

impl ExtrusionElevationUniforms {
    /// Packs `(elevation_meters, premultiplied_rgba)` stops into the fixed-size uniform block.
    pub(crate) fn from_ramp(ramp: &[(f32, [f32; 4])]) -> Self {
        let mut uniforms = Self {
            stop_count: ramp.len().min(MAX_RAMP_STOPS) as u32,
            _pad: [0; 3],
            elevations: [[0.0; 4]; MAX_RAMP_STOPS / 4],
            colors: [[0.0; 4]; MAX_RAMP_STOPS],
        };
        for (index, (elevation, color)) in ramp.iter().take(MAX_RAMP_STOPS).enumerate() {
            if let Some(slot) = uniforms
                .elevations
                .get_mut(index / 4)
                .and_then(|vec4| vec4.get_mut(index % 4))
            {
                *slot = *elevation;
            }
            if let Some(dst) = uniforms.colors.get_mut(index) {
                *dst = *color;
            }
        }
        uniforms
    }
}

/// Bind group layout descriptor (`@group(1) @binding(0)`) for elevation-colored extrusions.
pub(crate) fn layout_entries() -> [wgpu::BindGroupLayoutEntry; 1] {
    [wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<
                ExtrusionElevationUniforms,
            >() as u64),
        },
        count: None,
    }]
}

struct ElevationEntry {
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    last_ramp: Vec<(f32, [f32; 4])>,
}

impl Drop for ElevationEntry {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

/// Cached per-layer GPU uniform buffers for `fill-extrusion-color` expressions using `["elevation"]`.
pub(crate) struct ExtrusionElevationResources {
    layout: wgpu::BindGroupLayout,
    entries: FxHashMap<StyleLayerId, ElevationEntry>,
    last_update: Option<(u64, u64)>,
    bind_group_generation: u64,
}

impl ExtrusionElevationResources {
    /// Creates an empty cache backed by the shared `@group(1)` bind group layout.
    pub(crate) fn new(layout: wgpu::BindGroupLayout) -> Self {
        Self {
            layout,
            entries: FxHashMap::default(),
            last_update: None,
            bind_group_generation: crate::render::render_bundle::next_render_bundle_generation(),
        }
    }

    #[inline]
    pub(crate) fn bind_group_generation(&self) -> u64 {
        self.bind_group_generation
    }

    /// Synchronizes uniform buffers for visible elevation-colored extrusion layers, skipping GPU writes when unchanged.
    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &UploadQueue,
        style: &Style,
        zoom: f64,
    ) {
        let key = (style.revision(), zoom.to_bits());
        if self.last_update == Some(key) {
            return;
        }
        self.last_update = Some(key);

        let mut active_ids = Vec::new();
        for layer in &style.layers {
            let Some(LayerPaint::FillExtrusion(paint)) = layer.paint.as_ref() else {
                continue;
            };
            if layer.is_hidden() || !paint.uses_elevation_color() {
                continue;
            }
            let layer_id = layer.layer_id();
            active_ids.push(layer_id);
            let ramp = paint.elevation_ramp_at(zoom);
            if let Some(entry) = self.entries.get_mut(&layer_id) {
                if entry.last_ramp != ramp {
                    let uniforms = ExtrusionElevationUniforms::from_ramp(&ramp);
                    queue.write_buffer(&entry.buffer, 0, bytemuck::bytes_of(&uniforms));
                    entry.last_ramp = ramp;
                }
                continue;
            }
            let uniforms = ExtrusionElevationUniforms::from_ramp(&ramp);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("fill_extrusion_elevation_uniforms"),
                size: std::mem::size_of::<ExtrusionElevationUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&uniforms));
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fill_extrusion_elevation_bind_group"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            self.entries.insert(
                layer_id,
                ElevationEntry {
                    buffer,
                    bind_group,
                    last_ramp: ramp,
                },
            );
            self.bind_group_generation =
                crate::render::render_bundle::next_render_bundle_generation();
        }

        let before = self.entries.len();
        self.entries
            .retain(|layer_id, _| active_ids.contains(layer_id));
        if self.entries.len() != before {
            self.bind_group_generation =
                crate::render::render_bundle::next_render_bundle_generation();
        }
    }

    /// Returns the `@group(1)` bind group for `layer_id`, if prepared.
    pub(crate) fn binding(&self, layer_id: StyleLayerId) -> Option<&wgpu::BindGroup> {
        self.entries.get(&layer_id).map(|entry| &entry.bind_group)
    }
}
