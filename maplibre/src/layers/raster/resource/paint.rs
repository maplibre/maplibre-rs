use std::hash::{Hash, Hasher};

use super::RasterResources;
use crate::raster::paint::RasterUniforms;

fn paint_without_align(uniforms: &RasterUniforms) -> RasterUniforms {
    let mut stripped = *uniforms;
    stripped.align = [0.0; 2];
    stripped
}

impl RasterResources {
    /// Writes a layer's paint uniforms, creating its buffer on first use.
    pub fn write_layer_paint(
        &mut self,
        device: &wgpu::Device,
        queue: &crate::render::upload_queue::UploadQueue,
        layer_id: &str,
        uniforms: &RasterUniforms,
    ) {
        self.write_paint(device, queue, (layer_id, false), uniforms);
    }

    /// Writes the paint the layer's departing tiles draw with while they fade out.
    pub fn write_departing_paint(
        &mut self,
        device: &wgpu::Device,
        queue: &crate::render::upload_queue::UploadQueue,
        layer_id: &str,
        uniforms: &RasterUniforms,
    ) {
        self.write_paint(device, queue, (layer_id, true), uniforms);
    }

    fn write_paint(
        &mut self,
        device: &wgpu::Device,
        queue: &crate::render::upload_queue::UploadQueue,
        (layer_id, departing): (&str, bool),
        uniforms: &RasterUniforms,
    ) {
        let key = (crate::style::StyleLayerId::intern(layer_id), departing);
        let pipeline = &self.pipeline;
        let (buffer, _, last_bytes) = self.layer_paints.entry(key).or_insert_with(|| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Raster layer paint"),
                size: std::mem::size_of::<RasterUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Raster layer paint"),
                layout: &pipeline.get_bind_group_layout(2),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            (buffer, bind_group, None)
        });
        let bytes = *bytemuck::from_bytes::<[u8; std::mem::size_of::<RasterUniforms>()]>(
            bytemuck::bytes_of(uniforms),
        );
        if last_bytes.as_ref() != Some(&bytes) {
            let content_changed = last_bytes.as_ref().is_none_or(|prev| {
                let prev_u: RasterUniforms = bytemuck::pod_read_unaligned(prev);
                paint_without_align(&prev_u) != paint_without_align(uniforms)
            });
            queue.write_buffer(buffer, 0, &bytes);
            *last_bytes = Some(bytes);
            if !departing && content_changed {
                self.mutation_gen = self.mutation_gen.wrapping_add(1);
            }
        }
    }

    /// Evaluated opacity of `layer` from its most recently written non-departing paint uniforms.
    pub(crate) fn layer_opacity(&self, layer: &str) -> Option<f32> {
        let key = (crate::style::StyleLayerId::intern(layer), false);
        let bytes = self.layer_paints.get(&key)?.2.as_ref()?;
        let uniforms: RasterUniforms = bytemuck::pod_read_unaligned(bytes);
        Some(uniforms.opacity)
    }

    /// Hash of `layer`'s most recently written non-departing paint uniforms (excluding `align`).
    pub(crate) fn layer_paint_fingerprint(&self, layer: &str) -> Option<u64> {
        let key = (crate::style::StyleLayerId::intern(layer), false);
        let bytes = self.layer_paints.get(&key)?.2.as_ref()?;
        let uniforms: RasterUniforms = bytemuck::pod_read_unaligned(bytes);
        let stripped = paint_without_align(&uniforms);
        let mut hasher = rustc_hash::FxHasher::default();
        bytemuck::bytes_of(&stripped).hash(&mut hasher);
        Some(hasher.finish())
    }

    /// The paint bind group of a layer written this frame, or of its departing tiles.
    #[inline]
    pub(crate) fn layer_paint(
        &self,
        layer_id: crate::style::StyleLayerId,
        departing: bool,
    ) -> Option<&wgpu::BindGroup> {
        self.layer_paints
            .get(&(layer_id, departing))
            .map(|(_, group, _)| group)
    }
}

#[cfg(test)]
mod tests {
    use super::RasterUniforms;

    #[test]
    fn pod_read_unaligned_handles_arbitrary_byte_alignment() {
        let mut uniforms = RasterUniforms {
            spin_weights: [1.0, 0.0, 0.0, 0.0],
            opacity: 0.37,
            saturation_factor: 0.0,
            contrast_factor: 1.0,
            brightness_min: 0.0,
            brightness_max: 1.0,
            nearest: 0.0,
            align: [0.0, 0.0],
        };
        uniforms.opacity = 0.37;
        let bytes = bytemuck::bytes_of(&uniforms);
        let mut unaligned = vec![0_u8; bytes.len() + 3];
        unaligned[1..1 + bytes.len()].copy_from_slice(bytes);
        let decoded: RasterUniforms = bytemuck::pod_read_unaligned(&unaligned[1..1 + bytes.len()]);
        assert!((decoded.opacity - 0.37).abs() < 1e-6);
    }

    #[test]
    fn align_only_change_preserves_paint_fingerprint() {
        use std::hash::{Hash, Hasher};

        let fp = |u: &RasterUniforms| {
            let stripped = super::paint_without_align(u);
            let mut hasher = rustc_hash::FxHasher::default();
            bytemuck::bytes_of(&stripped).hash(&mut hasher);
            hasher.finish()
        };
        let a = RasterUniforms {
            spin_weights: [1.0, 0.0, 0.0, 0.0],
            opacity: 0.75,
            saturation_factor: 0.0,
            contrast_factor: 1.0,
            brightness_min: 0.0,
            brightness_max: 1.0,
            nearest: 0.0,
            align: [0.001, -0.002],
        };
        let mut b = a;
        b.align = [0.009, 0.004];
        assert_eq!(
            super::paint_without_align(&a),
            super::paint_without_align(&b)
        );
        assert_eq!(fp(&a), fp(&b));
        b.opacity = 0.50;
        assert_ne!(
            super::paint_without_align(&a),
            super::paint_without_align(&b)
        );
        assert_ne!(fp(&a), fp(&b));
    }
}
