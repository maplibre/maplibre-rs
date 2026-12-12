//! Per-style compiled layer predicates and sorted draw-phase snapshot caching for
//! [`super::queue_system`].

use std::hash::{Hash, Hasher};

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::{
    render::render_phase::{LayerItem, RenderPhase, TileMaskItem},
    style::{paint_transitions::PaintTransitionState, Style, StyleLayerId},
};

mod rule;

use self::rule::CompiledLayerRule;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct VectorPhaseCacheKey {
    pub(super) topology_gen: u64,
    pub(super) buffer_pool_rev: u64,
    pub(super) style_rev: u64,
    pub(super) layer_state_digest: u64,
    pub(super) paint_transition_rev: u64,
    pub(super) needs_mask_borders: bool,
    pub(super) skip_draped: bool,
    pub(super) all_exact_2d: bool,
}

/// Returns `true` when flat 2D Mercator tiles are exact, disjoint `[0, 4096)` squares with no
/// ancestor/descendant fallback overlap, allowing WGSL tile-bounds clipping without stencil masks.
pub(super) fn all_exact_2d_vector_tiles(
    tile_view_pattern: &crate::render::tile_view_pattern::WgpuTileViewPattern,
) -> bool {
    let mut all_exact = true;
    for view_tile in tile_view_pattern.iter() {
        let target = view_tile.coords();
        view_tile.render_kind(crate::io::tile_sources::TileKind::Vector, |shape| {
            if shape.within_tile().is_some() || shape.coords() != target {
                all_exact = false;
            }
        });
        if !all_exact {
            break;
        }
    }
    all_exact
}

#[derive(Default)]
pub(super) struct CachedVectorPhases {
    pub(super) key: VectorPhaseCacheKey,
    pub(super) masks: Vec<TileMaskItem>,
    pub(super) layers: Vec<LayerItem>,
}

struct StyleSetsMut<'a> {
    pattern_layers: &'a mut FxHashSet<StyleLayerId>,
    missing_image_layers: &'a mut FxHashSet<StyleLayerId>,
    elevation_extrusion_layers: &'a mut FxHashSet<StyleLayerId>,
    translucent_extrusion_layers: &'a mut FxHashSet<StyleLayerId>,
    unclipped_3d_layers: &'a mut FxHashSet<StyleLayerId>,
    unclipped_fine_first_layers: &'a mut FxHashSet<StyleLayerId>,
    overlay_line_layers: &'a mut FxHashSet<StyleLayerId>,
    zero_opacity_layers: &'a mut FxHashSet<StyleLayerId>,
    drapeable_layers: &'a mut FxHashSet<StyleLayerId>,
    extrusion_handoff_fill_layers: &'a mut FxHashSet<StyleLayerId>,
    source_maxzoom_by_layer: &'a mut FxHashMap<StyleLayerId, u8>,
    has_visible_heatmap: &'a mut bool,
}

#[derive(Default)]
pub(super) struct CompiledStyleRules {
    style_rev: Option<u64>,
    has_zoom_dependent_props: bool,
    zoom_breakpoints: Vec<f64>,
    rules: Vec<(CompiledLayerRule, bool)>,
}

impl CompiledStyleRules {
    fn sync(&mut self, style: &Style) -> bool {
        let rev = style.revision();
        if self.style_rev == Some(rev) {
            return false;
        }
        self.style_rev = Some(rev);
        self.has_zoom_dependent_props = false;
        self.zoom_breakpoints.clear();
        self.rules.clear();
        self.rules.reserve(style.layers.len());
        for layer in &style.layers {
            let has_per_feature = layer
                .paint
                .as_ref()
                .and_then(crate::vector::pattern::per_feature_pattern)
                .is_some();
            let rule = CompiledLayerRule::from_layer(layer, style);
            if rule.has_zoom_dependent_prop() {
                self.has_zoom_dependent_props = true;
            }
            rule.push_zoom_breakpoints(&mut self.zoom_breakpoints);
            self.rules.push((rule, has_per_feature));
        }
        self.zoom_breakpoints.sort_unstable_by(f64::total_cmp);
        self.zoom_breakpoints.dedup();
        true
    }

    fn style_state_digest(
        &self,
        style: &Style,
        style_zoom: f64,
        transitions: Option<&PaintTransitionState>,
    ) -> u64 {
        let mut hasher = FxHasher::default();
        let handoff_active =
            transitions.is_some_and(PaintTransitionState::is_extrusion_handoff_active);
        handoff_active.hash(&mut hasher);
        self.rules.len().hash(&mut hasher);
        for (rule, has_per_feature) in &self.rules {
            let bits = u8::from(rule.is_visible_at(style_zoom))
                | (u8::from(rule.has_pattern(*has_per_feature, style_zoom)) << 1)
                | (u8::from(rule.names_missing_image(style, style_zoom)) << 2)
                | (u8::from(rule.is_zero_opacity(style_zoom, transitions)) << 3)
                | (u8::from(rule.is_translucent_extrusion) << 4)
                | (u8::from(rule.is_unclipped_3d) << 5)
                | (u8::from(rule.is_drapeable) << 6)
                | (u8::from(rule.is_heatmap) << 7);
            let keep_handoff_base = handoff_active && rule.is_extrusion_handoff_base;
            (
                rule.id,
                rule.index,
                bits,
                keep_handoff_base,
                rule.is_elevation_color_extrusion,
                rule.is_unclipped_fine_first,
                rule.is_overlay_line,
                rule.source_maxzoom,
            )
                .hash(&mut hasher);
        }
        hasher.finish()
    }

    fn populate_sets(
        &self,
        style: &Style,
        style_zoom: f64,
        transitions: Option<&PaintTransitionState>,
        sets: StyleSetsMut<'_>,
    ) {
        let handoff_active =
            transitions.is_some_and(PaintTransitionState::is_extrusion_handoff_active);
        sets.pattern_layers.clear();
        sets.missing_image_layers.clear();
        sets.elevation_extrusion_layers.clear();
        sets.translucent_extrusion_layers.clear();
        sets.unclipped_3d_layers.clear();
        sets.unclipped_fine_first_layers.clear();
        sets.overlay_line_layers.clear();
        sets.zero_opacity_layers.clear();
        sets.drapeable_layers.clear();
        sets.extrusion_handoff_fill_layers.clear();
        sets.source_maxzoom_by_layer.clear();
        *sets.has_visible_heatmap = false;
        for (rule, has_per_feature) in &self.rules {
            if let Some(max_z) = rule.source_maxzoom {
                sets.source_maxzoom_by_layer.insert(rule.id, max_z);
            }
            if rule.has_pattern(*has_per_feature, style_zoom) {
                sets.pattern_layers.insert(rule.id);
            }
            if rule.names_missing_image(style, style_zoom) {
                sets.missing_image_layers.insert(rule.id);
            }
            if rule.is_elevation_color_extrusion {
                sets.elevation_extrusion_layers.insert(rule.id);
            }
            if rule.is_translucent_extrusion {
                sets.translucent_extrusion_layers.insert(rule.id);
            }
            if rule.is_unclipped_3d {
                sets.unclipped_3d_layers.insert(rule.id);
            }
            if rule.is_unclipped_fine_first {
                sets.unclipped_fine_first_layers.insert(rule.id);
            }
            if rule.is_overlay_line {
                sets.overlay_line_layers.insert(rule.id);
            }
            if rule.is_zero_opacity(style_zoom, transitions) {
                sets.zero_opacity_layers.insert(rule.id);
            }
            if rule.is_drapeable {
                sets.drapeable_layers.insert(rule.id);
            }
            if handoff_active && rule.is_extrusion_handoff_base {
                sets.extrusion_handoff_fill_layers.insert(rule.id);
            }
            if rule.is_heatmap && rule.is_visible_at(style_zoom) {
                *sets.has_visible_heatmap = true;
            }
        }
    }

    #[inline]
    fn zoom_interval_for(&self, style_zoom: f64) -> Option<(f64, f64)> {
        if self.has_zoom_dependent_props || !style_zoom.is_finite() {
            return None;
        }
        let pos = self.zoom_breakpoints.partition_point(|&z| z <= style_zoom);
        let lo = pos
            .checked_sub(1)
            .and_then(|idx| self.zoom_breakpoints.get(idx).copied())
            .unwrap_or(f64::NEG_INFINITY);
        let hi = self
            .zoom_breakpoints
            .get(pos)
            .copied()
            .unwrap_or(f64::INFINITY);
        Some((lo, hi))
    }
}

pub(super) fn admit_overlay_line(
    queued: &mut FxHashSet<(
        i32,
        crate::coords::WorldTileCoords,
        Option<crate::coords::WorldTileCoords>,
        u32,
    )>,
    wrap: i32,
    coords: crate::coords::WorldTileCoords,
    within: Option<crate::coords::WorldTileCoords>,
    layer_index: u32,
) -> bool {
    queued.insert((wrap, coords, within, layer_index))
}

pub(super) fn has_active_ancestor(
    active: &FxHashSet<(i32, crate::coords::WorldTileCoords, u32)>,
    wrap: i32,
    coords: crate::coords::WorldTileCoords,
    layer_index: u32,
) -> bool {
    let mut current = coords.get_parent();
    while let Some(ancestor) = current {
        if active.contains(&(wrap, ancestor, layer_index)) {
            return true;
        }
        current = ancestor.get_parent();
    }
    false
}

pub(super) fn has_active_descendant(
    active: &FxHashSet<(i32, crate::coords::WorldTileCoords, u32)>,
    wrap: i32,
    coords: crate::coords::WorldTileCoords,
    layer_index: u32,
) -> bool {
    let parent_z = u8::from(coords.z);
    active.iter().any(|&(w, cand, idx)| {
        w == wrap && idx == layer_index && u8::from(cand.z) > parent_z && {
            let dz = u8::from(cand.z) - parent_z;
            (cand.x >> dz) == coords.x && (cand.y >> dz) == coords.y
        }
    })
}

#[derive(Default)]
pub(super) struct VectorQueueScratch {
    compiled: CompiledStyleRules,
    last_digest: Option<(u64, u64)>,
    last_transition_rev: u64,
    last_style_zoom_bits: Option<u64>,
    valid_zoom_interval: Option<(f64, f64)>,
    pub(super) layer_state_digest: u64,
    pub(super) pattern_layers: FxHashSet<StyleLayerId>,
    pub(super) missing_image_layers: FxHashSet<StyleLayerId>,
    pub(super) elevation_extrusion_layers: FxHashSet<StyleLayerId>,
    pub(super) translucent_extrusion_layers: FxHashSet<StyleLayerId>,
    pub(super) unclipped_3d_layers: FxHashSet<StyleLayerId>,
    pub(super) unclipped_fine_first_layers: FxHashSet<StyleLayerId>,
    pub(super) overlay_line_layers: FxHashSet<StyleLayerId>,
    pub(super) zero_opacity_layers: FxHashSet<StyleLayerId>,
    pub(super) drapeable_layers: FxHashSet<StyleLayerId>,
    pub(super) extrusion_handoff_fill_layers: FxHashSet<StyleLayerId>,
    pub(super) source_maxzoom_by_layer: FxHashMap<StyleLayerId, u8>,
    pub(super) has_visible_heatmap: bool,
    pub(super) active_unclipped_3d_shapes: FxHashSet<(i32, crate::coords::WorldTileCoords, u32)>,
    pub(super) queued_unclipped_3d: FxHashSet<(i32, crate::coords::WorldTileCoords, u32)>,
    pub(super) queued_overlay_lines: FxHashSet<(
        i32,
        crate::coords::WorldTileCoords,
        Option<crate::coords::WorldTileCoords>,
        u32,
    )>,
    pub(super) extrusion_colors: Vec<LayerItem>,
    pub(super) extrusion_clears: Vec<LayerItem>,
    pub(super) translucent_fronts: Vec<LayerItem>,
    cached_phases: Option<CachedVectorPhases>,
}

impl VectorQueueScratch {
    /// Evaluates zoom-dependent layer flags without reallocating or reparsing expressions; returns
    /// cleanly with the exact `layer_state_digest` and only rebuilds hash sets when flags change.
    pub(super) fn sync_style_sets(
        &mut self,
        style: &Style,
        style_zoom: f64,
        transitions: Option<&PaintTransitionState>,
    ) -> u64 {
        let style_changed = self.compiled.sync(style);
        let style_rev = style.revision();
        let zoom_bits = style_zoom.to_bits();
        let trans_rev = transitions.map_or(0, PaintTransitionState::vector_revision);
        let trans_idle = trans_rev == 0 && self.last_transition_rev == 0;
        if style_changed {
            self.last_style_zoom_bits = None;
            self.valid_zoom_interval = None;
        } else if trans_idle && self.last_style_zoom_bits == Some(zoom_bits) {
            return self.layer_state_digest;
        } else if trans_idle
            && !self.compiled.has_zoom_dependent_props
            && self
                .valid_zoom_interval
                .is_some_and(|(lo, hi)| style_zoom >= lo && style_zoom < hi)
        {
            self.last_style_zoom_bits = Some(zoom_bits);
            return self.layer_state_digest;
        }
        self.last_style_zoom_bits = Some(zoom_bits);
        self.last_transition_rev = trans_rev;
        self.valid_zoom_interval = self.compiled.zoom_interval_for(style_zoom);

        let digest = self
            .compiled
            .style_state_digest(style, style_zoom, transitions);
        self.layer_state_digest = digest;

        if !style_changed && self.last_digest == Some((style_rev, digest)) {
            return digest;
        }
        self.last_digest = Some((style_rev, digest));
        self.compiled.populate_sets(
            style,
            style_zoom,
            transitions,
            StyleSetsMut {
                pattern_layers: &mut self.pattern_layers,
                missing_image_layers: &mut self.missing_image_layers,
                elevation_extrusion_layers: &mut self.elevation_extrusion_layers,
                translucent_extrusion_layers: &mut self.translucent_extrusion_layers,
                unclipped_3d_layers: &mut self.unclipped_3d_layers,
                unclipped_fine_first_layers: &mut self.unclipped_fine_first_layers,
                overlay_line_layers: &mut self.overlay_line_layers,
                zero_opacity_layers: &mut self.zero_opacity_layers,
                drapeable_layers: &mut self.drapeable_layers,
                extrusion_handoff_fill_layers: &mut self.extrusion_handoff_fill_layers,
                source_maxzoom_by_layer: &mut self.source_maxzoom_by_layer,
                has_visible_heatmap: &mut self.has_visible_heatmap,
            },
        );
        digest
    }

    pub(super) fn try_replay_cached(
        &self,
        key: VectorPhaseCacheKey,
        mask_phase: &mut RenderPhase<TileMaskItem>,
        layer_phase: &mut RenderPhase<LayerItem>,
    ) -> bool {
        let Some(cached) = &self.cached_phases else {
            return false;
        };
        if cached.key != key {
            return false;
        }
        mask_phase.extend_from_slice(&cached.masks);
        layer_phase.extend_from_slice(&cached.layers);
        true
    }

    pub(super) fn store_cached_phases(
        &mut self,
        key: VectorPhaseCacheKey,
        mask_phase: &RenderPhase<TileMaskItem>,
        mask_start: usize,
        layer_phase: &RenderPhase<LayerItem>,
        layer_start: usize,
    ) {
        let mask_slice = mask_phase.as_ref().get(mask_start..).unwrap_or_default();
        let layer_slice = layer_phase.as_ref().get(layer_start..).unwrap_or_default();
        let cached = self.cached_phases.get_or_insert_default();
        cached.key = key;
        cached.masks.clear();
        cached.masks.extend_from_slice(mask_slice);
        cached.layers.clear();
        cached.layers.extend_from_slice(layer_slice);
    }
}

#[cfg(test)]
mod tests;
