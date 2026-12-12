//! Time-sliced symbol collision epochs (`<= 1.8 ms` per-frame render-worker CPU budget).
//!
//! During continuous interactive camera movement, evaluating thousands of CJK/multi-script
//! glyphs across 10–20 style layers in a single frame causes 15–40 ms tail spikes. `ActiveEpoch`
//! evaluates symbol layers and 32-feature batches incrementally across consecutive frames against
//! a consistent `(ViewState, ShaderProjectionData)` snapshot, then commits `PlacedSymbols` and
//! dirty GPU `SDFShaderFeatureMetadata` runs atomically when the final group completes.

use std::{collections::VecDeque, time::Duration};

use rustc_hash::FxHashMap as HashMap;

mod mirror;

use self::mirror::{process_mirrored_group, MirrorOutputs, PinnedOutcome};
use super::{
    layer_pass::slice::{LayerSliceProgress, SlicePlacementState, SliceStepContext},
    signatures::{build_epoch_groups, populate_obstructed_grid, EpochGroup, EpochLayer},
    temporal, upload_diff,
    upload_flush::{resolve_allocation_id, PendingMetadataUpload},
};
use crate::{
    coords::WorldTileCoords,
    render::{
        eventually::Eventually, projection::ShaderProjectionData, upload_queue::UploadQueue,
        view_state::ViewState,
    },
    sdf::{
        collision_grid::CollisionGrid, query::PlacedSymbols, SymbolBufferPool, SymbolLayerData,
        SymbolLayersDataComponent,
    },
    style::{
        layer::{LayerPaint, SymbolPaint},
        Style, StyleLayerId,
    },
    tcs::world::World,
};

const SLICE_BUDGET_SETTLED: Duration = Duration::from_micros(if cfg!(target_arch = "wasm32") {
    1000
} else {
    1800
});
const SLICE_BUDGET_MOVING: Duration = Duration::from_micros(if cfg!(target_arch = "wasm32") {
    500
} else {
    550
});

/// Outputs extracted from a finished [`ActiveEpoch`].
pub(super) struct CommittedEpoch {
    pub(super) placed: PlacedSymbols,
    pub(super) grid: CollisionGrid,
    pub(super) zoom: f64,
    pub(super) bearing: f64,
    pub(super) pitch: f64,
    pub(super) has_symbols: bool,
    pub(super) saw_background_change: bool,
}

type MirroredLayerGroup = (
    String,
    String,
    StyleLayerId,
    Option<usize>,
    Vec<WorldTileCoords>,
);

/// Multi-frame incremental symbol collision epoch.
pub(super) struct ActiveEpoch {
    pub(super) style_revision: u64,
    view_state: ViewState,
    gpu_vp: crate::render::camera::ViewProjection,
    projection: ShaderProjectionData,
    pub(super) zoom: f64,
    pub(super) bearing: f64,
    pub(super) pitch: f64,
    epoch_start_clock_ms: f32,
    pub(super) has_symbols: bool,
    saw_background_change: bool,
    boxes: CollisionGrid,
    placed: PlacedSymbols,
    groups: Vec<EpochGroup>,
    group_idx: usize,
    active_group: Option<LayerSliceProgress>,
    outcomes: HashMap<String, PinnedOutcome>,
    mirrored: VecDeque<MirroredLayerGroup>,
    pending_uploads: VecDeque<PendingMetadataUpload>,
}

/// Shared frame resources and caches used while stepping a sliced collision epoch.
pub(super) struct EpochStepContext<'a> {
    pub(super) world: &'a World,
    pub(super) style: &'a Style,
    pub(super) queue: &'a UploadQueue,
    pub(super) history: &'a mut temporal::PlacementHistory,
    pub(super) uploaded:
        &'a mut HashMap<(WorldTileCoords, StyleLayerId), upload_diff::CachedBucketMetadata>,
    pub(super) scratch: &'a mut upload_diff::MetadataScratchPool,
    pub(super) sliced: bool,
}

impl ActiveEpoch {
    pub(super) fn begin(
        world: &World,
        style: &Style,
        view_state: &ViewState,
        projection: ShaderProjectionData,
        layers: Vec<EpochLayer<'_>>,
        mut boxes: CollisionGrid,
        epoch_start_clock_ms: f32,
    ) -> Self {
        populate_obstructed_grid(
            &mut boxes,
            view_state.width(),
            view_state.height(),
            world.resources.get(),
        );
        let has_symbols = layers.iter().any(|(_, _, _, in_range)| *in_range);
        let groups = build_epoch_groups(style, layers);
        let gpu_vp = crate::sdf::covering::frame_gpu_view_projection(world, style, view_state);

        Self {
            style_revision: style.revision(),
            view_state: view_state.clone(),
            gpu_vp,
            projection,
            zoom: view_state.style_zoom().value(),
            bearing: view_state.camera().get_bearing().0,
            pitch: view_state.camera().get_pitch().0,
            epoch_start_clock_ms,
            has_symbols,
            saw_background_change: false,
            boxes,
            placed: PlacedSymbols::default(),
            groups,
            group_idx: 0,
            active_group: None,
            outcomes: HashMap::default(),
            mirrored: VecDeque::new(),
            pending_uploads: VecDeque::new(),
        }
    }

    /// Steps this epoch within `SLICE_BUDGET_MOVING` (`500 µs` on `wasm32` while panning) or
    /// `SLICE_BUDGET_SETTLED` (`1.0 ms` on `wasm32` / `1.8 ms` native) when `sliced` is `true`
    /// (or runs all groups in one pass when `sliced` is `false`), returning `true` once all
    /// groups have been placed and uploaded atomically.
    pub(super) fn step(&mut self, ctx: EpochStepContext<'_>, moving_this_frame: bool) -> bool {
        let budget = if moving_this_frame {
            SLICE_BUDGET_MOVING
        } else {
            SLICE_BUDGET_SETTLED
        };
        self.step_with_budget(ctx, budget)
    }

    pub(super) fn step_with_budget(
        &mut self,
        mut ctx: EpochStepContext<'_>,
        budget: Duration,
    ) -> bool {
        let started = instant::Instant::now();
        let mut did_work = false;

        while let Some(group) = self.groups.get_mut(self.group_idx) {
            if ctx.sliced && self.active_group.is_none() && did_work && started.elapsed() >= budget
            {
                return false;
            }
            if let Some(leader) = &group.leader_of {
                self.mirrored.push_back((
                    leader.clone(),
                    group.style_layer_id.clone(),
                    group.layer_id,
                    group.style_layer_idx,
                    std::mem::take(&mut group.coords),
                ));
                self.group_idx += 1;
                continue;
            }
            let Some(paint) = resolve_paint_by_idx(ctx.style, group.style_layer_idx) else {
                self.group_idx += 1;
                continue;
            };
            did_work |= self.ensure_active_group(ctx.world, paint, ctx.history);
            let Some(progress) = self.step_active_group(&mut ctx, paint, started, budget) else {
                return false;
            };
            if let Some(progress) = progress {
                self.commit_finished_group(ctx.world, ctx.scratch, progress);
            }
            self.group_idx += 1;
        }

        self.finish_mirrored_and_upload(ctx, started, budget, did_work)
    }

    fn ensure_active_group(
        &mut self,
        world: &World,
        paint: &SymbolPaint,
        history: &temporal::PlacementHistory,
    ) -> bool {
        if self.active_group.is_some() {
            return false;
        }
        let Some(group) = self.groups.get_mut(self.group_idx) else {
            return false;
        };
        let mut live_coords = Vec::with_capacity(group.coords.len());
        let mut pinned_allocations = Vec::with_capacity(group.coords.len());
        let mut live_refs = Vec::with_capacity(group.coords.len());
        for &coords in &group.coords {
            match (
                resolve_layer(world, coords, &group.style_layer_id),
                resolve_allocation_id(world, coords, group.layer_id),
            ) {
                (Some(layer), Some(alloc_id)) => {
                    live_coords.push(coords);
                    pinned_allocations.push(alloc_id);
                    live_refs.push(layer);
                }
                (Some(layer), None) if !layer.buffer.has_symbol_indices() => {}
                (None, None) => {}
                _ => {
                    self.saw_background_change = true;
                }
            }
        }
        let perspective_density = group.perspective_density;
        group.coords = live_coords;
        group.pinned_allocations = pinned_allocations;
        self.active_group = Some(LayerSliceProgress::start(
            world,
            (&self.view_state, self.gpu_vp, &self.projection),
            (&live_refs, group.layer_id, perspective_density),
            paint,
            history,
        ));
        true
    }

    fn step_active_group(
        &mut self,
        ctx: &mut EpochStepContext<'_>,
        paint: &SymbolPaint,
        started: instant::Instant,
        budget: Duration,
    ) -> Option<Option<LayerSliceProgress>> {
        let Some(group) = self.groups.get(self.group_idx) else {
            return Some(None);
        };
        let mut saw_stale = false;
        let resolved: Vec<Option<&SymbolLayerData>> = group
            .coords
            .iter()
            .zip(group.pinned_allocations.iter())
            .map(|(&coords, &pinned_alloc)| {
                if resolve_allocation_id(ctx.world, coords, group.layer_id) == Some(pinned_alloc) {
                    if let Some(layer) = resolve_layer(ctx.world, coords, &group.style_layer_id) {
                        return Some(layer);
                    }
                }
                saw_stale = true;
                None
            })
            .collect();
        if saw_stale {
            self.saw_background_change = true;
        }
        let Some(mut progress) = self.active_group.take() else {
            return Some(None);
        };
        let sliced = ctx.sliced;
        let finished = progress.step(
            SliceStepContext {
                world: ctx.world,
                view_state: &self.view_state,
                projection: &self.projection,
                layers: &resolved,
                style_layer_id: group.layer_id,
                paint,
                zoom_limits: group.zoom_limits,
                in_zoom_range: group.in_zoom_range,
                perspective_density: group.perspective_density,
                camera_filter: group.camera_filter.as_ref(),
                promote_id_key: group.promote_id_key.as_deref(),
            },
            SlicePlacementState {
                boxes: &mut self.boxes,
                placed: &mut self.placed,
                history: ctx.history,
                scratch: ctx.scratch,
            },
            || sliced && started.elapsed() >= budget,
        );
        if !finished {
            self.active_group = Some(progress);
            return None;
        }
        Some(Some(progress))
    }

    fn commit_finished_group(
        &mut self,
        world: &World,
        scratch: &mut upload_diff::MetadataScratchPool,
        progress: LayerSliceProgress,
    ) {
        let Some(group) = self.groups.get_mut(self.group_idx) else {
            return;
        };
        let coords = std::mem::take(&mut group.coords);
        let pinned_allocs = std::mem::take(&mut group.pinned_allocations);
        let layer_id = group.layer_id;
        if group.is_leader {
            let pinned = coords
                .iter()
                .copied()
                .zip(pinned_allocs.iter().copied())
                .collect();
            self.outcomes.insert(
                group.style_layer_id.clone(),
                (layer_id, pinned, progress.outcomes),
            );
        }
        for ((coords, pinned_alloc), metadata) in
            coords.into_iter().zip(pinned_allocs).zip(progress.metadata)
        {
            if resolve_allocation_id(world, coords, layer_id) == Some(pinned_alloc) {
                self.pending_uploads.push_back(PendingMetadataUpload {
                    layer_id,
                    coords,
                    allocation_id: pinned_alloc,
                    metadata,
                });
            } else {
                scratch.recycle(metadata);
                self.saw_background_change = true;
            }
        }
    }

    fn finish_mirrored_and_upload(
        &mut self,
        ctx: EpochStepContext<'_>,
        started: instant::Instant,
        budget: Duration,
        mut did_work: bool,
    ) -> bool {
        while !self.mirrored.is_empty() {
            if ctx.sliced && did_work && started.elapsed() >= budget {
                return false;
            }
            let Some(entry) = self.mirrored.pop_front() else {
                break;
            };
            did_work |= process_mirrored_group(
                ctx.world,
                ctx.style,
                self.zoom,
                &self.outcomes,
                entry,
                MirrorOutputs {
                    placed: &mut self.placed,
                    pending_uploads: &mut self.pending_uploads,
                    saw_background_change: &mut self.saw_background_change,
                },
            );
        }

        if let Some(Eventually::Initialized(pool)) =
            ctx.world.resources.get::<Eventually<SymbolBufferPool>>()
        {
            // Defer before flushing so GPU updates across all tiles commit atomically in one frame.
            if ctx.sliced
                && did_work
                && !self.pending_uploads.is_empty()
                && started.elapsed() >= budget
            {
                return false;
            }
            if super::upload_flush::flush_reanchored_uploads(
                pool,
                &mut self.pending_uploads,
                self.epoch_start_clock_ms,
                ctx.history,
                ctx.queue,
                ctx.uploaded,
                ctx.scratch,
            ) {
                self.saw_background_change = true;
            }
        } else {
            self.recycle_pending_uploads(ctx.scratch);
        }
        true
    }

    pub(super) fn note_triggers(&mut self, triggers: &super::controller::PlacementTriggers) {
        self.saw_background_change |= triggers.new_content || triggers.environment_changed;
    }

    pub(super) fn into_committed(self) -> CommittedEpoch {
        CommittedEpoch {
            placed: self.placed,
            grid: self.boxes,
            zoom: self.zoom,
            bearing: self.bearing,
            pitch: self.pitch,
            has_symbols: self.has_symbols,
            saw_background_change: self.saw_background_change,
        }
    }

    pub(super) fn abort(mut self, scratch: &mut upload_diff::MetadataScratchPool) -> CollisionGrid {
        if let Some(group) = self.active_group.take() {
            group.recycle(scratch);
        }
        self.recycle_pending_uploads(scratch);
        std::mem::take(&mut self.boxes)
    }

    fn recycle_pending_uploads(&mut self, scratch: &mut upload_diff::MetadataScratchPool) {
        for upload in self.pending_uploads.drain(..) {
            scratch.recycle(upload.metadata);
        }
    }

    #[cfg(all(test, feature = "headless", feature = "thread-safe-futures"))]
    pub(super) fn for_atomic_upload_test(
        style_revision: u64,
        view_state: ViewState,
        pending_uploads: Vec<PendingMetadataUpload>,
    ) -> Self {
        let gpu_vp = view_state.gpu_view_projection();
        Self {
            style_revision,
            view_state,
            gpu_vp,
            projection: bytemuck::Zeroable::zeroed(),
            zoom: 12.0,
            bearing: 0.0,
            pitch: 0.0,
            epoch_start_clock_ms: 0.0,
            has_symbols: true,
            saw_background_change: false,
            boxes: CollisionGrid::new(0.0, 0.0),
            placed: PlacedSymbols::default(),
            groups: vec![EpochGroup {
                style_layer_id: "follower".to_owned(),
                layer_id: StyleLayerId::intern("follower"),
                style_layer_idx: Some(0),
                zoom_limits: [f64::NEG_INFINITY, 24.0],
                in_zoom_range: false,
                perspective_density: false,
                camera_filter: None,
                promote_id_key: None,
                is_leader: false,
                leader_of: None,
                coords: Vec::new(),
                pinned_allocations: Vec::new(),
            }],
            group_idx: 0,
            active_group: None,
            outcomes: HashMap::default(),
            mirrored: VecDeque::new(),
            pending_uploads: pending_uploads.into_iter().collect(),
        }
    }
}

fn resolve_layer<'a>(
    world: &'a World,
    coords: WorldTileCoords,
    style_layer_id: &str,
) -> Option<&'a SymbolLayerData> {
    world
        .tiles
        .query::<&SymbolLayersDataComponent>(coords)?
        .layers
        .iter()
        .find(|layer| layer.style_layer_id == style_layer_id)
}

fn resolve_paint_by_idx(style: &Style, idx: Option<usize>) -> Option<&SymbolPaint> {
    style.layers.get(idx?).and_then(|l| match l.paint.as_ref() {
        Some(LayerPaint::Symbol(paint)) => Some(paint),
        _ => None,
    })
}
