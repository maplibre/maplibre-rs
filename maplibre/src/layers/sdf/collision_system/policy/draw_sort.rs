//! Labels that may overlap are drawn in the order GL JS sorts them for the current bearing.
//!
//! Tessellation orders a layer's quad buffer by unrotated height. When the bearing changes,
//! [`DrawSort`] records coalesced quad instance runs in [`SymbolDrawRuns`] so overlapping labels
//! draw from top to bottom on the rotated screen without rewriting GPU buffers.

use std::ops::Range;

use rustc_hash::FxHashMap as HashMap;

use crate::{
    coords::WorldTileCoords,
    render::eventually::{Eventually, Eventually::Initialized},
    sdf::{
        tessellation::{drawn_order, sorts_by_height},
        SymbolBufferPool, SymbolLayerData,
    },
    style::layer::SymbolPaint,
};

/// Discrete angular steps around `2π` (`96` steps = `3.75°` per bucket, hitting `0°`, `45°`,
/// `90°`, `180°`, and `270°` exactly while suppressing sub-degree orbit re-sorts).
const BEARING_BUCKETS: u16 = 96;

type DrawRunsKey = (WorldTileCoords, crate::style::StyleLayerId);
type DrawRunsEntry = (u64, Vec<Range<u32>>);
type PendingDrawRunUpdate = (DrawRunsKey, u64, Option<Vec<Range<u32>>>);

/// Coalesced per-bucket quad draw runs for bearing-sorted overlapping symbol layers.
#[derive(Default)]
pub(crate) struct SymbolDrawRuns {
    runs: HashMap<DrawRunsKey, DrawRunsEntry>,
}

impl SymbolDrawRuns {
    /// Returns custom quad draw runs when `entry` was bearing-sorted to a non-canonical order.
    #[inline]
    pub(crate) fn get(
        &self,
        coords: WorldTileCoords,
        layer_id: crate::style::StyleLayerId,
        allocation_id: u64,
    ) -> Option<&[Range<u32>]> {
        self.runs
            .get(&(coords, layer_id))
            .filter(|(alloc, _)| *alloc == allocation_id)
            .map(|(_, runs)| runs.as_slice())
    }
}

fn bearing_bucket(bearing: f64) -> u16 {
    if !bearing.is_finite() {
        return 0;
    }
    let normalized = bearing.rem_euclid(std::f64::consts::TAU);
    ((normalized / std::f64::consts::TAU) * f64::from(BEARING_BUCKETS)).round() as u16
        % BEARING_BUCKETS
}

fn bucket_angle_rad(bucket: u16) -> f64 {
    (f64::from(bucket) / f64::from(BEARING_BUCKETS)) * std::f64::consts::TAU
}

/// The quantized bearing bucket each layer's quad runs were last sorted for, by tile and allocation.
#[derive(Default)]
pub(in crate::layers::sdf::collision_system) struct DrawSort {
    sorted: HashMap<DrawRunsKey, (u64, u16)>,
    pending_updates: Vec<PendingDrawRunUpdate>,
    pruned_coords: bool,
}

impl DrawSort {
    pub(in crate::layers::sdf::collision_system) fn might_need_sort(&self, bearing: f64) -> bool {
        !self.sorted.is_empty() || bearing_bucket(bearing) != 0
    }

    /// Returns `true` when any height-sorted symbol bucket in `layers` has not yet been ordered
    /// for `bearing`'s discrete angular bucket.
    pub(in crate::layers::sdf::collision_system) fn needs_bearing_sort(
        &self,
        world: &crate::tcs::world::World,
        (bearing, zoom): (f64, f64),
        layers: &[(u32, &SymbolLayerData, &SymbolPaint)],
    ) -> bool {
        let bucket = bearing_bucket(bearing);
        if self.sorted.is_empty() && bucket == 0 {
            return false;
        }
        let Some(Initialized(pool)) = world.resources.get::<Eventually<SymbolBufferPool>>() else {
            return false;
        };
        for (_, layer, paint) in layers {
            if !sorts_by_height(paint, zoom) {
                continue;
            }
            let layer_id = crate::style::StyleLayerId::intern(&layer.style_layer_id);
            let Some(entry) = pool.as_ref().get_layers(layer.coords).and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.style_layer_id == layer_id)
            }) else {
                continue;
            };
            let sorted_for = self
                .sorted
                .get(&(layer.coords, layer_id))
                .filter(|(allocation, _)| *allocation == entry.allocation_id())
                .map_or(0_u16, |(_, b)| *b);
            if sorted_for != bucket {
                return true;
            }
        }
        false
    }

    /// Computes rotated quad draw runs for `layers` whose bearing bucket changed.
    /// Call [`Self::flush_runs`] once immutable borrows of `world` end to publish them.
    pub(in crate::layers::sdf::collision_system) fn follow_bearing(
        &mut self,
        world: &crate::tcs::world::World,
        (bearing, zoom): (f64, f64),
        layers: &[(u32, &SymbolLayerData, &SymbolPaint)],
        budget: Option<(std::time::Duration, usize)>,
    ) -> bool {
        let Some(Initialized(pool)) = world.resources.get::<Eventually<SymbolBufferPool>>() else {
            return false;
        };
        let bucket = bearing_bucket(bearing);
        let sort_bearing = bucket_angle_rad(bucket);
        let started = instant::Instant::now();
        let mut sorted_this_call = 0_usize;
        let before = self.sorted.len();
        self.sorted
            .retain(|(coords, _), _| pool.as_ref().get_layers(*coords).is_some());
        if self.sorted.len() != before {
            self.pruned_coords = true;
        }
        for (_, layer, paint) in layers {
            if !sorts_by_height(paint, zoom) {
                continue;
            }
            let layer_id = crate::style::StyleLayerId::intern(&layer.style_layer_id);
            let Some(entry) = pool.as_ref().get_layers(layer.coords).and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.style_layer_id == layer_id)
            }) else {
                continue;
            };
            let key = (layer.coords, layer_id);
            let sorted_for = self
                .sorted
                .get(&key)
                .filter(|(allocation, _)| *allocation == entry.allocation_id())
                .map_or(0_u16, |(_, b)| *b);
            if sorted_for != bucket {
                if let Some((max_time, max_buckets)) = budget {
                    if sorted_this_call > 0
                        && (sorted_this_call >= max_buckets || started.elapsed() >= max_time)
                    {
                        return true;
                    }
                }
                let runs = quad_runs_in_order(layer, sort_bearing);
                self.pending_updates
                    .push((key, entry.allocation_id(), runs));
                sorted_this_call += 1;
            }
            self.sorted.insert(key, (entry.allocation_id(), bucket));
        }
        false
    }

    /// Publishes staged bearing-sorted quad runs into `world.resources`.
    pub(in crate::layers::sdf::collision_system) fn flush_runs(
        &mut self,
        world: &mut crate::tcs::world::World,
    ) {
        if self.pending_updates.is_empty() && !self.pruned_coords {
            return;
        }
        let draw_runs = world.resources.get_or_init_mut::<SymbolDrawRuns>();
        if self.pruned_coords {
            draw_runs
                .runs
                .retain(|key, _| self.sorted.contains_key(key));
            self.pruned_coords = false;
        }
        for (key, alloc_id, runs) in self.pending_updates.drain(..) {
            if let Some(runs) = runs {
                draw_runs.runs.insert(key, (alloc_id, runs));
            } else {
                draw_runs.runs.remove(&key);
            }
        }
    }
}

/// Coalesced quad instance ranges in rotated draw order, or `None` when canonical (`0..total_quads`).
fn quad_runs_in_order(layer: &SymbolLayerData, bearing: f64) -> Option<Vec<Range<u32>>> {
    let total = layer.buffer.symbol_index_count();
    let covered: usize = layer
        .features
        .iter()
        .map(|feature| feature.indices.len())
        .sum();
    if covered != total || total == 0 || !total.is_multiple_of(6) {
        return None;
    }
    let total_quads = u32::try_from(total / 6).ok()?;
    let mut runs: Vec<Range<u32>> = Vec::new();
    for index in drawn_order(&layer.features, bearing) {
        let feature = layer.features.get(index)?;
        if !feature.indices.len().is_multiple_of(6) {
            return None;
        }
        for q_idx in feature.indices.clone().step_by(6) {
            let v = layer.buffer.symbol_quad_first_vertex(q_idx)?;
            let quad = v / 4;
            if let Some(last) = runs.last_mut()
                && last.end == quad
            {
                last.end = quad + 1;
            } else {
                runs.push(quad..quad + 1);
            }
        }
    }
    if runs.len() == 1 && runs.first() == Some(&(0..total_quads)) {
        None
    } else {
        Some(runs)
    }
}

#[cfg(test)]
mod tests;
