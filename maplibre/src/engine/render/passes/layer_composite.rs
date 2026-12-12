//! Offscreen layer targets, backdrop copies, and GPU pipelines for W3C `*-layer-blend`.

use rustc_hash::FxHashMap;

use self::gpu::{LayerCompositePipelines, LayerCompositeTargets, PipelineKey};
use crate::{
    render::{settings::Msaa, upload_queue::UploadQueue},
    style::{layer::LayerBlend, Style, StyleLayerId},
    window::PhysicalSize,
};

pub(crate) mod draw;
mod gpu;
mod pass_ops;
pub(crate) mod translucent;
pub(crate) use pass_ops::{frame_needs_backdrop_copy, has_active_blends};

/// Surface format and MSAA dimensions used to size layer-composite GPU resources.
#[derive(Clone, Copy)]
pub(crate) struct CompositeSurfaceSpec {
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) depth_format: wgpu::TextureFormat,
    pub(crate) size: PhysicalSize,
    pub(crate) msaa: Msaa,
}

/// Lazily allocated offscreen targets and blend pipelines for non-normal `*-layer-blend` layers.
#[derive(Default)]
pub(crate) struct LayerCompositeResources {
    style_rev: Option<u64>,
    blends: FxHashMap<StyleLayerId, LayerBlend>,
    any_reads_backdrop: bool,
    pub(super) pipelines: Option<LayerCompositePipelines>,
    pub(super) targets: Option<LayerCompositeTargets>,
}

impl LayerCompositeResources {
    /// Blend mode configured for `layer_id`, defaulting to `LayerBlend::Normal`.
    #[inline]
    pub(crate) fn blend_of(&self, layer_id: StyleLayerId) -> LayerBlend {
        self.blends
            .get(&layer_id)
            .copied()
            .unwrap_or(LayerBlend::Normal)
    }

    /// Whether the style contains no layers requiring blend isolation.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.blends.is_empty()
    }

    /// Whether offscreen targets match `needs_frame_copy` and pipelines are initialized.
    pub(crate) fn is_ready(&self, needs_frame_copy: bool) -> bool {
        let Some(targets) = &self.targets else {
            return false;
        };
        self.pipelines.is_some() && (!needs_frame_copy || targets.frame_copy.is_some())
    }

    #[cfg(all(test, feature = "headless"))]
    pub(crate) fn has_allocated_targets(&self) -> bool {
        self.targets.is_some() || self.pipelines.is_some()
    }
}

/// Updates `LayerCompositeResources` for the active style and target surface dimensions.
///
/// Styles with only `normal` blend modes release any prior offscreen targets immediately and take
/// a single cached branch with zero allocations.
pub(crate) fn sync_layer_composite(
    world: &mut crate::tcs::world::World,
    style: &Style,
    device: &wgpu::Device,
    queue: &UploadQueue,
    surface: CompositeSurfaceSpec,
) {
    let Some(res) = world.resources.get_mut::<LayerCompositeResources>() else {
        return;
    };
    let style_rev = style.revision();
    if res.style_rev == Some(style_rev) && res.blends.is_empty() {
        return;
    }
    if res.style_rev != Some(style_rev) {
        res.style_rev = Some(style_rev);
        res.blends.clear();
        for layer in &style.layers {
            let blend = layer.layer_blend();
            if !blend.is_normal() {
                res.blends.insert(layer.layer_id(), blend);
            }
        }
        res.any_reads_backdrop = res.blends.values().any(|blend| blend.reads_backdrop());
    }
    if res.blends.is_empty() {
        res.targets = None;
        return;
    }
    let key = PipelineKey {
        format: surface.format,
        depth_format: surface.depth_format,
        samples: surface.msaa.samples.max(1),
    };
    let recreate_pipelines = res.pipelines.as_ref().is_none_or(|p| p.key != key);
    if recreate_pipelines {
        res.pipelines = Some(LayerCompositePipelines::new(device, queue, key));
        res.targets = None;
    }
    let (width, height) = (surface.size.width(), surface.size.height());
    if width == 0 || height == 0 {
        res.targets = None;
        return;
    }
    let needs_frame_copy = res.any_reads_backdrop;
    let recreate_targets = res.targets.as_ref().is_none_or(|t| {
        t.width != width
            || t.height != height
            || t.format != surface.format
            || t.samples != key.samples
            || (t.frame_copy.is_some() != needs_frame_copy)
    });
    if recreate_targets && let Some(pipelines) = &res.pipelines {
        res.targets = Some(LayerCompositeTargets::new(
            device,
            pipelines,
            width,
            height,
            key,
            needs_frame_copy,
        ));
    }
}
