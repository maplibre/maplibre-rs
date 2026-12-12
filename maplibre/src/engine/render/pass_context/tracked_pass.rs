//! A render pass that drops state changes the GPU already has and counts what it records.
//!
//! Every tile and layer item binds its pipeline, groups and buffers before it draws, though
//! consecutive items mostly bind the same ones. Recording each of those again costs CPU time
//! in wgpu's validation and in the backend, so the pass remembers what is bound and records
//! only changes. It exposes no way to reach the inner pass, so its record of the bound state
//! cannot go stale.

use std::ops::Range;

use smallvec::SmallVec;

use crate::render::pass_refs::{
    update_bound_bind_group, update_bound_slice, update_extra_bind_group,
    update_extra_vertex_buffer, BoundBindGroup, BoundSlice, HandleId, PassFrameRefs,
};

pub mod render_bundle;

use self::render_bundle::{BundleFinish, BundleRecorder};

/// What a pass recorded, and what it skipped because it was already bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassStats {
    /// Draw calls, indexed or not.
    pub draws: u32,
    /// Pipeline, bind group, buffer and stencil reference changes that were recorded.
    pub state_changes: u32,
    /// State changes skipped because the same state was already bound.
    pub redundant_state_changes: u32,
}

impl PassStats {
    /// The counts of both passes together.
    pub fn add(&mut self, other: Self) {
        self.draws = self.draws.wrapping_add(other.draws);
        self.state_changes = self.state_changes.wrapping_add(other.state_changes);
        self.redundant_state_changes = self
            .redundant_state_changes
            .wrapping_add(other.redundant_state_changes);
    }
}

/// What the passes of the frames so far recorded, until a host takes the counts.
#[derive(Default)]
pub struct RenderStats {
    draws: std::sync::atomic::AtomicU32,
    state_changes: std::sync::atomic::AtomicU32,
    redundant_state_changes: std::sync::atomic::AtomicU32,
    frame_draws: std::sync::atomic::AtomicU32,
}

impl RenderStats {
    fn record(&self, stats: PassStats) {
        use std::sync::atomic::Ordering::Relaxed;
        self.frame_draws.fetch_add(stats.draws, Relaxed);
        self.draws.fetch_add(stats.draws, Relaxed);
        self.state_changes.fetch_add(stats.state_changes, Relaxed);
        self.redundant_state_changes
            .fetch_add(stats.redundant_state_changes, Relaxed);
    }

    /// Takes the draw calls recorded during the current frame without resetting [`Self::take`].
    pub(crate) fn take_frame_draws(&self) -> u32 {
        if self.frame_draws.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            return 0;
        }
        self.frame_draws
            .swap(0, std::sync::atomic::Ordering::Relaxed)
    }

    /// The counts since the last [`Self::take`], leaving them in place.
    pub fn peek(&self) -> PassStats {
        use std::sync::atomic::Ordering::Relaxed;
        PassStats {
            draws: self.draws.load(Relaxed),
            state_changes: self.state_changes.load(Relaxed),
            redundant_state_changes: self.redundant_state_changes.load(Relaxed),
        }
    }

    /// The counts since the last call, leaving zero behind.
    pub fn take(&self) -> PassStats {
        use std::sync::atomic::Ordering::Relaxed;
        PassStats {
            draws: self.draws.swap(0, Relaxed),
            state_changes: self.state_changes.swap(0, Relaxed),
            redundant_state_changes: self.redundant_state_changes.swap(0, Relaxed),
        }
    }
}

pub use crate::render::pass_refs::DrawCapabilities;

/// The state a pass has bound.
struct BoundState {
    pipeline: Option<HandleId>,
    bind_groups: [Option<BoundBindGroup>; 4],
    extra_bind_groups: SmallVec<[(u32, BoundBindGroup); 0]>,
    vertex_buffers: [Option<BoundSlice>; 4],
    extra_vertex_buffers: SmallVec<[(u32, BoundSlice); 0]>,
    index_buffer: Option<(BoundSlice, wgpu::IndexFormat)>,
    stencil_reference: Option<u32>,
}

impl Default for BoundState {
    fn default() -> Self {
        Self {
            pipeline: None,
            bind_groups: std::array::from_fn(|_| None),
            extra_bind_groups: SmallVec::new(),
            vertex_buffers: [None; 4],
            extra_vertex_buffers: SmallVec::new(),
            index_buffer: None,
            stencil_reference: None,
        }
    }
}

impl<'w> AsRef<Option<PassFrameRefs<'w>>> for TrackedRenderPass<'w> {
    #[inline]
    fn as_ref(&self) -> &Option<PassFrameRefs<'w>> {
        &self.frame_refs
    }
}

impl BoundState {
    fn clear_bindings_keep_stencil(&mut self) {
        let stencil_reference = self.stencil_reference;
        *self = Self::default();
        self.stencil_reference = stencil_reference;
    }
}

#[cfg_attr(
    any(not(target_arch = "wasm32"), feature = "web-webgl"),
    expect(
        clippy::large_enum_variant,
        reason = "Direct is the hot-path variant; boxing Bundle avoids a heap allocation on every render pass"
    )
)]
enum PassTarget<'w> {
    Direct(wgpu::RenderPass<'w>),
    Bundle(Box<BundleRecorder<'w>>),
}

/// Outcome of finalizing a bundle-backed [`TrackedRenderPass`].
pub(crate) enum BundlePassFinish {
    /// Bundle succeeded with at least one draw call.
    Recorded(Option<u32>, wgpu::RenderBundle, PassStats),
    /// Recording completed with zero draws; no direct fallback is needed.
    Empty,
    /// Recording aborted on a pass-only command and must fall back to direct pass encoding.
    Aborted,
}

/// Records into a [`wgpu::RenderPass`] or [`wgpu::RenderBundleEncoder`], skipping state that is
/// already bound.
pub struct TrackedRenderPass<'w> {
    target: PassTarget<'w>,
    bound: BoundState,
    stats: PassStats,
    base_vertex_cap: Option<bool>,
    frame_refs: Option<PassFrameRefs<'w>>,
}

impl<'w> TrackedRenderPass<'w> {
    /// Tracks a pass that has bound nothing yet.
    pub fn new(pass: wgpu::RenderPass<'w>) -> Self {
        Self {
            target: PassTarget::Direct(pass),
            bound: BoundState::default(),
            stats: PassStats::default(),
            base_vertex_cap: None,
            frame_refs: None,
        }
    }

    /// Tracks a render-bundle recording that has bound nothing yet.
    pub(crate) fn new_bundle(recorder: BundleRecorder<'w>) -> Self {
        Self {
            target: PassTarget::Bundle(Box::new(recorder)),
            bound: BoundState::default(),
            stats: PassStats::default(),
            base_vertex_cap: None,
            frame_refs: None,
        }
    }

    /// Finishes a bundle-backed pass, distinguishing recorded, empty, and aborted outcomes.
    pub(crate) fn finish_bundle(self) -> BundlePassFinish {
        match self.target {
            PassTarget::Direct(_) => BundlePassFinish::Aborted,
            PassTarget::Bundle(recorder) => match recorder.finish() {
                BundleFinish::Recorded(stencil_ref, bundle) => {
                    BundlePassFinish::Recorded(stencil_ref, bundle, self.stats)
                }
                BundleFinish::Empty => BundlePassFinish::Empty,
                BundleFinish::Aborted => BundlePassFinish::Aborted,
            },
        }
    }

    /// Replays a cached [`wgpu::RenderBundle`] on a direct pass, applying its optional stencil
    /// reference, merging `recorded_stats`, and resetting cached binding state per WebGPU rules.
    pub(crate) fn execute_bundle(
        &mut self,
        stencil_reference: Option<u32>,
        bundle: &wgpu::RenderBundle,
        recorded_stats: PassStats,
    ) {
        if let Some(reference) = stencil_reference {
            self.set_stencil_reference(reference);
        }
        self.stats.add(recorded_stats);
        if let PassTarget::Direct(pass) = &mut self.target {
            pass.execute_bundles(std::iter::once(bundle));
        }
        self.bound.clear_bindings_keep_stencil();
    }

    /// Attaches pass-scoped immutable render resources resolved once at pass start.
    pub(crate) fn with_frame_refs(mut self, frame_refs: PassFrameRefs<'w>) -> Self {
        if let Some(cap) = frame_refs.capabilities {
            self.base_vertex_cap = Some(cap.base_vertex);
        }
        self.frame_refs = Some(frame_refs);
        self
    }

    #[inline]
    pub(crate) fn base_vertex(&self, world: &crate::tcs::world::World) -> bool {
        self.base_vertex_cap.unwrap_or_else(|| {
            world
                .resources
                .get::<DrawCapabilities>()
                .is_some_and(|capabilities| capabilities.base_vertex)
        })
    }

    /// What the pass has recorded so far.
    pub fn stats(&self) -> PassStats {
        self.stats
    }

    /// Ends the pass, adding what it recorded to the world's [`RenderStats`].
    pub fn finish(self, world: &crate::tcs::world::World) {
        if let Some(stats) = world.resources.get::<RenderStats>() {
            stats.record(self.stats);
        }
    }

    fn count(&mut self, changed: bool) -> bool {
        if changed {
            self.stats.state_changes = self.stats.state_changes.wrapping_add(1);
        } else {
            self.stats.redundant_state_changes = self.stats.redundant_state_changes.wrapping_add(1);
        }
        changed
    }

    /// Binds `pipeline` unless it is bound already.
    pub fn set_pipeline(&mut self, pipeline: &'w wgpu::RenderPipeline) {
        let id = HandleId::of(pipeline);
        let changed = self.bound.pipeline != Some(id);
        if self.count(changed) {
            self.bound.pipeline = Some(id);
            match &mut self.target {
                PassTarget::Direct(pass) => pass.set_pipeline(pipeline),
                PassTarget::Bundle(bundle) => bundle.set_pipeline(pipeline),
            }
        }
    }

    /// Binds `bind_group` at `index` unless it is bound there with the same offsets.
    pub fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &wgpu::BindGroup,
        offsets: &[wgpu::DynamicOffset],
    ) {
        let bg_id = HandleId::of(bind_group);
        let changed = if let Some(slot) = self.bound.bind_groups.get_mut(index as usize) {
            update_bound_bind_group(slot, bg_id, offsets)
        } else {
            update_extra_bind_group(&mut self.bound.extra_bind_groups, index, bg_id, offsets)
        };
        if self.count(changed) {
            match &mut self.target {
                PassTarget::Direct(pass) => pass.set_bind_group(index, bind_group, offsets),
                PassTarget::Bundle(bundle) => bundle.set_bind_group(index, bind_group, offsets),
            }
        }
    }

    /// Binds `slice` at vertex buffer `slot` unless that range is bound there.
    pub fn set_vertex_buffer(&mut self, slot: u32, slice: wgpu::BufferSlice<'w>) {
        let next = BoundSlice::of(&slice);
        let changed = if let Some(bound_slot) = self.bound.vertex_buffers.get_mut(slot as usize) {
            update_bound_slice(bound_slot, next)
        } else {
            update_extra_vertex_buffer(&mut self.bound.extra_vertex_buffers, slot, next)
        };
        if self.count(changed) {
            match &mut self.target {
                PassTarget::Direct(pass) => pass.set_vertex_buffer(slot, slice),
                PassTarget::Bundle(bundle) => bundle.set_vertex_buffer(slot, slice),
            }
        }
    }

    /// Binds `slice` as the index buffer unless that range and format are bound.
    pub fn set_index_buffer(&mut self, slice: wgpu::BufferSlice<'w>, format: wgpu::IndexFormat) {
        let next = BoundSlice::of(&slice);
        let changed = self.bound.index_buffer != Some((next, format));
        if self.count(changed) {
            self.bound.index_buffer = Some((next, format));
            match &mut self.target {
                PassTarget::Direct(pass) => pass.set_index_buffer(slice, format),
                PassTarget::Bundle(bundle) => bundle.set_index_buffer(slice, format),
            }
        }
    }

    /// Sets the stencil reference unless it holds that value already.
    pub fn set_stencil_reference(&mut self, reference: u32) {
        let changed = self.bound.stencil_reference != Some(reference);
        if !changed {
            self.stats.redundant_state_changes = self.stats.redundant_state_changes.wrapping_add(1);
            return;
        }
        self.bound.stencil_reference = Some(reference);
        match &mut self.target {
            PassTarget::Direct(pass) => {
                self.stats.state_changes = self.stats.state_changes.wrapping_add(1);
                pass.set_stencil_reference(reference);
            }
            PassTarget::Bundle(bundle) => {
                bundle.set_stencil_reference(reference);
            }
        }
    }

    /// Draws `vertices` of `instances`.
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => pass.draw(vertices, instances),
            PassTarget::Bundle(bundle) => bundle.draw(vertices, instances),
        }
    }

    /// Draws `indices` of `instances` with `base_vertex` added to each index.
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => pass.draw_indexed(indices, base_vertex, instances),
            PassTarget::Bundle(bundle) => bundle.draw_indexed(indices, base_vertex, instances),
        }
    }

    /// Issues a non-indexed indirect draw reading [`wgpu::util::DrawIndirectArgs`] at `indirect_offset`.
    pub fn draw_indirect(
        &mut self,
        indirect_buffer: &'w wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => pass.draw_indirect(indirect_buffer, indirect_offset),
            PassTarget::Bundle(bundle) => bundle.draw_indirect(indirect_buffer, indirect_offset),
        }
    }

    /// Issues an indexed indirect draw reading [`wgpu::util::DrawIndexedIndirectArgs`] at `indirect_offset`.
    pub fn draw_indexed_indirect(
        &mut self,
        indirect_buffer: &'w wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => {
                pass.draw_indexed_indirect(indirect_buffer, indirect_offset)
            }
            PassTarget::Bundle(bundle) => {
                bundle.draw_indexed_indirect(indirect_buffer, indirect_offset)
            }
        }
    }

    /// Dispatches `count` tightly packed non-indexed indirect draws starting at `indirect_offset`.
    pub fn multi_draw_indirect(
        &mut self,
        indirect_buffer: &wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
        count: u32,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => {
                pass.multi_draw_indirect(indirect_buffer, indirect_offset, count)
            }
            PassTarget::Bundle(bundle) => bundle.abort(),
        }
    }

    /// Dispatches `count` tightly packed indexed indirect draws starting at `indirect_offset`.
    pub fn multi_draw_indexed_indirect(
        &mut self,
        indirect_buffer: &wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
        count: u32,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => {
                pass.multi_draw_indexed_indirect(indirect_buffer, indirect_offset, count)
            }
            PassTarget::Bundle(bundle) => bundle.abort(),
        }
    }

    /// Dispatches up to `max_count` non-indexed indirect draws with the actual draw count read
    /// from `count_buffer` at `count_offset`.
    pub fn multi_draw_indirect_count(
        &mut self,
        indirect_buffer: &wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
        count_buffer: &wgpu::Buffer,
        count_offset: wgpu::BufferAddress,
        max_count: u32,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => pass.multi_draw_indirect_count(
                indirect_buffer,
                indirect_offset,
                count_buffer,
                count_offset,
                max_count,
            ),
            PassTarget::Bundle(bundle) => bundle.abort(),
        }
    }

    /// Dispatches up to `max_count` indexed indirect draws with the actual draw count read from
    /// `count_buffer` at `count_offset`.
    pub fn multi_draw_indexed_indirect_count(
        &mut self,
        indirect_buffer: &wgpu::Buffer,
        indirect_offset: wgpu::BufferAddress,
        count_buffer: &wgpu::Buffer,
        count_offset: wgpu::BufferAddress,
        max_count: u32,
    ) {
        self.stats.draws = self.stats.draws.wrapping_add(1);
        match &mut self.target {
            PassTarget::Direct(pass) => pass.multi_draw_indexed_indirect_count(
                indirect_buffer,
                indirect_offset,
                count_buffer,
                count_offset,
                max_count,
            ),
            PassTarget::Bundle(bundle) => bundle.abort(),
        }
    }

    /// Invokes `f` with direct mutable access to the underlying [`wgpu::RenderPass`], clearing
    /// cached pipeline/buffer bindings afterward so subsequent tracked draws rebind cleanly.
    pub(crate) fn with_raw_pass(&mut self, f: impl FnOnce(&mut wgpu::RenderPass<'w>)) {
        match &mut self.target {
            PassTarget::Direct(pass) => f(pass),
            PassTarget::Bundle(bundle) => bundle.abort(),
        }
        self.bound = BoundState::default();
    }
}

impl<'w> crate::render::resource::BufferBindPass<'w> for TrackedRenderPass<'w> {
    #[inline]
    fn set_vertex_buffer(&mut self, slot: u32, slice: wgpu::BufferSlice<'w>) {
        Self::set_vertex_buffer(self, slot, slice);
    }

    #[inline]
    fn set_index_buffer(&mut self, slice: wgpu::BufferSlice<'w>, format: wgpu::IndexFormat) {
        Self::set_index_buffer(self, slice, format);
    }
}

#[cfg(test)]
mod tests;
