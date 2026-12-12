//! Active epoch stepping and deferred-frame synchronization for [`super::CollisionSystem`].

use std::time::Duration;

pub(super) use super::upload_flush::sync_and_prune;
use super::{controller::PlacementTriggers, signatures, sliced, CollisionGrid};
use crate::{context::MapContext, schedule::system::SystemResult, style::Style, tcs::world::World};

pub(super) struct EpochStartParams<'a> {
    pub(super) view: super::ViewSignature,
    pub(super) view_valid: bool,
    pub(super) obstacles: u64,
    pub(super) content_sig: u64,
    pub(super) vis_hash: u64,
    pub(super) terrain_sig: u64,
    pub(super) triggers: PlacementTriggers,
    pub(super) zoom: f64,
    pub(super) now: Duration,
    pub(super) in_flight: usize,
    pub(super) caller_immediate: bool,
    pub(super) boot_final_settle: bool,
    pub(super) config: super::PlacementConfig,
    pub(super) sort_pending: &'a mut bool,
}

pub(super) struct ActiveStepEnv<'a> {
    pub(super) triggers: &'a PlacementTriggers,
    pub(super) zoom: f64,
    pub(super) now: Duration,
    pub(super) in_flight: usize,
    pub(super) moving_this_frame: bool,
    pub(super) caller_immediate: bool,
    pub(super) view_valid: bool,
    pub(super) fade_zero: bool,
    pub(super) earlier_stage_spent: Duration,
}

pub(super) fn resolve_fade_duration(style: &Style, config: super::PlacementConfig) -> Duration {
    if config.fade_duration.is_zero() {
        return Duration::ZERO;
    }
    if config == super::PlacementConfig::default() {
        if let Some(spec) = style.transition {
            if spec.duration.is_finite() && spec.duration >= 0.0 {
                return Duration::from_secs_f64(spec.duration / 1000.0);
            }
        }
    }
    config.fade_duration
}

impl super::CollisionSystem {
    pub(super) fn handle_aborted_or_deferred_active_epoch(
        &mut self,
        ctx: &mut MapContext,
        env: &ActiveStepEnv<'_>,
    ) -> Option<SystemResult> {
        let zooming_out = self
            .active_epoch
            .as_ref()
            .is_some_and(|epoch| env.zoom < epoch.zoom);
        let stale_camera = self.active_epoch.as_ref().is_some_and(|epoch| {
            let zoom_delta = (env.zoom - epoch.zoom).abs();
            let zoom_limit = if zooming_out { 1.25 } else { 0.35 };
            let d = (ctx.view_state.camera().get_bearing().0 - epoch.bearing)
                .rem_euclid(std::f64::consts::TAU);
            let bearing_deg = d.min(std::f64::consts::TAU - d).to_degrees();
            zoom_delta > zoom_limit || bearing_deg > 15.0
        });
        let stale_style = self
            .active_epoch
            .as_ref()
            .is_some_and(|epoch| epoch.style_revision != ctx.style.revision());
        if env.triggers.obstructed
            || env.fade_zero
            || !env.view_valid
            || stale_camera
            || stale_style
        {
            if let Some(epoch) = self.active_epoch.take() {
                self.grid_cache = epoch.abort(&mut self.scratch);
                self.scratch.shrink_transient();
            }
            self.placed_view = None;
            self.last_content_signature = None;
            if stale_camera
                && !zooming_out
                && !env.triggers.zoom_band_changed
                && !stale_style
                && env.moving_this_frame
                && !env.caller_immediate
                && !env.triggers.obstructed
            {
                self.controller.advance_clock(env.now);
                self.controller.note_aborted_motion(env.zoom);
                sync_and_prune(
                    &mut ctx.world,
                    &ctx.renderer,
                    &self.history,
                    &mut self.depth_occlusion,
                    &self.uploaded,
                    ctx.view_state.camera().get_pitch().0,
                );
                crate::render::frame_signals::keep_animating(&mut ctx.world);
                return Some(Ok(()));
            }
            return None;
        }
        self.step_existing_epoch(ctx, env)
    }

    fn step_existing_epoch(
        &mut self,
        ctx: &mut MapContext,
        env: &ActiveStepEnv<'_>,
    ) -> Option<SystemResult> {
        self.controller.advance_clock(env.now);
        self.controller
            .note_background_dirty(env.zoom, *env.triggers);
        let mut epoch = self.active_epoch.take()?;
        epoch.note_triggers(env.triggers);
        let urgent_zoom_out = env.zoom < epoch.zoom - 0.1 || env.triggers.zoom_band_changed;
        if env.moving_this_frame
            && !env.fade_zero
            && !urgent_zoom_out
            && env.earlier_stage_spent > Duration::from_micros(1_100)
        {
            self.active_epoch = Some(epoch);
            let depth_fading = sync_and_prune(
                &mut ctx.world,
                &ctx.renderer,
                &self.history,
                &mut self.depth_occlusion,
                &self.uploaded,
                ctx.view_state.camera().get_pitch().0,
            );
            let _ = depth_fading;
            crate::render::frame_signals::keep_animating(&mut ctx.world);
            return Some(Ok(()));
        }
        let committed = epoch.step(
            sliced::EpochStepContext {
                world: &ctx.world,
                style: &ctx.style,
                queue: &ctx.renderer.queue,
                history: &mut self.history,
                uploaded: &mut self.uploaded,
                scratch: &mut self.scratch,
                sliced: true,
            },
            env.moving_this_frame,
        );
        self.finish_active_step(ctx, env, epoch, committed)
    }

    fn finish_active_step(
        &mut self,
        ctx: &mut MapContext,
        env: &ActiveStepEnv<'_>,
        epoch: sliced::ActiveEpoch,
        committed: bool,
    ) -> Option<SystemResult> {
        let bearing = ctx.view_state.camera().get_bearing().0;
        let sort_pending = if committed {
            let committed = epoch.into_committed();
            let followup =
                self.history.yielded_to_previous_repeat() || committed.saw_background_change;
            self.controller
                .record_commit(committed.zoom, committed.has_symbols, followup);
            let sort_budget = (!env.caller_immediate && self.controller.last_dt_non_zero())
                .then_some((Duration::from_micros(400), 3));
            let sort_pending = !env.moving_this_frame
                && self.draw_sort.might_need_sort(bearing)
                && self.follow_bearing_sort(ctx, env, bearing, sort_budget);
            if self.initial_boot_loading
                && !followup
                && !sort_pending
                && can_finish_initial_boot(&ctx.world, env.in_flight)
            {
                self.initial_boot_finished = true;
                self.initial_boot_loading = false;
            }
            ctx.world.resources.insert(committed.placed);
            ctx.world
                .resources
                .insert(super::super::query::PlacementBearing(committed.bearing));
            ctx.world
                .resources
                .insert(super::super::query::PlacementPitch(committed.pitch));
            self.grid_cache = committed.grid;
            self.scratch.shrink_transient();
            sort_pending
        } else {
            self.active_epoch = Some(epoch);
            false
        };
        let depth_fading = sync_and_prune(
            &mut ctx.world,
            &ctx.renderer,
            &self.history,
            &mut self.depth_occlusion,
            &self.uploaded,
            ctx.view_state.camera().get_pitch().0,
        );
        if self.active_epoch.is_some()
            || self.history.is_fading()
            || depth_fading
            || self.controller.is_pending()
            || sort_pending
        {
            crate::render::frame_signals::keep_animating(&mut ctx.world);
        }
        Some(Ok(()))
    }

    /// Re-sorts draw order after the bearing changed, within `sort_budget`; `true` while more
    /// sorting is pending.
    fn follow_bearing_sort(
        &mut self,
        ctx: &mut MapContext,
        env: &ActiveStepEnv<'_>,
        bearing: f64,
        sort_budget: Option<(Duration, usize)>,
    ) -> bool {
        let pitch_rad = ctx.view_state.camera().get_pitch().0;
        let layers =
            signatures::visible_layers(&ctx.world, &ctx.style, (env.zoom, pitch_rad), &self.seen);
        let pending = self
            .draw_sort
            .needs_bearing_sort(&ctx.world, (bearing, env.zoom), &layers)
            && self
                .draw_sort
                .follow_bearing(&ctx.world, (bearing, env.zoom), &layers, sort_budget);
        drop(layers);
        self.draw_sort.flush_runs(&mut ctx.world);
        pending
    }

    pub(super) fn resolve_signatures(
        &mut self,
        world: &World,
        style: &Style,
        (zoom, pitch_rad): (f64, f64),
    ) -> (u64, u64, u64) {
        let (content_sig, vis_hash) =
            self.sig_cache
                .resolve_content_sig(world, style, (zoom, pitch_rad), &self.seen);
        let terrain_sig = signatures::terrain_signature(world);
        (content_sig, vis_hash, terrain_sig)
    }

    fn prepare_epoch_layers<'a>(
        &mut self,
        ctx: &'a MapContext,
        params: &mut EpochStartParams<'_>,
        use_slicing: bool,
        bearing: f64,
    ) -> (Vec<signatures::EpochLayer<'a>>, bool) {
        let effective_fade = if self.initial_boot_loading {
            Duration::ZERO
        } else {
            resolve_fade_duration(&ctx.style, params.config)
        };
        let pitch_rad = ctx.view_state.camera().get_pitch().0;
        self.history.begin_with_duration(params.now, effective_fade);
        let allow_fade_out = !effective_fade.is_zero() && !self.initial_boot_loading;
        let mut layers = signatures::epoch_layers(
            &ctx.world,
            &ctx.style,
            (params.zoom, pitch_rad),
            &self.seen,
            &self.history,
            &self.uploaded,
            allow_fade_out,
        );
        if !use_slicing && (params.triggers.moving_this_frame || *params.sort_pending) {
            let vis = signatures::visible_layers(
                &ctx.world,
                &ctx.style,
                (params.zoom, pitch_rad),
                &self.seen,
            );
            self.draw_sort
                .follow_bearing(&ctx.world, (bearing, params.zoom), &vis, None);
            *params.sort_pending = false;
        }
        layers.sort_by_key(|(index, layer, _, _)| {
            (
                std::cmp::Reverse(*index),
                std::cmp::Reverse(u8::from(layer.coords.z)),
                layer.coords.x,
                layer.coords.y,
            )
        });
        let has_symbols = layers.iter().any(|(_, _, _, in_range)| *in_range);
        (layers, has_symbols)
    }

    pub(super) fn start_new_epoch(
        &mut self,
        ctx: &mut MapContext,
        mut params: EpochStartParams<'_>,
    ) -> SystemResult {
        self.obstacles = params.obstacles;
        if params.view_valid {
            self.placed_view = Some(params.view);
        }
        self.last_content_signature = Some(params.content_sig);
        self.last_vis_hash = Some(params.vis_hash);
        self.last_terrain_signature = Some(params.terrain_sig);
        self.last_external_view = Some(params.triggers.external_view);

        let use_slicing = !params.caller_immediate
            && !params.boot_final_settle
            && self.controller.last_dt_non_zero()
            && !params.triggers.obstructed
            && (self.initial_boot_loading
                || self.controller.has_ever_placed()
                || self.controller.is_initialized());
        let bearing = ctx.view_state.camera().get_bearing().0;
        let grid = std::mem::take(&mut self.grid_cache);
        let clock_ms = self.history.clock_ms();
        let (epoch, has_symbols) = {
            let (layers, has_symbols) =
                self.prepare_epoch_layers(ctx, &mut params, use_slicing, bearing);
            let projection = crate::render::resolved_view::ResolvedFrameView::get_or_resolve(
                &ctx.world,
                &ctx.style,
                &ctx.view_state,
            )
            .map(|resolved| resolved.shader_projection)
            .map_err(|error| {
                tracing::error!(%error, "symbol projection failed");
                crate::schedule::system::SystemError::Setup
            })?;
            let epoch = sliced::ActiveEpoch::begin(
                &ctx.world,
                &ctx.style,
                &ctx.view_state,
                projection,
                layers,
                grid,
                clock_ms,
            );
            (epoch, has_symbols)
        };
        self.draw_sort.flush_runs(&mut ctx.world);
        let held_tiles = ctx
            .world
            .resources
            .get::<crate::sdf::covering::SymbolCovering>()
            .map(|c| c.held_tiles.as_slice())
            .unwrap_or(&[]);
        self.uploaded.retain(|(coords, _), cached| {
            let keep = self.seen.contains(coords) || held_tiles.contains(coords);
            if !keep {
                self.scratch.recycle(std::mem::take(&mut cached.quads));
            }
            keep
        });
        self.grid_cache = self.finish_new_epoch(
            ctx,
            epoch,
            (params.zoom, bearing, params.in_flight, *params.sort_pending),
            has_symbols,
            use_slicing,
            params.triggers.moving_this_frame,
        );
        Ok(())
    }

    pub(super) fn finish_new_epoch(
        &mut self,
        ctx: &mut MapContext,
        mut epoch: sliced::ActiveEpoch,
        (zoom, bearing, in_flight, sort_pending): (f64, f64, usize, bool),
        has_symbols: bool,
        use_slicing: bool,
        moving_this_frame: bool,
    ) -> CollisionGrid {
        let committed = epoch.step(
            sliced::EpochStepContext {
                world: &ctx.world,
                style: &ctx.style,
                queue: &ctx.renderer.queue,
                history: &mut self.history,
                uploaded: &mut self.uploaded,
                scratch: &mut self.scratch,
                sliced: use_slicing,
            },
            moving_this_frame,
        );
        let mut returned_grid = CollisionGrid::new(0.0, 0.0);
        if committed {
            let committed = epoch.into_committed();
            let followup_needed =
                self.history.yielded_to_previous_repeat() || committed.saw_background_change;
            self.controller
                .record_commit(zoom, has_symbols, followup_needed);
            if self.initial_boot_loading
                && !followup_needed
                && !sort_pending
                && can_finish_initial_boot(&ctx.world, in_flight)
            {
                self.initial_boot_finished = true;
                self.initial_boot_loading = false;
            }
            ctx.world.resources.insert(committed.placed);
            ctx.world
                .resources
                .insert(super::super::query::PlacementBearing(bearing));
            ctx.world
                .resources
                .insert(super::super::query::PlacementPitch(committed.pitch));
            returned_grid = committed.grid;
            self.scratch.shrink_transient();
        } else {
            self.active_epoch = Some(epoch);
        }
        let depth_fading = sync_and_prune(
            &mut ctx.world,
            &ctx.renderer,
            &self.history,
            &mut self.depth_occlusion,
            &self.uploaded,
            ctx.view_state.camera().get_pitch().0,
        );
        if self.active_epoch.is_some()
            || self.history.is_fading()
            || depth_fading
            || self.controller.is_pending()
            || sort_pending
        {
            crate::render::frame_signals::keep_animating(&mut ctx.world);
        }
        returned_grid
    }

    #[cfg(all(test, feature = "headless", feature = "thread-safe-futures"))]
    pub(super) fn set_active_epoch_for_test(&mut self, epoch: sliced::ActiveEpoch) {
        self.active_epoch = Some(epoch);
    }

    #[cfg(all(test, feature = "headless", feature = "thread-safe-futures"))]
    pub(super) fn has_active_epoch_for_test(&self) -> bool {
        self.active_epoch.is_some()
    }
}

pub(super) fn can_finish_initial_boot(world: &crate::tcs::world::World, in_flight: usize) -> bool {
    in_flight == 0
        && !crate::io::tile_backpressure::has_unrequested_visible_tiles(world)
        && crate::io::tile_retry::next_retry_delay(world).is_none()
        && !crate::sdf::provided::awaiting(world)
        && !world
            .resources
            .get::<crate::sdf::SdfUploadPending>()
            .is_some_and(|p| p.0)
}
