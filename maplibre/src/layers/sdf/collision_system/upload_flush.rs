//! Flushes queued per-bucket symbol metadata diffs to the GPU pool.

use std::collections::VecDeque;

pub(in crate::layers::sdf::collision_system) mod signatures;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{temporal, upload_diff};
use crate::{
    coords::WorldTileCoords,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        render_phase::{RenderPhase, TranslucentItem},
        shaders::SDFShaderFeatureMetadata,
        upload_queue::UploadQueue,
        Renderer,
    },
    sdf::{
        covering::{held, PlacedSymbolTiles, SymbolCovering},
        depth::SymbolDepth,
        SymbolBufferPool,
    },
    style::StyleLayerId,
    tcs::world::World,
};

pub(super) fn sync_and_prune(
    world: &mut World,
    renderer: &Renderer,
    history: &temporal::PlacementHistory,
    depth_occlusion: &mut DepthOcclusionState,
    uploaded: &FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
    pitch: f64,
) -> bool {
    let depth_fading = sync_symbol_depth_fade(world, renderer, history, depth_occlusion, pitch);
    sync_active_symbol_layers(world, uploaded);
    prune_inactive_symbol_draws(world, history, uploaded);
    depth_fading
}

fn sync_symbol_depth_fade(
    world: &mut World,
    renderer: &Renderer,
    history: &temporal::PlacementHistory,
    depth_occlusion: &mut DepthOcclusionState,
    pitch: f64,
) -> bool {
    let time_ms = history.effective_shader_time_ms();
    let duration_ms = history.fade_duration_ms();
    let has_occluders =
        signatures::has_symbol_depth_occluders(world, &renderer.render_graph, pitch);
    let (bypass, depth_fading) =
        depth_occlusion.advance(has_occluders, history.clock_ms(), duration_ms);
    let effective_bypass = if duration_ms <= 0.0 {
        bypass
    } else {
        world
            .resources
            .get::<crate::style::paint_transitions::PaintTransitionState>()
            .and_then(
                crate::style::paint_transitions::PaintTransitionState::extrusion_opacity_progress,
            )
            .map_or(bypass, |progress| {
                bypass.max((1.0 - progress).clamp(0.0, 1.0))
            })
    };
    if let Some(Initialized(depth)) = world.resources.get_mut::<Eventually<SymbolDepth>>() {
        depth.write_fade_time(
            &renderer.device,
            &renderer.queue,
            time_ms,
            duration_ms,
            effective_bypass,
        );
    }
    depth_fading
}

fn sync_active_symbol_layers(
    world: &mut World,
    uploaded: &FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
) {
    if uploaded.is_empty() && !world.resources.exists::<PlacedSymbolTiles>() {
        return;
    }
    if !world.resources.exists::<PlacedSymbolTiles>() {
        world.resources.insert(PlacedSymbolTiles::default());
    }
    let Some((synced, Initialized(pool))) = world
        .resources
        .query_mut::<(&mut PlacedSymbolTiles, &Eventually<SymbolBufferPool>)>()
    else {
        return;
    };
    synced.sync_from_uploaded(pool, uploaded, |cached| cached.allocation_id);
}

fn collect_held_draw_policy(
    world: &World,
    uploaded: &FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
) -> (FxHashSet<WorldTileCoords>, Vec<WorldTileCoords>) {
    let Some(covering) = world.resources.get::<SymbolCovering>() else {
        return (FxHashSet::default(), Vec::new());
    };
    if covering.held_tiles.is_empty() {
        return (FxHashSet::default(), Vec::new());
    }
    let Some(Initialized(pool)) = world.resources.get::<Eventually<SymbolBufferPool>>() else {
        return (FxHashSet::default(), Vec::new());
    };
    let pool_index = pool.as_ref();
    let visible_layers = covering.visible_layer_ids();
    let unplaced_primaries: Vec<WorldTileCoords> = covering
        .tiles
        .iter()
        .copied()
        .filter(|&coords| {
            pool_index.get_layers(coords).is_some_and(|entries| {
                entries.iter().any(|entry| {
                    visible_layers.contains(&entry.style_layer_id)
                        && uploaded
                            .get(&(coords, entry.style_layer_id))
                            .is_none_or(|c| c.allocation_id != entry.allocation_id())
                })
            })
        })
        .collect();
    let held_set = covering.held_tiles.iter().copied().collect();
    (held_set, unplaced_primaries)
}

pub(super) fn prune_inactive_symbol_draws(
    world: &mut World,
    history: &temporal::PlacementHistory,
    uploaded: &FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
) {
    let has_symbol_items = world
        .resources
        .get::<RenderPhase<TranslucentItem>>()
        .is_some_and(|phase| {
            phase
                .into_iter()
                .any(|item| item.style_layer != StyleLayerId::ATMOSPHERE && item.index != u32::MAX)
        });
    if !has_symbol_items {
        return;
    }
    let (held_set, unplaced_primaries) = collect_held_draw_policy(world, uploaded);
    let now_ms = history.effective_shader_time_ms();
    let fade_duration_ms = history.fade_duration_ms();
    let Some((phase, Initialized(pool))) = world.resources.query_mut::<(
        &mut RenderPhase<TranslucentItem>,
        &Eventually<SymbolBufferPool>,
    )>() else {
        return;
    };
    phase.retain(|item| {
        if item.style_layer == StyleLayerId::ATMOSPHERE || item.index == u32::MAX {
            return true;
        }
        if held_set.contains(&item.tile.coords)
            && !unplaced_primaries
                .iter()
                .any(|&target| held::tiles_overlap(item.tile.coords, target))
        {
            return false;
        }
        let Some(entry) =
            pool.as_ref()
                .resolve_entry(item.tile.coords, item.style_layer, item.entry_slot)
        else {
            return false;
        };
        uploaded
            .get(&(item.tile.coords, item.style_layer))
            .is_some_and(|cached| {
                cached.allocation_id == entry.allocation_id()
                    && cached.is_active_at(now_ms, fade_duration_ms)
            })
    });
}

pub(super) struct PendingMetadataUpload {
    pub(super) layer_id: StyleLayerId,
    pub(super) coords: WorldTileCoords,
    pub(super) allocation_id: u64,
    pub(super) metadata: Vec<SDFShaderFeatureMetadata>,
}

pub(super) fn resolve_allocation_id(
    world: &World,
    coords: WorldTileCoords,
    layer_id: StyleLayerId,
) -> Option<u64> {
    let Initialized(pool) = world.resources.get::<Eventually<SymbolBufferPool>>()? else {
        return None;
    };
    pool.as_ref()
        .get_layers(coords)?
        .iter()
        .find(|entry| entry.style_layer_id == layer_id)
        .map(|entry| entry.allocation_id())
}

pub(super) fn flush_reanchored_uploads(
    pool: &SymbolBufferPool,
    pending_uploads: &mut VecDeque<PendingMetadataUpload>,
    epoch_start_ms: f32,
    history: &mut super::temporal::PlacementHistory,
    queue: &UploadQueue,
    uploaded: &mut FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
    scratch: &mut upload_diff::MetadataScratchPool,
) -> bool {
    let commit_ms = history.reanchor_epoch_ramps_to_commit(epoch_start_ms);
    reanchor_pending_uploads(
        pending_uploads,
        epoch_start_ms,
        commit_ms,
        history.fade_duration_ms(),
    );
    flush_pending_uploads(pool, pending_uploads, queue, uploaded, scratch)
}

pub(super) fn reanchor_pending_uploads(
    pending_uploads: &mut VecDeque<PendingMetadataUpload>,
    epoch_start_ms: f32,
    commit_ms: f32,
    fade_duration_ms: f32,
) {
    if fade_duration_ms <= 0.0 || commit_ms <= epoch_start_ms {
        return;
    }
    let threshold = (epoch_start_ms * 0.25).floor() * 4.0;
    for upload in pending_uploads.iter_mut() {
        for quad in upload.metadata.iter_mut() {
            if quad.is_fading_ramp() && quad.start_time_ms() >= threshold {
                quad.set_start_time_ms(commit_ms);
            }
        }
    }
}

pub(super) fn flush_pending_uploads(
    pool: &SymbolBufferPool,
    pending_uploads: &mut VecDeque<PendingMetadataUpload>,
    queue: &UploadQueue,
    uploaded: &mut FxHashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
    scratch: &mut upload_diff::MetadataScratchPool,
) -> bool {
    let mut any_stale_skipped = false;
    while let Some(upload) = pending_uploads.pop_front() {
        let Some(entry) = pool.as_ref().get_layers(upload.coords).and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.style_layer_id == upload.layer_id)
        }) else {
            scratch.recycle(upload.metadata);
            continue;
        };
        if entry.allocation_id() != upload.allocation_id {
            scratch.recycle(upload.metadata);
            any_stale_skipped = true;
            continue;
        }
        let key = (upload.coords, upload.layer_id);
        let prev = uploaded.remove(&key);
        let next_cached = upload_diff::diff_and_upload_bucket_with_scratch(
            pool,
            queue,
            entry,
            prev.as_ref(),
            upload.metadata,
            scratch,
        );
        if let Some(prev) = prev {
            scratch.recycle(prev.quads);
        }
        uploaded.insert(key, next_cached);
    }
    any_stale_skipped
}

/// Tracks continuous `[0.0, 1.0]` transitions of symbol depth-occlusion bypass when 3D occluders appear or disappear.
pub(super) struct DepthOcclusionState {
    initialized: bool,
    start_bypass: f32,
    target_bypass: f32,
    start_ms: f32,
    duration_ms: f32,
}

impl Default for DepthOcclusionState {
    fn default() -> Self {
        Self {
            initialized: false,
            start_bypass: 1.0,
            target_bypass: 1.0,
            start_ms: 0.0,
            duration_ms: 0.0,
        }
    }
}

impl DepthOcclusionState {
    #[inline]
    fn sample(&self, clock_ms: f32) -> f32 {
        if self.duration_ms <= 0.0 {
            return self.target_bypass;
        }
        let t = ((clock_ms - self.start_ms) / self.duration_ms).clamp(0.0, 1.0);
        self.start_bypass + (self.target_bypass - self.start_bypass) * t
    }

    /// Resets the stored timestamp when [`super::temporal::PlacementHistory::rebase_clock_if_idle`] rebases to `0.0`.
    pub(super) fn rebase_clock(&mut self) {
        self.start_ms = 0.0;
        if self.duration_ms > 0.0 {
            self.start_bypass = self.target_bypass;
            self.duration_ms = 0.0;
        }
    }

    pub(super) fn advance(
        &mut self,
        has_occluders: bool,
        clock_ms: f32,
        fade_duration_ms: f32,
    ) -> (f32, bool) {
        let desired = if has_occluders { 0.0_f32 } else { 1.0_f32 };
        if !self.initialized || fade_duration_ms <= 0.0 {
            self.initialized = true;
            self.start_bypass = desired;
            self.target_bypass = desired;
            self.start_ms = clock_ms;
            self.duration_ms = 0.0;
            return (desired, false);
        }
        let current = self.sample(clock_ms);
        if (desired - self.target_bypass).abs() > 1e-4 {
            self.start_bypass = current;
            self.target_bypass = desired;
            self.start_ms = clock_ms;
            self.duration_ms = fade_duration_ms;
        }
        let elapsed = (clock_ms - self.start_ms).max(0.0);
        let active = self.duration_ms > 0.0
            && elapsed < self.duration_ms
            && (self.target_bypass - self.start_bypass).abs() > 1e-4;
        if !active {
            self.start_bypass = self.target_bypass;
            self.duration_ms = 0.0;
            return (self.target_bypass, false);
        }
        (self.sample(clock_ms), true)
    }
}

#[cfg(all(test, feature = "headless", feature = "thread-safe-futures"))]
mod tests;
