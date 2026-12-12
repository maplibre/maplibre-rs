//! Steady-state [`wgpu::RenderBundle`] cache for invariant main-pass vector draw runs.
//!
//! During pan/zoom/tilt frames where visible tile topology, buffer-pool allocations, pipelines,
//! bind groups, and layer items remain unchanged (only uniform buffers are updated in-place via
//! `queue.write_buffer`), replaying a cached [`wgpu::RenderBundle`] skips redundant CPU and WebGPU
//! command encoding while keeping [`PassStats`] draw-call telemetry exact.

#![deny(missing_docs)]

use std::{
    hash::{Hash, Hasher},
    sync::atomic::{AtomicU64, Ordering},
};

mod recorder;
pub(crate) use recorder::{BundleFinish, BundleRecorder};
use rustc_hash::FxHasher;

use crate::{
    coords::WorldTileCoords,
    render::{
        pass_refs::HandleId,
        render_phase::{LayerDrawKind, LayerItem, MaskGroup, ProjectionBinding},
        tile_view_pattern::ShapeDrawData,
        tracked_pass::PassStats,
    },
    style::StyleLayerId,
    tcs::world::World,
};

static NEXT_BUNDLE_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Returns a strictly monotonic non-zero generation token for render-bundle invalidation.
///
/// Starting at `1` guarantees newly constructed GPU resource tables never collide with `0`
/// (absent resource) or previously replaced instances.
#[inline]
pub fn next_render_bundle_generation() -> u64 {
    NEXT_BUNDLE_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Callback registered by layer plugins to sample live GPU resource generations at main-pass time.
#[derive(Clone, Copy)]
pub struct RenderBundleGenerationHook(pub fn(&World) -> RenderBundleGenerations);

/// Whether the active GPU backend supports [`wgpu::RenderBundleEncoder`] caching.
///
/// Disabled on WebGL2 (`wgpu::Backend::Gl`) and enabled on WebGPU and native backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderBundleSupport(pub bool);

/// Monotonic generations of external GPU bind groups and pipelines that invalidate cached
/// [`RenderBundleCache`] entries when mutated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RenderBundleGenerations {
    /// Bumped when vector pipelines are created or replaced.
    pub vector_pipelines: u64,
    /// Bumped when line-dash bind groups are created, replaced, or removed.
    pub line_dashes: u64,
    /// Bumped when fill/extrusion pattern bind groups or pipelines change.
    pub patterns: u64,
    /// Bumped when extrusion elevation bind groups change.
    pub extrusion_elevation: u64,
}

/// Target attachment format and sample count encoded into a [`wgpu::RenderBundle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderBundleTargetFormat {
    /// Main-pass color attachment format.
    pub color_format: wgpu::TextureFormat,
    /// Main-pass depth-stencil attachment format.
    pub depth_stencil_format: wgpu::TextureFormat,
    /// Multisample count (`1` when single-sampled).
    pub sample_count: u32,
}

/// Frame-wide invariants shared by all cached render bundles in the main pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderBundleFrameBaseKey {
    /// Attachment formats and sample count.
    pub target: RenderBundleTargetFormat,
    /// Whether `base_vertex` indexed draws are enabled.
    pub base_vertex: bool,
    /// Whether globe projection is active for the view.
    pub is_globe_active: bool,
    /// Identity of the view projection bind group.
    pub(in crate::engine::render) projection_view_bg: HandleId,
    /// Identity of the flat projection bind group.
    pub(in crate::engine::render) projection_flat_bg: HandleId,
    /// Tile-view-pattern topology generation.
    pub tvp_topology_gen: u64,
    /// Identity of the tile-view-pattern instance vertex buffer.
    pub(in crate::engine::render) tvp_buffer: HandleId,
    /// Vector buffer-pool structural revision.
    pub pool_revision: u64,
    /// Vector buffer-pool eviction generation.
    pub pool_eviction_gen: u64,
    /// Vector buffer-pool layer opacity-classification generation.
    pub pool_opacity_gen: u64,
    /// Vector buffer-pool per-layer pattern/sort draw-runs generation.
    pub pool_runs_gen: u64,
    /// External pipeline and bind-group generations.
    pub generations: RenderBundleGenerations,
}

/// Exact draw-relevant identity of a single [`LayerItem`] within a cached bundle run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerRunItemKey {
    index: u32,
    style_layer: StyleLayerId,
    entry_slot: u16,
    coords: WorldTileCoords,
    draw_kind: u8,
    mask_group: u8,
    projection: u8,
    generate_borders: bool,
    run: Option<(u32, u32, u32)>,
    source_shape: ShapeDrawData,
    draw_fn_addr: usize,
}

impl LayerRunItemKey {
    #[inline]
    fn from_item(item: &LayerItem) -> Self {
        let projection: ProjectionBinding = item.projection;
        Self {
            index: item.index,
            style_layer: item.style_layer,
            entry_slot: item.entry_slot,
            coords: item.tile.coords,
            draw_kind: item.draw_kind as u8,
            mask_group: item.mask_group as u8,
            projection: projection as u8,
            generate_borders: item.generate_borders,
            run: item.run.map(|r| (r.key.to_bits(), r.start, r.end)),
            source_shape: item.source_shape,
            draw_fn_addr: std::ptr::from_ref(item.draw_function).cast::<()>() as usize,
        }
    }
}

/// Exact key and precomputed digest for one contiguous [`LayerItem`] draw run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRunSignature {
    digest: u64,
    items: Vec<LayerRunItemKey>,
}

impl LayerRunSignature {
    /// Captures the exact draw-relevant item sequence and digest for `items`.
    pub fn from_items(items: &[LayerItem]) -> Self {
        let mut hasher = FxHasher::default();
        items.len().hash(&mut hasher);
        let mut keys = Vec::with_capacity(items.len());
        for item in items {
            let key = LayerRunItemKey::from_item(item);
            key.hash(&mut hasher);
            keys.push(key);
        }
        Self {
            digest: hasher.finish(),
            items: keys,
        }
    }

    /// Returns the precomputed 64-bit digest of this run signature.
    #[inline]
    pub fn digest(&self) -> u64 {
        self.digest
    }

    #[inline]
    fn matches_items(&self, digest: u64, items: &[LayerItem]) -> bool {
        self.digest == digest
            && self.items.len() == items.len()
            && self
                .items
                .iter()
                .zip(items.iter())
                .all(|(saved, item)| *saved == LayerRunItemKey::from_item(item))
    }
}

/// Full cache key identifying one contiguous vector draw run inside the main pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderBundleKey {
    /// Frame-wide invariants.
    pub base: RenderBundleFrameBaseKey,
    /// Exact sequence and digest of [`LayerItem`]s in this draw run.
    pub run: LayerRunSignature,
}

/// Cached outcome for a single [`RenderBundleKey`].
pub enum CachedBundleEntry {
    /// Recorded render bundle ready to replay with its pre-bundle stencil ref and stats.
    Bundle {
        /// Optional stencil reference required before replaying `bundle`.
        stencil_reference: Option<u32>,
        /// Pre-encoded GPU command bundle.
        bundle: wgpu::RenderBundle,
        /// Exact draw and state-change counts captured during recording.
        stats: PassStats,
    },
    /// Run used pass-only commands (e.g. mid-run stencil changes or raw pass access) and should
    /// draw directly without re-attempting bundle recording while the key matches.
    DirectOnly,
}

const MAX_CACHED_RUNS_PER_FRAME: usize = 8;

/// World-owned mutex wrapper around [`RenderBundleCache`] for the main render pass.
///
/// Storing the cache in [`World::resources`](crate::tcs::world::World::resources) keeps
/// [`MainPassNode`](crate::render::main_pass::MainPassNode) stateless and `Send + Sync` on
/// `wasm32`, where [`wgpu::RenderBundle`] wraps `!Send` WebGPU handles.
#[derive(Default)]
pub struct MainPassBundleCache(pub std::sync::Mutex<RenderBundleCache>);

/// Per-pass cache of steady-state [`wgpu::RenderBundle`]s invalidated on any frame-base change.
#[derive(Default)]
pub struct RenderBundleCache {
    active_base: Option<RenderBundleFrameBaseKey>,
    entries: Vec<(LayerRunSignature, CachedBundleEntry)>,
    hits: u64,
    misses: u64,
}

impl RenderBundleCache {
    /// Creates an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures the cache matches `base`, dropping all stale cached bundles on mismatch so
    /// old GPU buffer and bind-group references are released immediately.
    pub fn prepare_frame(&mut self, base: RenderBundleFrameBaseKey) {
        if self.active_base != Some(base) {
            self.entries.clear();
            self.active_base = Some(base);
        }
    }

    /// Looks up a cached entry for `(base, digest, items)` with exact signature verification,
    /// avoiding allocating a `Vec` on cache hits.
    pub fn get_for_items(
        &mut self,
        base: RenderBundleFrameBaseKey,
        digest: u64,
        items: &[LayerItem],
    ) -> Option<&CachedBundleEntry> {
        if self.active_base != Some(base) {
            self.misses = self.misses.wrapping_add(1);
            return None;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(sig, _)| sig.matches_items(digest, items))
        {
            self.hits = self.hits.wrapping_add(1);
            return self.entries.get(pos).map(|(_, entry)| entry);
        }
        self.misses = self.misses.wrapping_add(1);
        None
    }

    /// Looks up a cached entry for `key`, updating hit/miss counters.
    pub fn get(&mut self, key: &RenderBundleKey) -> Option<&CachedBundleEntry> {
        if self.active_base != Some(key.base) {
            self.misses = self.misses.wrapping_add(1);
            return None;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(sig, _)| sig.digest == key.run.digest && sig.items == key.run.items)
        {
            self.hits = self.hits.wrapping_add(1);
            return self.entries.get(pos).map(|(_, entry)| entry);
        }
        self.misses = self.misses.wrapping_add(1);
        None
    }

    /// Stores `entry` under `key`, retaining already-cached runs when the per-frame cap is reached
    /// instead of evicting the entire frame cache.
    pub fn insert(&mut self, key: RenderBundleKey, entry: CachedBundleEntry) {
        self.prepare_frame(key.base);
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|(sig, _)| sig.digest == key.run.digest && sig.items == key.run.items)
        {
            existing.1 = entry;
            return;
        }
        if self.entries.len() >= MAX_CACHED_RUNS_PER_FRAME {
            return;
        }
        self.entries.push((key.run, entry));
    }

    /// Clears all cached bundles and resets the active frame base.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.active_base = None;
    }

    /// Number of entries currently retained for the active frame base.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entries are currently retained.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Cumulative cache hits recorded by [`Self::get`].
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Cumulative cache misses recorded by [`Self::get`].
    pub fn misses(&self) -> u64 {
        self.misses
    }
}

/// Returns `true` when `item` belongs to an unmasked 2D vector fill/line draw that is safe to
/// record into a shared main-pass [`wgpu::RenderBundle`].
#[inline]
pub(crate) fn is_bundle_eligible_item(item: &LayerItem) -> bool {
    item.mask_group == MaskGroup::Unmasked
        && matches!(
            item.draw_kind,
            LayerDrawKind::VectorFill | LayerDrawKind::VectorLine
        )
}

/// Computes a deterministic digest of every draw-relevant field in a contiguous [`LayerItem`] run.
pub(crate) fn hash_layer_run(items: &[LayerItem]) -> u64 {
    let mut hasher = FxHasher::default();
    items.len().hash(&mut hasher);
    for item in items {
        LayerRunItemKey::from_item(item).hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
