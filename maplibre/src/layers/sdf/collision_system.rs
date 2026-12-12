//! Places elevated text and icons on discrete placement epochs, interpolating fades on the GPU.
use std::borrow::Cow;

pub use controller::PlacementConfig;
use controller::{PlacementController, PlacementTriggers};
use rustc_hash::{FxHashMap, FxHashSet};
#[cfg(test)]
use signatures::obstructed_grid;
use signatures::visible_layers;

use super::collision_grid::CollisionGrid;
#[cfg(test)]
use super::placement::canonical_tile;
use crate::{
    context::MapContext,
    coords::WorldTileCoords,
    render::eventually::Eventually,
    schedule::system::{System, SystemResult},
    sdf::SymbolBufferPool,
};

mod active;
mod controller;
mod layer_pass;
mod policy;
pub(crate) use policy::SymbolDrawRuns;
mod sliced;
mod temporal;
pub(in crate::layers::sdf) use temporal::upload_diff;
mod upload_flush;
use upload_flush::signatures;

#[cfg(test)]
mod tests;

type ViewSignature = (cgmath::Matrix4<f64>, (f64, f64));

/// Places visible symbols across tiles on throttled epochs and shares placement between eyes.
#[derive(Default)]
pub struct CollisionSystem {
    runs: u32,
    controller: PlacementController,
    active_epoch: Option<sliced::ActiveEpoch>,
    /// View the last committed placement epoch ran for.
    placed_view: Option<ViewSignature>,
    /// View seen on the immediately preceding frame, used to detect single-step XR movement.
    last_frame_view: Option<ViewSignature>,
    last_content_signature: Option<u64>,
    last_vis_hash: Option<u64>,
    last_terrain_signature: Option<u64>,
    last_external_view: Option<bool>,
    last_pool_revision: u64,
    history: temporal::PlacementHistory,
    depth_occlusion: upload_flush::DepthOcclusionState,
    uploaded:
        FxHashMap<(WorldTileCoords, crate::style::StyleLayerId), upload_diff::CachedBucketMetadata>,
    scratch: upload_diff::MetadataScratchPool,
    draw_sort: policy::draw_sort::DrawSort,
    /// Persistent scratch set of currently visible covering tile coordinates.
    seen: FxHashSet<WorldTileCoords>,
    seen_version: Option<u64>,
    sig_cache: signatures::SignatureCache,
    grid_cache: CollisionGrid,
    /// Revision of the host's label obstacles the last placement kept clear.
    obstacles: u64,
    initial_boot_loading: bool,
    initial_boot_finished: bool,
    initial_boot_started_at: Option<std::time::Duration>,
}

/// World-level counter recording how many times [`CollisionSystem`] has executed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollisionStats {
    /// Total non-short-circuited [`CollisionSystem`] ticks on this world.
    pub runs: u32,
}

impl CollisionSystem {
    /// Starts with no placement history or uploaded metadata cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of times placement checks have executed on this system instance.
    pub fn runs(&self) -> u32 {
        self.runs
    }

    fn build_triggers(
        &mut self,
        ctx: &MapContext,
        content_sig: u64,
        terrain_sig: u64,
        zoom_band_changed: bool,
    ) -> (PlacementTriggers, ViewSignature, bool, u64) {
        let external_view = ctx.view_state.has_external_view();
        let view = (
            ctx.view_state.view_projection().0,
            ctx.view_state.viewport_size(),
        );
        let view_valid = AsRef::<[[f64; 4]; 4]>::as_ref(&view.0)
            .iter()
            .flatten()
            .all(|value| value.is_finite());
        let prev_frame_view = self.last_frame_view;
        let moved = !external_view && view_valid && self.placed_view.as_ref() != Some(&view);
        let moving_this_frame = !external_view
            && view_valid
            && prev_frame_view.is_some()
            && prev_frame_view.as_ref() != Some(&view);
        let external_moved = external_view && view_valid && prev_frame_view.as_ref() != Some(&view);
        if view_valid {
            self.last_frame_view = Some(view);
        }
        let obstacles = ctx
            .world
            .resources
            .get::<super::obstacles::LabelObstacles>()
            .map_or(0, super::obstacles::LabelObstacles::revision);
        let has_unplaced_primary = self.has_unplaced_primary_layer(ctx);
        let triggers = PlacementTriggers {
            moved,
            moving_this_frame,
            external_view,
            external_moved,
            new_content: self.last_content_signature != Some(content_sig),
            environment_changed: self.last_terrain_signature != Some(terrain_sig)
                || self.last_external_view != Some(external_view),
            obstructed: obstacles != self.obstacles,
            zoom_band_changed,
            has_unplaced_primary,
        };
        (triggers, view, view_valid, obstacles)
    }

    fn has_unplaced_primary_layer(&self, ctx: &MapContext) -> bool {
        if self.seen.is_empty() {
            return false;
        }
        let Some(Eventually::Initialized(pool)) =
            ctx.world.resources.get::<Eventually<SymbolBufferPool>>()
        else {
            return false;
        };
        let zoom = ctx.view_state.style_zoom().value();
        let pitch_rad = ctx.view_state.camera().get_pitch().0;
        let visible_ids: Vec<crate::style::StyleLayerId> = ctx
            .style
            .layers
            .iter()
            .filter(|layer| layer.type_ == "symbol" && layer.symbol_visible_at(zoom, pitch_rad))
            .map(crate::style::layer::StyleLayer::layer_id)
            .collect();
        if visible_ids.is_empty() {
            return false;
        }
        let pool_index = pool.as_ref();
        self.seen.iter().any(|&coords| {
            pool_index.get_layers(coords).is_some_and(|entries| {
                entries.iter().any(|entry| {
                    visible_ids.contains(&entry.style_layer_id)
                        && self
                            .uploaded
                            .get(&(coords, entry.style_layer_id))
                            .is_none_or(|c| c.allocation_id != entry.allocation_id())
                })
            })
        })
    }

    fn maybe_sort_bearing(
        &mut self,
        ctx: &mut MapContext,
        zoom: f64,
        moving_this_frame: bool,
        caller_immediate: bool,
    ) -> bool {
        let bearing = ctx.view_state.camera().get_bearing().0;
        if moving_this_frame || !self.draw_sort.might_need_sort(bearing) {
            return false;
        }
        let pitch_rad = ctx.view_state.camera().get_pitch().0;
        let layers = visible_layers(&ctx.world, &ctx.style, (zoom, pitch_rad), &self.seen);
        let pre_sort_budget = (!caller_immediate && self.controller.last_dt_non_zero())
            .then_some((std::time::Duration::from_micros(400), 3));
        let pending = if self
            .draw_sort
            .needs_bearing_sort(&ctx.world, (bearing, zoom), &layers)
        {
            self.draw_sort
                .follow_bearing(&ctx.world, (bearing, zoom), &layers, pre_sort_budget)
        } else {
            false
        };
        drop(layers);
        self.draw_sort.flush_runs(&mut ctx.world);
        pending
    }

    fn run_skipped_or_deferred(
        &mut self,
        ctx: &mut MapContext,
        now: std::time::Duration,
        in_flight: usize,
        sort_pending: bool,
    ) {
        self.history.touch_active_states(now);
        let depth_fading = active::sync_and_prune(
            &mut ctx.world,
            &ctx.renderer,
            &self.history,
            &mut self.depth_occlusion,
            &self.uploaded,
            ctx.view_state.camera().get_pitch().0,
        );
        if self.history.is_fading() || depth_fading || self.controller.is_pending() || sort_pending
        {
            crate::render::frame_signals::keep_animating(&mut ctx.world);
        } else if self.initial_boot_loading
            && active::can_finish_initial_boot(&ctx.world, in_flight)
        {
            self.initial_boot_finished = true;
            self.initial_boot_loading = false;
        }
    }

    fn try_short_circuit_boot_loading(
        &mut self,
        ctx: &mut MapContext,
        now: std::time::Duration,
        in_flight: usize,
        triggers: &PlacementTriggers,
    ) -> bool {
        if !(self.initial_boot_loading
            && in_flight > 0
            && !triggers.moving_this_frame
            && !triggers.obstructed
            && self.initial_boot_started_at.is_some_and(|start| {
                now.saturating_sub(start) < std::time::Duration::from_millis(250)
            }))
        {
            return false;
        }
        self.controller.advance_clock(now);
        if active::sync_and_prune(
            &mut ctx.world,
            &ctx.renderer,
            &self.history,
            &mut self.depth_occlusion,
            &self.uploaded,
            ctx.view_state.camera().get_pitch().0,
        ) {
            crate::render::frame_signals::keep_animating(&mut ctx.world);
        }
        true
    }

    fn try_step_active_epoch(
        &mut self,
        ctx: &mut MapContext,
        triggers: &PlacementTriggers,
        (zoom, now, in_flight): (f64, std::time::Duration, usize),
        (caller_immediate, view_valid, earlier_stage_spent): (bool, bool, std::time::Duration),
    ) -> Option<SystemResult> {
        self.active_epoch.as_ref()?;
        let env = active::ActiveStepEnv {
            triggers,
            zoom,
            now,
            in_flight,
            moving_this_frame: triggers.moving_this_frame,
            caller_immediate,
            view_valid,
            fade_zero: caller_immediate,
            earlier_stage_spent,
        };
        self.handle_aborted_or_deferred_active_epoch(ctx, &env)
    }

    fn prune_evicted_uploads(&mut self, world: &crate::tcs::world::World) {
        if self.uploaded.is_empty() {
            return;
        }
        let Some(Eventually::Initialized(pool)) =
            world.resources.get::<Eventually<SymbolBufferPool>>()
        else {
            return;
        };
        let rev = pool.revision();
        if rev == self.last_pool_revision {
            return;
        }
        self.last_pool_revision = rev;
        let index = pool.as_ref();
        self.uploaded.retain(|(coords, layer_id), cached| {
            let keep = index
                .get_layers(*coords)
                .is_some_and(|entries| entries.iter().any(|e| e.style_layer_id == *layer_id));
            if !keep {
                self.scratch.recycle(std::mem::take(&mut cached.quads));
            }
            keep
        });
    }

    fn run_placement_step(
        &mut self,
        ctx: &mut MapContext,
        config: PlacementConfig,
        caller_immediate: bool,
    ) -> SystemResult {
        self.prune_evicted_uploads(&ctx.world);
        let now = ctx
            .world
            .resources
            .get::<crate::render::frame_input::FrameInput>()
            .map_or(std::time::Duration::ZERO, |input| input.timestamp);
        let in_flight = self.prepare_boot_and_clock(ctx, now, config, caller_immediate);
        let zoom = ctx.view_state.style_zoom().value();
        let pitch_rad = ctx.view_state.camera().get_pitch().0;
        let (content_sig, vis_hash, terrain_sig) =
            self.resolve_signatures(&ctx.world, &ctx.style, (zoom, pitch_rad));
        let zoom_band_changed = self.last_vis_hash.is_some_and(|prev| prev != vis_hash);
        let (triggers, view, view_valid, obstacles) =
            self.build_triggers(ctx, content_sig, terrain_sig, zoom_band_changed);

        let earlier_stage_spent = ctx
            .world
            .resources
            .get::<crate::schedule::system::timings::FrameTimings>()
            .map_or(
                std::time::Duration::ZERO,
                crate::schedule::system::timings::FrameTimings::elapsed_this_frame,
            );
        if let Some(res) = self.try_step_active_epoch(
            ctx,
            &triggers,
            (zoom, now, in_flight),
            (caller_immediate, view_valid, earlier_stage_spent),
        ) {
            return res;
        }
        if self.try_short_circuit_boot_loading(ctx, now, in_flight, &triggers) {
            return Ok(());
        }

        let mut sort_pending =
            self.maybe_sort_bearing(ctx, zoom, triggers.moving_this_frame, caller_immediate);
        let controller_wants = self.controller.should_place(now, zoom, config, triggers);
        let boot_final_settle = self.initial_boot_loading
            && in_flight == 0
            && (triggers.new_content
                || self.controller.is_pending()
                || !self.controller.is_initialized());
        if !(controller_wants || boot_final_settle)
            || (triggers.moving_this_frame
                && !caller_immediate
                && !self.initial_boot_loading
                && earlier_stage_spent > std::time::Duration::from_micros(1_200)
                && self.controller.defer_for_frame_budget(zoom, triggers))
        {
            self.run_skipped_or_deferred(ctx, now, in_flight, sort_pending);
            return Ok(());
        }

        self.start_new_epoch(
            ctx,
            active::EpochStartParams {
                view,
                view_valid,
                obstacles,
                content_sig,
                vis_hash,
                terrain_sig,
                triggers,
                zoom,
                now,
                in_flight,
                caller_immediate,
                boot_final_settle,
                config,
                sort_pending: &mut sort_pending,
            },
        )
    }

    fn prepare_boot_and_clock(
        &mut self,
        ctx: &mut MapContext,
        now: std::time::Duration,
        config: PlacementConfig,
        caller_immediate: bool,
    ) -> usize {
        let total_requests = crate::io::tile_backpressure::total_tile_requests(&ctx.world);
        let in_flight = crate::io::tile_backpressure::tiles_in_flight(&ctx.world);
        if !caller_immediate && !self.initial_boot_finished && total_requests > 0 {
            self.initial_boot_loading = true;
            if !now.is_zero() {
                self.initial_boot_started_at.get_or_insert(now);
            }
        }
        let effective_fade_duration = if self.initial_boot_loading {
            std::time::Duration::ZERO
        } else {
            active::resolve_fade_duration(&ctx.style, config)
        };
        self.history.set_fade_duration(effective_fade_duration);
        self.history.advance_clock(now);
        if self.history.rebase_clock_if_idle() {
            self.depth_occlusion.rebase_clock();
            if let Some(Eventually::Initialized(pool)) =
                ctx.world.resources.get::<Eventually<SymbolBufferPool>>()
            {
                upload_diff::rebase_uploaded_metadata(
                    pool,
                    &ctx.renderer.queue,
                    &mut self.uploaded,
                );
            }
        }
        self.runs = self.runs.wrapping_add(1);
        let stats = ctx.world.resources.get_or_init_mut::<CollisionStats>();
        stats.runs = stats.runs.wrapping_add(1);
        if let Some(covering) = ctx.world.resources.get::<super::covering::SymbolCovering>() {
            if self.seen_version != Some(covering.tiles_version)
                || self.seen.len() != covering.tiles.len()
            {
                self.seen.clear();
                self.seen.extend(covering.tiles.iter().copied());
                self.seen_version = Some(covering.tiles_version);
            }
        } else if self.seen_version.take().is_some() || !self.seen.is_empty() {
            self.seen.clear();
        }
        in_flight
    }
}

impl System for CollisionSystem {
    fn name(&self) -> Cow<'static, str> {
        "sdf_collision_system".into()
    }

    fn run(&mut self, ctx: &mut MapContext) -> SystemResult {
        if ctx.renderer.settings.symbol_pools.is_empty() {
            return Ok(());
        }
        if !super::style_has_symbol_layers(&ctx.style)
            && super::symbol_pool_empty(&ctx.world)
            && self.uploaded.is_empty()
            && self.active_epoch.is_none()
            && !self.history.is_fading()
        {
            return Ok(());
        }
        let config = ctx
            .world
            .resources
            .get::<PlacementConfig>()
            .copied()
            .unwrap_or_default();
        let caller_immediate = config.fade_duration.is_zero();
        if crate::render::eye_covering::EyeInFrame::reuses_content(&ctx.world) {
            if active::sync_and_prune(
                &mut ctx.world,
                &ctx.renderer,
                &self.history,
                &mut self.depth_occlusion,
                &self.uploaded,
                ctx.view_state.camera().get_pitch().0,
            ) {
                crate::render::frame_signals::keep_animating(&mut ctx.world);
            }
            return Ok(());
        }
        self.run_placement_step(ctx, config, caller_immediate)
    }
}
