//! GPU render-bundle encoder wrapper with pass-only command detection.

use std::ops::Range;

use super::RenderBundleTargetFormat;

/// Outcome of finalizing a [`BundleRecorder`].
pub(crate) enum BundleFinish {
    /// At least one draw was recorded with no pass-only fallback commands.
    Recorded(Option<u32>, wgpu::RenderBundle),
    /// No draws were emitted and no pass-only command aborted recording.
    Empty,
    /// Recording hit a pass-only command (e.g., mid-run stencil change) and must run directly.
    Aborted,
}

/// Records render commands into a [`wgpu::RenderBundleEncoder`] while detecting pass-only state
/// transitions that require falling back to direct pass encoding.
pub(crate) struct BundleRecorder<'w> {
    encoder: wgpu::RenderBundleEncoder<'w>,
    stencil_reference: Option<u32>,
    has_draws: bool,
    aborted: bool,
}

impl<'w> BundleRecorder<'w> {
    /// Starts a new render bundle encoder matching `target`.
    pub(crate) fn new(device: &'w wgpu::Device, target: RenderBundleTargetFormat) -> Self {
        let color_formats = [Some(target.color_format)];
        let encoder = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
            label: cfg!(debug_assertions).then_some("main_pass_vector_bundle"),
            color_formats: &color_formats,
            depth_stencil: Some(wgpu::RenderBundleDepthStencil {
                format: target.depth_stencil_format,
                depth_read_only: false,
                stencil_read_only: false,
            }),
            sample_count: target.sample_count,
            multiview: None,
        });
        Self {
            encoder,
            stencil_reference: None,
            has_draws: false,
            aborted: false,
        }
    }

    #[inline]
    pub(crate) fn set_pipeline(&mut self, pipeline: &'w wgpu::RenderPipeline) {
        if !self.aborted {
            self.encoder.set_pipeline(pipeline);
        }
    }

    #[inline]
    pub(crate) fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &wgpu::BindGroup,
        offsets: &[wgpu::DynamicOffset],
    ) {
        if !self.aborted {
            self.encoder.set_bind_group(index, bind_group, offsets);
        }
    }

    #[inline]
    pub(crate) fn set_vertex_buffer(&mut self, slot: u32, slice: wgpu::BufferSlice<'w>) {
        if !self.aborted {
            self.encoder.set_vertex_buffer(slot, slice);
        }
    }

    #[inline]
    pub(crate) fn set_index_buffer(
        &mut self,
        slice: wgpu::BufferSlice<'w>,
        format: wgpu::IndexFormat,
    ) {
        if !self.aborted {
            self.encoder.set_index_buffer(slice, format);
        }
    }

    #[inline]
    pub(crate) fn set_stencil_reference(&mut self, reference: u32) {
        if self.aborted {
            return;
        }
        if self.has_draws && self.stencil_reference != Some(reference) {
            self.aborted = true;
            return;
        }
        self.stencil_reference = Some(reference);
    }

    #[inline]
    pub(crate) fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if !self.aborted {
            self.has_draws = true;
            self.encoder.draw(vertices, instances);
        }
    }

    #[inline]
    pub(crate) fn draw_indexed(
        &mut self,
        indices: Range<u32>,
        base_vertex: i32,
        instances: Range<u32>,
    ) {
        if !self.aborted {
            self.has_draws = true;
            self.encoder.draw_indexed(indices, base_vertex, instances);
        }
    }

    #[inline]
    pub(crate) fn draw_indirect(
        &mut self,
        indirect_buffer: &'w wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        if !self.aborted {
            self.has_draws = true;
            self.encoder.draw_indirect(indirect_buffer, indirect_offset);
        }
    }

    #[inline]
    pub(crate) fn draw_indexed_indirect(
        &mut self,
        indirect_buffer: &'w wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        if !self.aborted {
            self.has_draws = true;
            self.encoder
                .draw_indexed_indirect(indirect_buffer, indirect_offset);
        }
    }

    #[inline]
    pub(crate) fn abort(&mut self) {
        self.aborted = true;
    }

    /// Finishes the bundle, distinguishing recorded, empty, and aborted outcomes.
    pub(crate) fn finish(self) -> BundleFinish {
        if self.aborted {
            return BundleFinish::Aborted;
        }
        if !self.has_draws {
            return BundleFinish::Empty;
        }
        let bundle = self
            .encoder
            .finish(&wgpu::RenderBundleDescriptor { label: None });
        BundleFinish::Recorded(self.stencil_reference, bundle)
    }
}
