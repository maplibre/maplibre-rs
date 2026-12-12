//! Drape-pass settled `LineDashResources` uniform maintenance keyed by `drape_zoom`.

use rustc_hash::FxHashMap;

use super::{
    crossfade::{eval_floor_width, evaluate_dash_patterns},
    entry::{create_entry, DashEntry, DashSpec},
    image::{line_image, pattern_image, LineImage},
    pixels::dash_scale,
    LineDashResources, SETTLED_CROSSFADE,
};
use crate::{
    render::upload_queue::UploadQueue,
    style::{layer::LayerPaint, Style, StyleLayerId},
};

impl LineDashResources {
    /// Updates settled, crossfade-free dash uniforms evaluated at `drape_zoom` so terrain drapes
    /// never bake mid-fade ghosts or `style_zoom - drape_zoom` phase drift.
    pub(crate) fn update_drape(
        &mut self,
        device: &wgpu::Device,
        queue: &UploadQueue,
        style: &Style,
        drape_zoom: f64,
    ) {
        let scale = dash_scale(drape_zoom);
        let floor_z = drape_zoom.floor();
        let floor_z_bits = (floor_z as f32).to_bits();
        let key = (style.revision(), style.images.len(), drape_zoom.to_bits());
        if self.last_drape_key == Some(key) {
            return;
        }
        let pattern_epoch = (style.revision(), style.images.len(), floor_z_bits);
        if self.last_drape_pattern_epoch == Some(pattern_epoch) && !self.has_line_pattern_layer {
            for entry in self.drape_entries.values_mut() {
                let floor_width = entry.floor_width;
                entry.refresh_uniform(queue, scale, SETTLED_CROSSFADE, floor_width);
            }
            for entry in self.drape_images.values_mut() {
                let floor_width = entry.floor_width;
                entry.refresh_uniform(queue, scale, SETTLED_CROSSFADE, floor_width);
            }
            self.last_drape_key = Some(key);
            return;
        }
        sync_drape_epoch(self, device, queue, style, (drape_zoom, floor_z, scale));
        self.last_drape_pattern_epoch = Some(pattern_epoch);
        self.last_drape_key = Some(key);
    }
}

fn sync_drape_epoch(
    res: &mut LineDashResources,
    device: &wgpu::Device,
    queue: &UploadQueue,
    style: &Style,
    (drape_zoom, floor_z, scale): (f64, f64, f32),
) {
    let mut drape_changed = false;
    res.drape_entries.retain(|id, entry| {
        let keep = style.layers.iter().any(|layer| layer.layer_id() == *id);
        if !keep {
            queue.cancel_staged_buffer(&entry.uniform);
            drape_changed = true;
        }
        keep
    });
    res.sync_per_feature_layers(style);
    res.has_line_pattern_layer = style.layers.iter().any(|layer| {
        matches!(
            &layer.paint,
            Some(LayerPaint::Line(paint)) if paint.line_pattern.is_some()
        )
    });
    sync_drape_images(
        &mut res.drape_images,
        &res.per_feature,
        (&res.layout, device, queue),
        style,
        scale,
    );
    for layer in &style.layers {
        let Some(LayerPaint::Line(paint)) = &layer.paint else {
            continue;
        };
        let layer_id = layer.layer_id();
        let (_, pattern) = evaluate_dash_patterns(paint, floor_z, true);
        let image = line_image(paint, style, drape_zoom);
        let floor_width = eval_floor_width(paint, drape_zoom);
        let round = !pattern.is_empty()
            && crate::style::line_stroke::LineStroke::of_layer(layer).cap
                == crate::style::line_stroke::LineCap::Round;
        if pattern.is_empty() && image == LineImage::None {
            if let Some(old) = res.drape_entries.remove(&layer_id) {
                queue.cancel_staged_buffer(&old.uniform);
                drape_changed = true;
            }
            continue;
        }
        if let Some(entry) = res.drape_entries.get_mut(&layer_id).filter(|entry| {
            entry.from_pattern == pattern
                && entry.to_pattern == pattern
                && entry.round == round
                && entry.image == image
        }) {
            entry.refresh_uniform(queue, scale, SETTLED_CROSSFADE, floor_width);
            continue;
        }
        let created = create_entry(
            device,
            queue,
            &res.layout,
            DashSpec {
                from_pattern: &pattern,
                to_pattern: &pattern,
                round,
                floor_width,
            },
            (&image, scale, SETTLED_CROSSFADE),
        );
        if let Some(old) = res.drape_entries.insert(layer_id, created) {
            queue.cancel_staged_buffer(&old.uniform);
        }
        drape_changed = true;
    }
    if drape_changed {
        res.bump_generation();
    }
}

fn sync_drape_images(
    images: &mut FxHashMap<u32, DashEntry>,
    per_feature: &rustc_hash::FxHashSet<StyleLayerId>,
    (layout, device, queue): (&wgpu::BindGroupLayout, &wgpu::Device, &UploadQueue),
    style: &Style,
    scale: f32,
) {
    if per_feature.is_empty() {
        for (_, old) in images.drain() {
            queue.cancel_staged_buffer(&old.uniform);
        }
        return;
    }
    let mut keys = rustc_hash::FxHashSet::default();
    for (name, image) in &style.images {
        let key = crate::style::pattern_key::pattern_key(name);
        keys.insert(key);
        let Some(line_image) = pattern_image(image) else {
            if let Some(old) = images.remove(&key) {
                queue.cancel_staged_buffer(&old.uniform);
            }
            continue;
        };
        if let Some(entry) = images
            .get_mut(&key)
            .filter(|entry| entry.image == line_image)
        {
            entry.refresh_uniform(queue, scale, SETTLED_CROSSFADE, -1.0);
            continue;
        }
        let entry = create_entry(
            device,
            queue,
            layout,
            DashSpec {
                from_pattern: &[],
                to_pattern: &[],
                round: false,
                floor_width: -1.0,
            },
            (&line_image, scale, SETTLED_CROSSFADE),
        );
        if let Some(old) = images.insert(key, entry) {
            queue.cancel_staged_buffer(&old.uniform);
        }
    }
    images.retain(|key, old| {
        let keep = keys.contains(key);
        if !keep {
            queue.cancel_staged_buffer(&old.uniform);
        }
        keep
    });
}
