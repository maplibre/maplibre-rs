//! Runtime zoom-crossing and visibility-entry paint property transition tracking.

use std::time::Duration;

use rustc_hash::{FxHashMap, FxHashSet};

mod eval;
mod ramp;
use eval::eval_prop_info;
pub(crate) use eval::uniform_color_with_transitions;
pub use eval::{PaintDomain, TrackedPaintProp};
use ramp::ActivePaintRamp;

use crate::style::{
    layer::{LayerPaint, StyleLayer},
    Style, StyleLayerId,
};

/// Per-frame state machine driving smooth GL-JS-compatible paint property transitions on zoom
/// step crossings, extrusion `minzoom` entries, and interactive edits.
#[derive(Default)]
pub struct PaintTransitionState {
    initialized: bool,
    enabled: bool,
    last_style_rev: u64,
    last_zoom_bits: u64,
    last_now_ms: f64,
    known_layers: FxHashSet<StyleLayerId>,
    prev_values: FxHashMap<(StyleLayerId, TrackedPaintProp), f32>,
    prev_extrusion_visible: FxHashMap<StyleLayerId, bool>,
    pending_extrusion_entries: FxHashMap<(StyleLayerId, TrackedPaintProp), f32>,
    active: FxHashMap<(StyleLayerId, TrackedPaintProp), ActivePaintRamp>,
    settled_this_frame: FxHashSet<StyleLayerId>,
    vector_rev: u64,
    symbol_rev: u64,
    background_rev: u64,
}

impl PaintTransitionState {
    /// Whether any paint property ramp is currently mid-transition.
    #[inline]
    pub fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    /// Whether any paint property ramp is mid-transition, awaiting first extrusion tile upload, or
    /// settled on the current frame.
    #[inline]
    pub fn has_active_or_recent(&self) -> bool {
        !self.active.is_empty()
            || !self.settled_this_frame.is_empty()
            || !self.pending_extrusion_entries.is_empty()
    }

    /// Whether a `fill-extrusion` layer crossed `minzoom` and is waiting for its first resident
    /// tile before starting its `0.0 -> target` fade-in ramp.
    #[inline]
    pub fn has_pending_extrusion(&self) -> bool {
        !self.pending_extrusion_entries.is_empty()
    }

    /// Whether a 2D `fill` base layer paired with an emerging `fill-extrusion` layer should stay
    /// visible underneath while `fill-extrusion` is awaiting geometry or fading in.
    #[inline]
    pub fn is_extrusion_handoff_active(&self) -> bool {
        !self.pending_extrusion_entries.is_empty() || self.extrusion_opacity_progress().is_some()
    }

    /// Monotonic revision bumped whenever an active or settling vector transition updates.
    #[inline]
    pub fn vector_revision(&self) -> u64 {
        self.vector_rev
    }

    /// Monotonic revision bumped whenever an active or settling symbol transition updates.
    #[inline]
    pub fn symbol_revision(&self) -> u64 {
        self.symbol_rev
    }

    /// Monotonic revision bumped whenever an active or settling background transition updates.
    #[inline]
    pub fn background_revision(&self) -> u64 {
        self.background_rev
    }

    /// Returns the currently interpolated value for `(layer_id, prop)` if an active transition
    /// is running, or `None` in `O(1)` when no transitions are active.
    #[inline]
    pub fn get(&self, layer_id: StyleLayerId, prop: TrackedPaintProp) -> Option<f32> {
        if let Some(ramp) = self.active.get(&(layer_id, prop)) {
            return Some(ramp.sample_at(self.last_now_ms, f64::from_bits(self.last_zoom_bits)));
        }
        if prop == TrackedPaintProp::FillExtrusionOpacity
            && self
                .pending_extrusion_entries
                .contains_key(&(layer_id, prop))
        {
            return Some(0.0);
        }
        None
    }

    /// Returns any currently transitioning uniform opacity override for a vector layer.
    #[inline]
    pub fn layer_opacity(&self, layer_id: StyleLayerId) -> Option<f32> {
        if self.active.is_empty() && self.pending_extrusion_entries.is_empty() {
            return None;
        }
        for prop in [
            TrackedPaintProp::FillExtrusionOpacity,
            TrackedPaintProp::FillOpacity,
            TrackedPaintProp::LineOpacity,
            TrackedPaintProp::CircleOpacity,
        ] {
            if let Some(value) = self.get(layer_id, prop) {
                return Some(value);
            }
        }
        None
    }

    /// Returns `true` if `layer_id` currently has an active/pending ramp or settled on this frame
    /// so GPU layer metadata flushes the current value cleanly.
    #[inline]
    pub fn touches_layer(&self, layer_id: StyleLayerId) -> bool {
        self.settled_this_frame.contains(&layer_id)
            || (!self.active.is_empty() && self.active.keys().any(|&(id, _)| id == layer_id))
            || (!self.pending_extrusion_entries.is_empty()
                && self
                    .pending_extrusion_entries
                    .keys()
                    .any(|&(id, _)| id == layer_id))
    }

    /// Normalized `[0.0, 1.0]` fade-in progress for emerging 3D extrusions (`None` once settled).
    pub fn extrusion_opacity_progress(&self) -> Option<f32> {
        let mut best: Option<f32> = None;
        let zoom = f64::from_bits(self.last_zoom_bits);
        for (&(_, prop), ramp) in &self.active {
            if prop == TrackedPaintProp::FillExtrusionOpacity && ramp.target > ramp.start {
                let p = ramp.effective_progress(self.last_now_ms, zoom);
                best = Some(best.map_or(p, |cur| cur.max(p)));
            }
        }
        if best.is_none() && !self.pending_extrusion_entries.is_empty() {
            return Some(0.0);
        }
        best
    }

    /// Evaluates tracked style properties at `(zoom, now)` and advances active transitions.
    ///
    /// Returns `true` if any active transition progressed, started, settled, or was cleared.
    pub fn update(&mut self, style: &Style, zoom: f64, now: Duration, enabled: bool) -> bool {
        self.update_with_resident(style, zoom, now, enabled, |_| true)
    }

    /// Variant of [`Self::update`] that defers starting `fill-extrusion` `minzoom` fade-in ramps
    /// until `is_extrusion_resident(layer_id)` confirms GPU extrusion geometry is ready in view.
    pub fn update_with_resident(
        &mut self,
        style: &Style,
        zoom: f64,
        now: Duration,
        enabled: bool,
        mut is_extrusion_resident: impl FnMut(StyleLayerId) -> bool,
    ) -> bool {
        let style_rev = style.revision();
        let zoom_bits = zoom.to_bits();
        if self.initialized
            && self.enabled == enabled
            && self.active.is_empty()
            && self.settled_this_frame.is_empty()
            && self.pending_extrusion_entries.is_empty()
            && self.last_style_rev == style_rev
            && self.last_zoom_bits == zoom_bits
        {
            return false;
        }

        self.settled_this_frame.clear();
        let now_ms = (now.as_secs_f64() * 1000.0).max(0.0);
        self.last_now_ms = now_ms;

        if !enabled {
            return self.handle_disabled(style, zoom, style_rev, zoom_bits);
        }

        let style_changed = !self.initialized || self.last_style_rev != style_rev;
        let zoom_changed = !self.initialized || self.last_zoom_bits != zoom_bits;
        self.last_zoom_bits = zoom_bits;
        let snapshot_only = !self.initialized
            || (style_changed
                && !self.known_layers.is_empty()
                && !style
                    .layers
                    .iter()
                    .any(|layer| self.known_layers.contains(&layer.layer_id())));

        if style_changed || zoom_changed {
            self.sync_layers(
                style,
                zoom,
                now_ms,
                (style_changed, snapshot_only),
                &mut is_extrusion_resident,
            );
        }
        let promoted = if self.pending_extrusion_entries.is_empty() {
            false
        } else {
            self.activate_ready_pending_extrusions(style, zoom, now_ms, &mut is_extrusion_resident)
        };

        self.initialized = true;
        self.enabled = true;
        self.last_style_rev = style_rev;
        self.advance_active_ramps(now_ms) || promoted
    }

    fn handle_disabled(
        &mut self,
        style: &Style,
        zoom: f64,
        style_rev: u64,
        zoom_bits: u64,
    ) -> bool {
        let had_active = !self.active.is_empty() || !self.pending_extrusion_entries.is_empty();
        if had_active {
            let drained: Vec<_> = self
                .active
                .drain()
                .map(|(k, _)| k)
                .chain(self.pending_extrusion_entries.drain().map(|(k, _)| k))
                .collect();
            for (layer_id, prop) in drained {
                self.settled_this_frame.insert(layer_id);
                self.bump_domain(prop.domain());
            }
        }
        if !self.initialized || self.last_style_rev != style_rev || self.last_zoom_bits != zoom_bits
        {
            self.snapshot_all(style, zoom);
        }
        self.initialized = true;
        self.enabled = false;
        self.last_style_rev = style_rev;
        self.last_zoom_bits = zoom_bits;
        had_active
    }

    fn snapshot_all(&mut self, style: &Style, zoom: f64) {
        self.known_layers.clear();
        self.prev_values.clear();
        self.prev_extrusion_visible.clear();
        for layer in &style.layers {
            if layer.is_hidden() {
                continue;
            }
            let id = layer.layer_id();
            self.known_layers.insert(id);
            if matches!(layer.paint, Some(LayerPaint::FillExtrusion(_))) {
                self.prev_extrusion_visible
                    .insert(id, layer.is_visible_at(zoom));
            }
            for prop in TrackedPaintProp::ALL {
                if let Some((val, _)) = eval_prop_info(layer, prop, zoom) {
                    self.prev_values.insert((id, prop), val);
                }
            }
        }
    }

    fn sync_layers(
        &mut self,
        style: &Style,
        zoom: f64,
        now_ms: f64,
        (style_changed, snapshot_only): (bool, bool),
        is_extrusion_resident: &mut impl FnMut(StyleLayerId) -> bool,
    ) {
        if snapshot_only {
            self.active.clear();
            self.pending_extrusion_entries.clear();
            self.snapshot_all(style, zoom);
            return;
        }
        if style_changed {
            self.retain_known_layers(style);
        }

        for layer in &style.layers {
            if layer.is_hidden() {
                continue;
            }
            let id = layer.layer_id();
            if matches!(layer.paint, Some(LayerPaint::FillExtrusion(_)))
                && self.sync_extrusion_layer(style, layer, zoom, now_ms, is_extrusion_resident)
            {
                continue;
            }
            for prop in TrackedPaintProp::ALL {
                let Some((target, is_continuous)) = eval_prop_info(layer, prop, zoom) else {
                    continue;
                };
                let Some(prev_val) = self.prev_values.insert((id, prop), target) else {
                    continue;
                };
                if (!is_continuous || style_changed) && (target - prev_val).abs() > 1e-4 {
                    self.start_ramp((style, layer, prop), (prev_val, target), now_ms);
                }
            }
        }
    }

    fn retain_known_layers(&mut self, style: &Style) {
        self.known_layers.clear();
        for layer in &style.layers {
            if !layer.is_hidden() {
                self.known_layers.insert(layer.layer_id());
            }
        }
        self.prev_values
            .retain(|(id, _), _| self.known_layers.contains(id));
        self.prev_extrusion_visible
            .retain(|id, _| self.known_layers.contains(id));
        self.pending_extrusion_entries
            .retain(|(id, _), _| self.known_layers.contains(id));
        self.active
            .retain(|(id, _), _| self.known_layers.contains(id));
    }

    fn sync_extrusion_layer(
        &mut self,
        style: &Style,
        layer: &StyleLayer,
        zoom: f64,
        now_ms: f64,
        is_extrusion_resident: &mut impl FnMut(StyleLayerId) -> bool,
    ) -> bool {
        let id = layer.layer_id();
        let visible = layer.is_visible_at(zoom);
        let was_visible = self.prev_extrusion_visible.insert(id, visible);
        if was_visible == Some(false) && visible {
            let target = eval_prop_info(layer, TrackedPaintProp::FillExtrusionOpacity, zoom)
                .map_or(1.0, |(v, _)| v);
            self.prev_values
                .insert((id, TrackedPaintProp::FillExtrusionOpacity), target);
            if target > 1e-4 {
                if is_extrusion_resident(id) {
                    self.pending_extrusion_entries
                        .remove(&(id, TrackedPaintProp::FillExtrusionOpacity));
                    if ramp::extrusion_zoom_floor(zoom, layer.minzoom) >= 1.0 {
                        self.active
                            .remove(&(id, TrackedPaintProp::FillExtrusionOpacity));
                        self.settled_this_frame.insert(id);
                        self.bump_domain(PaintDomain::Vector);
                    } else {
                        self.start_ramp(
                            (style, layer, TrackedPaintProp::FillExtrusionOpacity),
                            (0.0, target),
                            now_ms,
                        );
                    }
                } else {
                    self.pending_extrusion_entries
                        .insert((id, TrackedPaintProp::FillExtrusionOpacity), target);
                    self.bump_domain(PaintDomain::Vector);
                }
            }
            return true;
        }
        if !visible {
            self.active
                .remove(&(id, TrackedPaintProp::FillExtrusionOpacity));
            if self
                .pending_extrusion_entries
                .remove(&(id, TrackedPaintProp::FillExtrusionOpacity))
                .is_some()
            {
                self.settled_this_frame.insert(id);
                self.bump_domain(PaintDomain::Vector);
            }
        }
        false
    }

    fn activate_ready_pending_extrusions(
        &mut self,
        style: &Style,
        zoom: f64,
        now_ms: f64,
        is_extrusion_resident: &mut impl FnMut(StyleLayerId) -> bool,
    ) -> bool {
        let ready: Vec<_> = self
            .pending_extrusion_entries
            .keys()
            .copied()
            .filter(|&(id, _)| is_extrusion_resident(id))
            .collect();
        if ready.is_empty() {
            return false;
        }
        for (id, prop) in ready {
            let Some(stored_target) = self.pending_extrusion_entries.remove(&(id, prop)) else {
                continue;
            };
            if let Some(layer) = style.layers.iter().find(|l| l.layer_id() == id) {
                if ramp::extrusion_zoom_floor(zoom, layer.minzoom) >= 1.0 {
                    self.settled_this_frame.insert(id);
                    self.bump_domain(PaintDomain::Vector);
                } else {
                    let target =
                        eval_prop_info(layer, prop, zoom).map_or(stored_target, |(v, _)| v);
                    self.start_ramp((style, layer, prop), (0.0, target), now_ms);
                }
            }
        }
        true
    }

    fn start_ramp(
        &mut self,
        (style, layer, prop): (&Style, &StyleLayer, TrackedPaintProp),
        values: (f32, f32),
        now_ms: f64,
    ) {
        let zoom = f64::from_bits(self.last_zoom_bits);
        if let Err(true) = ramp::upsert_ramp(
            &mut self.active,
            (style, layer, prop),
            values,
            (now_ms, zoom),
        ) {
            self.settled_this_frame.insert(layer.layer_id());
            self.bump_domain(prop.domain());
        }
    }

    fn advance_active_ramps(&mut self, now_ms: f64) -> bool {
        if self.active.is_empty() {
            return !self.settled_this_frame.is_empty();
        }
        let zoom = f64::from_bits(self.last_zoom_bits);
        let mut vector_dirty = false;
        let mut symbol_dirty = false;
        let mut bg_dirty = false;
        let mut completed = Vec::new();
        for (&key, ramp) in &self.active {
            match key.1.domain() {
                PaintDomain::Vector => vector_dirty = true,
                PaintDomain::Symbol => symbol_dirty = true,
                PaintDomain::Background => bg_dirty = true,
            }
            if ramp.is_complete_at(now_ms, zoom) {
                completed.push(key);
            }
        }
        for key in completed {
            self.active.remove(&key);
            self.settled_this_frame.insert(key.0);
        }
        if vector_dirty {
            self.vector_rev = self.vector_rev.wrapping_add(1);
        }
        if symbol_dirty {
            self.symbol_rev = self.symbol_rev.wrapping_add(1);
        }
        if bg_dirty {
            self.background_rev = self.background_rev.wrapping_add(1);
        }
        vector_dirty || symbol_dirty || bg_dirty
    }

    fn bump_domain(&mut self, domain: PaintDomain) {
        match domain {
            PaintDomain::Vector => self.vector_rev = self.vector_rev.wrapping_add(1),
            PaintDomain::Symbol => self.symbol_rev = self.symbol_rev.wrapping_add(1),
            PaintDomain::Background => self.background_rev = self.background_rev.wrapping_add(1),
        }
    }
}

#[cfg(test)]
mod tests;
