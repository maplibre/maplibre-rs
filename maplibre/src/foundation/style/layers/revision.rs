//! Monotonic style revision tracking and cached worker snapshots.
//!
//! Each newly created or deserialized [`Style`] receives a distinct revision number from a
//! process-wide counter, and every style or source mutation bumps that revision while clearing
//! cached worker snapshots. Request systems and worker IPC reuse the cached `Arc<Style>` across
//! frames in O(1) without deep-cloning or re-serializing the full style document per frame.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

use rustc_hash::FxHashMap;

use crate::{style::Style, util::sync::lock_unpoisoned};

mod presence;

static NEXT_STYLE_REVISION: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(crate) fn next_style_revision() -> u64 {
    NEXT_STYLE_REVISION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug)]
struct WorkerSnapshots<S> {
    full: Option<Arc<S>>,
    filtered: Option<((bool, bool), Arc<S>)>,
    vector_layer_ids: Option<Arc<[String]>>,
    layer_index_by_id: Option<Arc<FxHashMap<String, usize>>>,
    symbol_leaders: Option<Arc<FxHashMap<String, String>>>,
    derived: Option<DerivedStyleFacts>,
    covering_bounds: Option<(u8, f64)>,
    has_symbol_layers: Option<bool>,
    #[cfg(feature = "raster")]
    has_raster_layer: Option<bool>,
    has_any_raster_type: Option<bool>,
    has_visible_raster_type: Option<bool>,
    #[cfg(feature = "raster")]
    has_raster_or_media_sources: Option<bool>,
    has_heatmap_layer: Option<bool>,
    #[cfg(feature = "raster")]
    has_dem_layer: Option<bool>,
    #[cfg(feature = "raster")]
    has_media_source: Option<bool>,
    has_vector_source_layers: Option<bool>,
    symbol_layer_indices: Option<Arc<[usize]>>,
    vector_tile_summary: Option<TileKindSummary>,
    raster_tile_summary: Option<TileKindSummary>,
    raster_source_layers: Option<RasterSourceLayerIndex>,
}

impl<S> Default for WorkerSnapshots<S> {
    fn default() -> Self {
        Self {
            full: None,
            filtered: None,
            vector_layer_ids: None,
            layer_index_by_id: None,
            symbol_leaders: None,
            derived: None,
            covering_bounds: None,
            has_symbol_layers: None,
            #[cfg(feature = "raster")]
            has_raster_layer: None,
            has_any_raster_type: None,
            has_visible_raster_type: None,
            #[cfg(feature = "raster")]
            has_raster_or_media_sources: None,
            has_heatmap_layer: None,
            #[cfg(feature = "raster")]
            has_dem_layer: None,
            #[cfg(feature = "raster")]
            has_media_source: None,
            has_vector_source_layers: None,
            symbol_layer_indices: None,
            vector_tile_summary: None,
            raster_tile_summary: None,
            raster_source_layers: None,
        }
    }
}

/// Cached `(source_name, layer_indices)` pairs grouping non-hidden raster-like layers per style revision.
pub(crate) type RasterSourceLayerIndex = Arc<[(Option<String>, Arc<[usize]>)]>;

/// Cached geographic bounding box `(west, south, east, north)` for source bounds checks.
pub(crate) type SourceBounds = (f64, f64, f64, f64);

/// Cached per-[`TileKind`](crate::io::tile_sources::TileKind) zoom bounds and combined geographic bounds.
#[derive(Clone, Debug)]
pub(crate) struct TileKindSummary {
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    pub bounds: Option<Arc<[SourceBounds]>>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DerivedStyleFacts {
    pub depends_on_overscaling: bool,
    pub elevated_headroom_meters: f64,
    pub has_visible_symbol_layer: bool,
}

/// Monotonic revision and lazy worker-snapshot cache owned by [`Style`].
#[derive(Debug)]
pub struct StyleRevisionState<S> {
    revision: u64,
    drape_revision: u64,
    snapshots: Mutex<WorkerSnapshots<S>>,
}

impl<S> Default for StyleRevisionState<S> {
    fn default() -> Self {
        let rev = next_style_revision();
        Self {
            revision: rev,
            drape_revision: rev,
            snapshots: Mutex::new(WorkerSnapshots::default()),
        }
    }
}

impl<S> Clone for StyleRevisionState<S> {
    fn clone(&self) -> Self {
        // A pure clone of an unchanged style preserves its revision identity while starting with
        // an empty snapshot slot so `Arc<S>` snapshots never retain reference cycles.
        Self {
            revision: self.revision,
            drape_revision: self.drape_revision,
            snapshots: Mutex::new(WorkerSnapshots::default()),
        }
    }
}

impl<S> StyleRevisionState<S> {
    #[inline]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    #[inline]
    pub(crate) fn drape_revision(&self) -> u64 {
        self.drape_revision
    }

    fn clear_snapshots(&mut self) {
        if let Ok(guard) = self.snapshots.get_mut() {
            *guard = WorkerSnapshots::default();
        } else {
            *lock_unpoisoned(&self.snapshots) = WorkerSnapshots::default();
        }
    }

    pub(crate) fn bump(&mut self) {
        let rev = next_style_revision();
        self.revision = rev;
        self.drape_revision = rev;
        self.clear_snapshots();
    }

    #[cfg(feature = "geojson")]
    pub(crate) fn bump_non_drape(&mut self) {
        self.revision = next_style_revision();
        self.clear_snapshots();
    }
}

impl Style {
    /// Monotonic revision of this style document, bumped whenever layers, sources, images,
    /// transitions, feature-state, or global-state mutate.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.revision_state.revision()
    }

    /// Monotonic revision of terrain-drapeable inputs (all style edits except updates to
    /// GeoJSON sources referenced solely by non-drapeable layers such as symbols).
    #[inline]
    pub fn drape_revision(&self) -> u64 {
        self.revision_state.drape_revision()
    }

    /// Invalidates cached worker snapshots and advances [`Self::revision`] (and
    /// [`Self::drape_revision`]) after an in-place edit.
    #[inline]
    pub fn bump_revision(&mut self) {
        self.revision_state.bump();
    }

    /// Invalidates cached worker snapshots and advances [`Self::revision`] while preserving
    /// [`Self::drape_revision`] when a mutation affects only non-drapeable layers.
    #[cfg(feature = "geojson")]
    #[inline]
    pub(crate) fn bump_non_drape_revision(&mut self) {
        self.revision_state.bump_non_drape();
    }

    /// Returns a shared `Arc<Style>` snapshot for background tile workers, constructing it at most
    /// once per style revision.
    pub(crate) fn worker_snapshot(&self) -> Arc<Style> {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(snapshot) = &guard.full {
            return snapshot.clone();
        }
        let snapshot = Arc::new(self.clone());
        guard.full = Some(snapshot.clone());
        snapshot
    }

    /// Returns a shared `Arc<Style>` snapshot filtered for `(vectors_disabled, symbols_disabled)`.
    pub(crate) fn filtered_worker_snapshot(
        &self,
        vectors_disabled: bool,
        symbols_disabled: bool,
    ) -> Arc<Style> {
        if !vectors_disabled && !symbols_disabled {
            return self.worker_snapshot();
        }
        let key = (vectors_disabled, symbols_disabled);
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some((cached_key, snapshot)) = &guard.filtered {
            if *cached_key == key {
                return snapshot.clone();
            }
        }
        let mut worker_style = self.clone();
        if symbols_disabled {
            worker_style.layers.retain(|layer| layer.type_ != "symbol");
        }
        if vectors_disabled {
            worker_style.layers.retain(|layer| layer.type_ == "symbol");
        }
        worker_style.bump_revision();
        let snapshot = Arc::new(worker_style);
        guard.filtered = Some((key, snapshot.clone()));
        snapshot
    }

    /// Cached ordered list of non-symbol vector layer IDs for the current style revision.
    pub(crate) fn cached_vector_layer_ids(&self) -> Arc<[String]> {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(ids) = &guard.vector_layer_ids {
            return ids.clone();
        }
        let ids: Arc<[String]> = self
            .layers
            .iter()
            .filter(|layer| {
                layer.type_ != "symbol" && crate::style::layer::from_vector_tiles(layer)
            })
            .map(|layer| layer.id.clone())
            .collect::<Vec<_>>()
            .into();
        guard.vector_layer_ids = Some(ids.clone());
        ids
    }

    /// Cached style-wide projection/overscaling facts recomputed only when [`Self::revision`] changes.
    pub(crate) fn cached_derived_facts(
        &self,
        compute: impl FnOnce(&Style) -> DerivedStyleFacts,
    ) -> DerivedStyleFacts {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(facts) = guard.derived {
            return facts;
        }
        let facts = compute(self);
        guard.derived = Some(facts);
        facts
    }

    /// Cached `id -> layer_index` map for [`Self::layers`], rebuilt only when [`Self::revision`]
    /// changes.
    pub(crate) fn cached_layer_index_by_id(&self) -> Arc<FxHashMap<String, usize>> {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(map) = &guard.layer_index_by_id {
            return map.clone();
        }
        let map: FxHashMap<String, usize> = self
            .layers
            .iter()
            .enumerate()
            .map(|(index, layer)| (layer.id.clone(), index))
            .collect();
        let cached = Arc::new(map);
        guard.layer_index_by_id = Some(cached.clone());
        cached
    }

    /// Cached symbol placement-group `member -> leader` map for the current style revision.
    pub(crate) fn cached_symbol_leaders(
        &self,
        compute: impl FnOnce(&Style) -> FxHashMap<String, String>,
    ) -> Arc<FxHashMap<String, String>> {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(leaders) = &guard.symbol_leaders {
            return leaders.clone();
        }
        let cached = Arc::new(compute(self));
        guard.symbol_leaders = Some(cached.clone());
        cached
    }

    /// Cached `(view_max_zoom, elevated_headroom_meters)` bounds recomputed at most once per revision.
    pub(crate) fn cached_covering_bounds(
        &self,
        compute: impl FnOnce(&Style) -> (u8, f64),
    ) -> (u8, f64) {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(bounds) = guard.covering_bounds {
            return bounds;
        }
        let bounds = compute(self);
        guard.covering_bounds = Some(bounds);
        bounds
    }

    /// Cached zoom range and source bounds summary for vector or raster-like layers.
    pub(crate) fn cached_tile_kind_summary(
        &self,
        is_raster: bool,
        compute: impl FnOnce(&Self) -> TileKindSummary,
    ) -> TileKindSummary {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        let slot = if is_raster {
            &guard.raster_tile_summary
        } else {
            &guard.vector_tile_summary
        };
        if let Some(summary) = slot {
            return summary.clone();
        }
        let summary = compute(self);
        if is_raster {
            guard.raster_tile_summary = Some(summary.clone());
        } else {
            guard.vector_tile_summary = Some(summary.clone());
        }
        summary
    }

    /// Cached non-hidden raster-like layer indices grouped by resolved source name.
    pub(crate) fn cached_raster_source_layers(
        &self,
        compute: impl FnOnce(&Self) -> Vec<(Option<String>, Vec<usize>)>,
    ) -> RasterSourceLayerIndex {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(groups) = &guard.raster_source_layers {
            return groups.clone();
        }
        let groups: RasterSourceLayerIndex = compute(self)
            .into_iter()
            .map(|(name, indices)| (name, Arc::from(indices)))
            .collect::<Vec<_>>()
            .into();
        guard.raster_source_layers = Some(groups.clone());
        groups
    }
}
