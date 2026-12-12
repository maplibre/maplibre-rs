//! Dirty sub-range diffing and coalesced GPU uploads for per-quad `SDFShaderFeatureMetadata`.
//!
//! Newly allocated symbol buckets are zero-initialized in GPU memory (`SDFShaderFeatureMetadata::default()`).
//! Each quad owns one 32-byte `SDFShaderFeatureMetadata` record stepped per instance, so dirty runs
//! upload directly from `next[start..end]` without 4× CPU expansion.

use bytemuck::Pod;

use crate::render::{
    resource::{BufferPool, IndexEntry, Queue},
    shaders::SDFShaderFeatureMetadata,
};

/// Clean quads tolerated between two dirty runs before splitting into two `writeBuffer` calls.
/// `8 * 32 B = 256 B`, balancing fewer WebGPU IPC calls against minimal clean-byte over-upload.
const MAX_CLEAN_GAP_QUADS: usize = 8;

/// Maximum quads retained in a recycled per-bucket scratch vector.
const MAX_RECYCLE_QUADS: usize = if cfg!(target_arch = "wasm32") {
    1_024
} else {
    16_384
};

/// Maximum quads zeroed per chunk upload (`4096 * 32 B = 128 KiB` scratch cap).
const MAX_ZERO_QUADS_PER_CHUNK: usize = 4_096;

/// Reusable pool of per-bucket per-quad `SDFShaderFeatureMetadata` vectors and bounded zero-fill
/// staging slice so placement epochs do not churn heap allocations.
#[derive(Default)]
pub(in crate::layers::sdf::collision_system) struct MetadataScratchPool {
    free: Vec<Vec<SDFShaderFeatureMetadata>>,
    zeros: Vec<SDFShaderFeatureMetadata>,
}

impl MetadataScratchPool {
    /// Pops a cleared per-quad `Vec<SDFShaderFeatureMetadata>` with retained capacity when available.
    pub(in crate::layers::sdf::collision_system) fn acquire(
        &mut self,
    ) -> Vec<SDFShaderFeatureMetadata> {
        let mut buf = self.free.pop().unwrap_or_default();
        buf.clear();
        buf
    }

    /// Returns a per-quad `Vec<SDFShaderFeatureMetadata>` to the pool if capacity is bounded.
    pub(in crate::layers::sdf::collision_system) fn recycle(
        &mut self,
        mut buf: Vec<SDFShaderFeatureMetadata>,
    ) {
        if buf.capacity() > 0 && buf.capacity() <= MAX_RECYCLE_QUADS && self.free.len() < 2 {
            buf.clear();
            self.free.push(buf);
        }
    }

    /// Drops oversized transient upload staging buffers on `wasm32` after an epoch completes.
    pub(in crate::layers::sdf::collision_system) fn shrink_transient(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            if self.zeros.capacity() > 256 {
                self.zeros = Vec::new();
            }
            self.free.retain(|buf| buf.capacity() <= 512);
        }
    }

    fn zero_slice(&mut self, len: usize) -> &[SDFShaderFeatureMetadata] {
        if self.zeros.len() < len {
            self.zeros.resize(len, SDFShaderFeatureMetadata::default());
        }
        self.zeros.get(..len).unwrap_or(&self.zeros)
    }
}

/// Last GPU-resident per-quad `SDFShaderFeatureMetadata` state for one bucket.
#[derive(Clone, Debug, Default)]
pub(in crate::layers::sdf) struct CachedBucketMetadata {
    /// `IndexEntry::allocation_id()` of the backing GPU buffer slice.
    pub allocation_id: u64,
    /// Whether at least one quad in `quads` has target `opacity > 0.0`.
    pub has_target_visible: bool,
    /// Latest `start_time_ms` among quads with `start_opacity > 0.0`, or `-1.0` when none.
    pub latest_fade_start_ms: f32,
    /// One entry per quad; empty when all GPU records are default-zeroed.
    pub quads: Vec<SDFShaderFeatureMetadata>,
}

impl CachedBucketMetadata {
    fn empty(allocation_id: u64) -> Self {
        Self {
            allocation_id,
            has_target_visible: false,
            latest_fade_start_ms: -1.0,
            quads: Vec::new(),
        }
    }

    /// Whether any quad in this bucket evaluates to non-zero opacity at `now_ms`.
    pub(in crate::layers::sdf::collision_system) fn is_active_at(
        &self,
        now_ms: f32,
        fade_duration_ms: f32,
    ) -> bool {
        self.has_target_visible
            || (fade_duration_ms > 0.0
                && self.latest_fade_start_ms >= 0.0
                && now_ms < self.latest_fade_start_ms + fade_duration_ms)
    }
}

/// Diffs `next` against `prev` (treating a fresh `allocation_id` as all-zero in GPU memory) and
/// writes only coalesced dirty quad ranges to `pool`.
#[cfg(test)]
pub(in crate::layers::sdf::collision_system) fn diff_and_upload_bucket<
    Q: Queue<B>,
    B,
    V: crate::render::shaders::PoolVertex,
    I: Pod,
    TM: Pod,
>(
    pool: &BufferPool<Q, B, V, I, TM, SDFShaderFeatureMetadata>,
    queue: &Q,
    entry: &IndexEntry,
    prev: Option<&CachedBucketMetadata>,
    next: Vec<SDFShaderFeatureMetadata>,
) -> CachedBucketMetadata {
    let mut scratch = MetadataScratchPool::default();
    diff_and_upload_bucket_with_scratch(pool, queue, entry, prev, next, &mut scratch)
}

/// Diffs `next` against `prev` and recycles unused `SDFShaderFeatureMetadata` buffers into `scratch`.
pub(in crate::layers::sdf::collision_system) fn diff_and_upload_bucket_with_scratch<
    Q: Queue<B>,
    B,
    V: crate::render::shaders::PoolVertex,
    I: Pod,
    TM: Pod,
>(
    pool: &BufferPool<Q, B, V, I, TM, SDFShaderFeatureMetadata>,
    queue: &Q,
    entry: &IndexEntry,
    prev: Option<&CachedBucketMetadata>,
    next: Vec<SDFShaderFeatureMetadata>,
    scratch: &mut MetadataScratchPool,
) -> CachedBucketMetadata {
    let allocation_id = entry.allocation_id();
    let stride = size_of::<SDFShaderFeatureMetadata>() as u64;
    let range = entry.feature_metadata_buffer_range();
    let allocated_quads = ((range.end - range.start) / stride) as usize;
    if allocated_quads == 0 {
        scratch.recycle(next);
        return CachedBucketMetadata::empty(allocation_id);
    }

    let prev_slice = prev
        .filter(|cached| cached.allocation_id == allocation_id)
        .map_or(&[][..], |cached| cached.quads.as_slice());

    // Fast path 1: all symbols hidden on a newly zeroed allocation or already-zeroed bucket.
    if next.is_empty() && prev_slice.is_empty() {
        scratch.recycle(next);
        return CachedBucketMetadata::empty(allocation_id);
    }

    // Fast path 2: bucket became completely hidden after having visible symbols.
    if next.is_empty() {
        scratch.recycle(next);
        let limit = prev_slice.len().min(allocated_quads);
        zero_dirty_quads(pool, queue, entry, prev_slice, 0, limit, scratch);
        return CachedBucketMetadata::empty(allocation_id);
    }

    let mut next = next;
    if next.len() > allocated_quads {
        next.truncate(allocated_quads);
    }
    let zero = SDFShaderFeatureMetadata::default();
    let limit = next.len();
    for (start, end) in dirty_runs(limit, |i| {
        let old = prev_slice.get(i).unwrap_or(&zero);
        next.get(i)
            .is_some_and(|quad| bytemuck::bytes_of(old) != bytemuck::bytes_of(quad))
    }) {
        if let Some(slice) = next.get(start..end) {
            pool.update_feature_metadata_range(queue, entry, start, slice);
        }
    }
    if prev_slice.len() > limit {
        let tail_end = prev_slice.len().min(allocated_quads);
        zero_dirty_quads(pool, queue, entry, prev_slice, limit, tail_end, scratch);
    }

    let (has_target_visible, latest_fade_start_ms) = summarize_bucket_fade(&next);
    let max_retained_cap = if cfg!(target_arch = "wasm32") {
        next.len().saturating_add(32)
    } else {
        next.len().saturating_mul(2).max(64)
    };
    if next.capacity() > max_retained_cap {
        next.shrink_to_fit();
    }
    CachedBucketMetadata {
        allocation_id,
        has_target_visible,
        latest_fade_start_ms,
        quads: next,
    }
}

fn zero_dirty_quads<Q: Queue<B>, B, V: crate::render::shaders::PoolVertex, I: Pod, TM: Pod>(
    pool: &BufferPool<Q, B, V, I, TM, SDFShaderFeatureMetadata>,
    queue: &Q,
    entry: &IndexEntry,
    prev_slice: &[SDFShaderFeatureMetadata],
    base: usize,
    end: usize,
    scratch: &mut MetadataScratchPool,
) {
    let zero = SDFShaderFeatureMetadata::default();
    let zero_bytes = bytemuck::bytes_of(&zero);
    for (rel_start, rel_end) in dirty_runs(end.saturating_sub(base), |i| {
        prev_slice
            .get(base + i)
            .is_some_and(|quad| bytemuck::bytes_of(quad) != zero_bytes)
    }) {
        let mut cursor = rel_start;
        while cursor < rel_end {
            let chunk_end = (cursor + MAX_ZERO_QUADS_PER_CHUNK).min(rel_end);
            let zeros = scratch.zero_slice(chunk_end - cursor);
            pool.update_feature_metadata_range(queue, entry, base + cursor, zeros);
            cursor = chunk_end;
        }
    }
}

fn summarize_bucket_fade(next: &[SDFShaderFeatureMetadata]) -> (bool, f32) {
    let mut has_target_visible = false;
    let mut latest_fade_start_ms = -1.0_f32;
    for quad in next {
        if quad.has_target_opacity() {
            has_target_visible = true;
        }
        if quad.has_start_opacity() {
            latest_fade_start_ms = latest_fade_start_ms.max(quad.start_time_ms());
        }
    }
    (has_target_visible, latest_fade_start_ms)
}

/// Settles all cached fade metadata at `start_time_ms = 0.0` in both CPU cache and GPU buffers
/// when `PlacementHistory::rebase_clock_if_idle` resets the fade clock.
pub(in crate::layers::sdf::collision_system) fn rebase_uploaded_metadata<
    Q: Queue<B>,
    B,
    V: crate::render::shaders::PoolVertex,
    I: Pod,
    TM: Pod,
>(
    pool: &BufferPool<Q, B, V, I, TM, SDFShaderFeatureMetadata>,
    queue: &Q,
    uploaded: &mut rustc_hash::FxHashMap<
        (crate::coords::WorldTileCoords, crate::style::StyleLayerId),
        CachedBucketMetadata,
    >,
) {
    for ((coords, layer_id), cached) in uploaded.iter_mut() {
        cached.latest_fade_start_ms = if cached.has_target_visible { 0.0 } else { -1.0 };
        if cached.quads.is_empty() {
            continue;
        }
        for quad in &mut cached.quads {
            quad.rebase_settled_fade_to_zero();
        }
        let Some(entry) = pool.as_ref().get_layers(*coords).and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.style_layer_id == *layer_id)
        }) else {
            continue;
        };
        if entry.allocation_id() != cached.allocation_id {
            continue;
        }
        let stride = size_of::<SDFShaderFeatureMetadata>() as u64;
        let range = entry.feature_metadata_buffer_range();
        let allocated_quads = ((range.end - range.start) / stride) as usize;
        let limit = cached.quads.len().min(allocated_quads);
        if let Some(slice) = cached.quads.get(..limit).filter(|s| !s.is_empty()) {
            pool.update_feature_metadata_range(queue, entry, 0, slice);
        }
    }
}

fn dirty_runs(len: usize, mut is_dirty: impl FnMut(usize) -> bool) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < len {
        if !is_dirty(i) {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < len && is_dirty(i) {
            i += 1;
        }
        let end = i;
        if let Some(last) = runs.last_mut() {
            if start - last.1 <= MAX_CLEAN_GAP_QUADS {
                last.1 = end;
                continue;
            }
        }
        runs.push((start, end));
    }
    runs
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{
        coords::{WorldTileCoords, ZoomLevel},
        render::{
            resource::{BackingBufferDescriptor, BufferPool, OverAlignedVertexBuffer},
            shaders::{GpuSymbolQuad, ShaderLayerMetadata},
        },
        style::layer::StyleLayer,
    };

    #[derive(Default)]
    struct RecordingQueue {
        writes: RefCell<Vec<(u64, usize)>>,
    }

    impl Queue<u32> for RecordingQueue {
        fn write_buffer(&self, _buffer: &u32, offset: wgpu::BufferAddress, data: &[u8]) {
            self.writes.borrow_mut().push((offset, data.len()));
        }
    }

    fn test_pool_with_bucket(
        quad_count: usize,
    ) -> (
        BufferPool<
            RecordingQueue,
            u32,
            GpuSymbolQuad,
            u32,
            ShaderLayerMetadata,
            SDFShaderFeatureMetadata,
        >,
        RecordingQueue,
        WorldTileCoords,
    ) {
        let mut pool = BufferPool::new(
            BackingBufferDescriptor::new(1_u32, 64 * 1024),
            BackingBufferDescriptor::new(2_u32, 64 * 1024),
            BackingBufferDescriptor::new(3_u32, 4 * 1024),
            BackingBufferDescriptor::new(4_u32, 64 * 1024),
        );
        let queue = RecordingQueue::default();
        let coords = WorldTileCoords {
            x: 0,
            y: 0,
            z: ZoomLevel::from(10),
        };
        let buffer = OverAlignedVertexBuffer::from_vecs(
            vec![GpuSymbolQuad::default(); quad_count],
            Vec::new(),
            quad_count as u32,
        );
        let style_layer = StyleLayer {
            id: "labels".into(),
            type_: "symbol".into(),
            ..Default::default()
        };
        pool.replace_layer_geometry_uniform_unless(
            &queue,
            coords,
            crate::render::resource::UniformLayerUpload {
                style_layer: style_layer.into(),
                geometry: &buffer,
                layer_metadata: ShaderLayerMetadata::new(0.0, 0.0, [0.0; 2]),
                uniform_feature: SDFShaderFeatureMetadata::default(),
                records: quad_count,
            },
            |_| false,
        )
        .expect("allocate test symbol bucket");
        queue.writes.borrow_mut().clear();
        (pool, queue, coords)
    }

    #[test]
    fn initial_sparse_placement_uploads_only_placed_quad_subrange() {
        let (pool, queue, coords) = test_pool_with_bucket(50);
        let layers = pool.index().get_layers(coords).expect("layers");
        let entry = layers.front().expect("entry");
        let stride = size_of::<SDFShaderFeatureMetadata>();

        // Only 1 quad (quad 25) is placed out of 50 quads.
        let mut next = vec![SDFShaderFeatureMetadata::default(); 50];
        if let Some(q) = next.get_mut(25) {
            q.set_target_opacity(1.0);
        }
        let cached = diff_and_upload_bucket(&pool, &queue, entry, None, next.clone());
        assert_eq!(*queue.writes.borrow(), vec![((25 * stride) as u64, stride)]);

        // Identical follow-up epoch issues 0 writes.
        queue.writes.borrow_mut().clear();
        let cached = diff_and_upload_bucket(&pool, &queue, entry, Some(&cached), next.clone());
        assert!(queue.writes.borrow().is_empty());

        // Hiding that single quad zeroes only that 1 record.
        let cached = diff_and_upload_bucket(&pool, &queue, entry, Some(&cached), Vec::new());
        assert_eq!(*queue.writes.borrow(), vec![((25 * stride) as u64, stride)]);
        assert!(cached.quads.is_empty());
    }

    #[test]
    fn nearby_dirty_quads_coalesce_while_distant_quads_split() {
        let (pool, queue, coords) = test_pool_with_bucket(50);
        let layers = pool.index().get_layers(coords).expect("layers");
        let entry = layers.front().expect("entry");
        let stride = size_of::<SDFShaderFeatureMetadata>();

        let mut next = vec![SDFShaderFeatureMetadata::default(); 50];
        // Quads 2 and 5 are separated by 2 clean quads (<= 8) -> coalesced (quads 2..6 = 4 quads).
        // Quad 30 is 24 clean quads away (> 8) -> separate sub-range (quad 30..31 = 1 quad).
        for idx in [2, 5, 30] {
            if let Some(q) = next.get_mut(idx) {
                q.set_target_opacity(1.0);
            }
        }
        let _ = diff_and_upload_bucket(&pool, &queue, entry, None, next);
        assert_eq!(
            *queue.writes.borrow(),
            vec![
                ((2 * stride) as u64, 4 * stride),
                ((30 * stride) as u64, stride),
            ]
        );
    }
}
