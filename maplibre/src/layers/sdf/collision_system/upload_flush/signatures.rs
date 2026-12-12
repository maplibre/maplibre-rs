//! Visible symbol layer discovery and commutative content/terrain signatures for placement epochs.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use rustc_hash::{FxHashSet, FxHasher};

use crate::{
    coords::WorldTileCoords,
    render::eventually::{Eventually, Eventually::Initialized},
    sdf::{collision_grid::CollisionGrid, SymbolBufferPool, SymbolLayersDataComponent},
    style::layer::LayerPaint,
};

pub(in crate::layers::sdf::collision_system) type VisibleLayer<'a> = (
    u32,
    &'a crate::sdf::SymbolLayerData,
    &'a crate::style::layer::SymbolPaint,
);

pub(in crate::layers::sdf::collision_system) type EpochLayer<'a> = (
    u32,
    &'a crate::sdf::SymbolLayerData,
    &'a crate::style::layer::SymbolPaint,
    bool,
);

pub(in crate::layers::sdf::collision_system) struct EpochGroup {
    pub(in crate::layers::sdf::collision_system) style_layer_id: String,
    pub(in crate::layers::sdf::collision_system) layer_id: crate::style::StyleLayerId,
    pub(in crate::layers::sdf::collision_system) style_layer_idx: Option<usize>,
    pub(in crate::layers::sdf::collision_system) zoom_limits: [f64; 2],
    pub(in crate::layers::sdf::collision_system) in_zoom_range: bool,
    pub(in crate::layers::sdf::collision_system) perspective_density: bool,
    pub(in crate::layers::sdf::collision_system) camera_filter:
        Option<crate::style::filter::Filter>,
    pub(in crate::layers::sdf::collision_system) promote_id_key: Option<String>,
    pub(in crate::layers::sdf::collision_system) is_leader: bool,
    pub(in crate::layers::sdf::collision_system) leader_of: Option<String>,
    pub(in crate::layers::sdf::collision_system) coords: Vec<WorldTileCoords>,
    pub(in crate::layers::sdf::collision_system) pinned_allocations: Vec<u64>,
}

pub(in crate::layers::sdf::collision_system) fn build_epoch_groups(
    style: &crate::style::Style,
    layers: Vec<EpochLayer<'_>>,
) -> Vec<EpochGroup> {
    let mut raw_groups: Vec<(u32, String, bool, Vec<WorldTileCoords>)> = Vec::new();
    for (index, layer, _, in_zoom_range) in layers {
        match raw_groups.last_mut() {
            Some((last, id, last_in_range, coords))
                if *last == index
                    && *id == layer.style_layer_id
                    && *last_in_range == in_zoom_range =>
            {
                coords.push(layer.coords);
            }
            _ => raw_groups.push((
                index,
                layer.style_layer_id.clone(),
                in_zoom_range,
                vec![layer.coords],
            )),
        }
    }
    let leaders = style.cached_symbol_leaders(super::super::layer_pass::family::leaders);
    let layer_by_id = style.cached_layer_index_by_id();
    let present: FxHashSet<String> = raw_groups.iter().map(|(_, id, _, _)| id.clone()).collect();
    raw_groups
        .into_iter()
        .map(|(_, id, in_zoom_range, coords)| {
            let leader_of = leaders
                .get(&id)
                .filter(|leader| **leader != id && present.contains(*leader))
                .cloned();
            let is_leader = leaders.get(&id) == Some(&id);
            let style_layer_idx = layer_by_id.get(&id).copied();
            let style_layer = style_layer_idx.and_then(|idx| style.layers.get(idx));
            let zoom_limits = style_layer
                .map(|l| {
                    [
                        l.minzoom.filter(|&m| m > 0.0).unwrap_or(f64::NEG_INFINITY),
                        l.maxzoom.unwrap_or(24.0),
                    ]
                })
                .unwrap_or([f64::NEG_INFINITY, 24.0]);
            let perspective_density = style_layer
                .and_then(|l| l.metadata.as_ref()?.get("maplibre-rs:perspective-density"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let camera_filter = style_layer
                .and_then(|l| l.filter.as_ref())
                .and_then(|f| crate::style::filter::Filter::parse(f).ok())
                .filter(crate::style::filter::Filter::uses_camera_orientation);
            let promote_id_key = style_layer.and_then(|l| {
                let source = l.source.as_deref()?;
                let promote = match style.sources.get(source)? {
                    crate::style::source::Source::Vector(v) => v.promote_id.as_ref()?,
                    crate::style::source::Source::GeoJson(g) => g.promote_id.as_ref()?,
                    _ => return None,
                };
                promote
                    .property_for(l.source_layer.as_deref())
                    .map(str::to_owned)
            });
            let layer_id = crate::style::StyleLayerId::intern(&id);
            EpochGroup {
                style_layer_id: id,
                layer_id,
                style_layer_idx,
                zoom_limits,
                in_zoom_range,
                perspective_density,
                camera_filter,
                promote_id_key,
                is_leader,
                leader_of,
                coords,
                pinned_allocations: Vec::new(),
            }
        })
        .collect()
}

#[derive(Default)]
pub(in crate::layers::sdf::collision_system) struct SignatureCache {
    style_rev: Option<u64>,
    symbol_layer_indices: Vec<usize>,
    vis_band: Option<(u64, bool, f64, f64, u64)>,
    last_content_key: Option<(u64, u64, u64, u64, u64, u64)>,
    last_content_sig: u64,
}

impl SignatureCache {
    fn sync_style(&mut self, style: &crate::style::Style) {
        let rev = style.revision();
        if self.style_rev != Some(rev) {
            self.style_rev = Some(rev);
            self.symbol_layer_indices.clear();
            self.symbol_layer_indices.extend(
                style
                    .layers
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, l)| (l.type_ == "symbol").then_some(idx)),
            );
            self.vis_band = None;
            self.last_content_key = None;
        }
    }

    fn visible_hash(&mut self, style: &crate::style::Style, zoom: f64, pitch_rad: f64) -> u64 {
        let rev = style.revision();
        let pitched = pitch_rad > 0.175;
        if let Some((cached_rev, cached_pitched, lo, hi, vis_hash)) = self.vis_band
            && cached_rev == rev
            && cached_pitched == pitched
            && zoom >= lo
            && zoom < hi
        {
            return vis_hash;
        }
        let mut vis_h = FxHasher::default();
        self.symbol_layer_indices.len().hash(&mut vis_h);
        let mut band_lo = f64::NEG_INFINITY;
        let mut band_hi = f64::INFINITY;
        for &idx in &self.symbol_layer_indices {
            let Some(layer) = style.layers.get(idx) else {
                continue;
            };
            if let Some(minzoom) = layer.minzoom
                && minzoom > 0.0
            {
                let eff_min = if pitched && layer.is_perspective_density() {
                    minzoom - 1.6
                } else {
                    minzoom
                };
                if zoom >= eff_min {
                    band_lo = band_lo.max(eff_min);
                } else {
                    band_hi = band_hi.min(eff_min);
                }
            }
            if let Some(maxzoom) = layer.maxzoom {
                if zoom < maxzoom {
                    band_hi = band_hi.min(maxzoom);
                } else {
                    band_lo = band_lo.max(maxzoom);
                }
            }
            if layer.symbol_visible_at(zoom, pitch_rad) {
                idx.hash(&mut vis_h);
            }
        }
        let vis_hash = vis_h.finish();
        self.vis_band = Some((rev, pitched, band_lo, band_hi, vis_hash));
        vis_hash
    }

    fn content_key(
        &mut self,
        world: &crate::tcs::world::World,
        style: &crate::style::Style,
        (zoom, pitch_rad): (f64, f64),
        seen: &FxHashSet<WorldTileCoords>,
    ) -> (u64, u64, u64, u64, u64, u64) {
        let vis_hash = self.visible_hash(style, zoom, pitch_rad);
        let mut seen_acc = seen.len() as u64;
        let mut content_acc = 0_u64;
        for &coords in seen {
            let mut h = FxHasher::default();
            coords.hash(&mut h);
            let tile_hash = h.finish();
            seen_acc = seen_acc.wrapping_add(tile_hash);
            let rev = world.tiles.tile_content_rev(coords).unwrap_or(0);
            content_acc =
                content_acc.wrapping_add(tile_hash ^ rev.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
        let pool_rev = match world.resources.get::<Eventually<SymbolBufferPool>>() {
            Some(Initialized(pool)) => pool.revision(),
            _ => 0,
        };
        let sym_trans_rev = world
            .resources
            .get::<crate::style::paint_transitions::PaintTransitionState>()
            .map_or(
                0,
                crate::style::paint_transitions::PaintTransitionState::symbol_revision,
            );
        (
            style.revision(),
            vis_hash,
            seen_acc,
            pool_rev,
            content_acc,
            sym_trans_rev,
        )
    }

    pub(in crate::layers::sdf::collision_system) fn resolve_content_sig(
        &mut self,
        world: &crate::tcs::world::World,
        style: &crate::style::Style,
        (zoom, pitch_rad): (f64, f64),
        seen: &FxHashSet<WorldTileCoords>,
    ) -> (u64, u64) {
        self.sync_style(style);
        let key = self.content_key(world, style, (zoom, pitch_rad), seen);
        if self.last_content_key == Some(key) {
            return (self.last_content_sig, key.1);
        }
        let sig = content_signature_for_seen(world, style, (zoom, pitch_rad), seen)
            ^ key.5.rotate_left(17);
        self.last_content_key = Some(key);
        self.last_content_sig = sig;
        (sig, key.1)
    }
}

pub(in crate::layers::sdf::collision_system) fn epoch_layers<'a>(
    world: &'a crate::tcs::world::World,
    style: &'a crate::style::Style,
    (zoom, pitch_rad): (f64, f64),
    seen: &FxHashSet<WorldTileCoords>,
    history: &super::super::temporal::PlacementHistory,
    uploaded: &rustc_hash::FxHashMap<
        (WorldTileCoords, crate::style::StyleLayerId),
        super::super::upload_diff::CachedBucketMetadata,
    >,
    allow_fade_out: bool,
) -> Vec<EpochLayer<'a>> {
    if seen.is_empty() {
        return Vec::new();
    }
    let layer_by_id = style.cached_layer_index_by_id();
    let now_ms = history.clock_ms();
    let fade_duration_ms = history.fade_duration_ms();
    let mut layers = Vec::new();
    for coords in seen {
        if let Some(component) = world.tiles.query::<&SymbolLayersDataComponent>(*coords) {
            for layer in &component.layers {
                let Some(&idx) = layer_by_id.get(layer.style_layer_id.as_str()) else {
                    continue;
                };
                let Some(style_layer) = style.layers.get(idx) else {
                    continue;
                };
                let Some(LayerPaint::Symbol(paint)) = &style_layer.paint else {
                    continue;
                };
                if style_layer.is_hidden() {
                    continue;
                }
                if style_layer.symbol_visible_at(zoom, pitch_rad) {
                    layers.push((style_layer.index, layer, paint, true));
                } else if allow_fade_out {
                    let layer_id = style_layer.layer_id();
                    let still_active = history.tile_has_active_state(layer_id, *coords)
                        || uploaded
                            .get(&(*coords, layer_id))
                            .is_some_and(|c| c.is_active_at(now_ms, fade_duration_ms));
                    if still_active {
                        layers.push((style_layer.index, layer, paint, false));
                    }
                }
            }
        }
    }
    layers
}

pub(in crate::layers::sdf::collision_system) fn visible_layers<'a>(
    world: &'a crate::tcs::world::World,
    style: &'a crate::style::Style,
    (zoom, pitch_rad): (f64, f64),
    seen: &FxHashSet<WorldTileCoords>,
) -> Vec<VisibleLayer<'a>> {
    if seen.is_empty() {
        return Vec::new();
    }
    let layer_by_id = style.cached_layer_index_by_id();
    let mut layers = Vec::new();
    for coords in seen {
        if let Some(component) = world.tiles.query::<&SymbolLayersDataComponent>(*coords) {
            for layer in &component.layers {
                let Some(&idx) = layer_by_id.get(layer.style_layer_id.as_str()) else {
                    continue;
                };
                let Some(style_layer) = style.layers.get(idx) else {
                    continue;
                };
                if let Some(LayerPaint::Symbol(paint)) = &style_layer.paint {
                    if style_layer.symbol_visible_at(zoom, pitch_rad) {
                        layers.push((style_layer.index, layer, paint));
                    }
                }
            }
        }
    }
    layers
}

pub(in crate::layers::sdf::collision_system) fn content_signature_for_seen(
    world: &crate::tcs::world::World,
    style: &crate::style::Style,
    (zoom, pitch_rad): (f64, f64),
    seen: &FxHashSet<WorldTileCoords>,
) -> u64 {
    if seen.is_empty() {
        return 0;
    }
    let layer_by_id = style.cached_layer_index_by_id();
    let pool = match world.resources.get::<Eventually<SymbolBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    let mut acc = 0_u64;
    for coords in seen {
        let Some(component) = world.tiles.query::<&SymbolLayersDataComponent>(*coords) else {
            continue;
        };
        for layer in &component.layers {
            let Some(&idx) = layer_by_id.get(layer.style_layer_id.as_str()) else {
                continue;
            };
            let Some(style_layer) = style.layers.get(idx) else {
                continue;
            };
            if !matches!(style_layer.paint, Some(LayerPaint::Symbol(_)))
                || !style_layer.symbol_visible_at(zoom, pitch_rad)
            {
                continue;
            }
            acc = acc.wrapping_add(hash_layer_entry(pool, style_layer.index, layer));
        }
    }
    acc
}

fn hash_layer_entry(
    pool: Option<&SymbolBufferPool>,
    index: u32,
    layer: &crate::sdf::SymbolLayerData,
) -> u64 {
    let rev = pool.and_then(|pool| {
        pool.as_ref()
            .get_layers(layer.coords)?
            .iter()
            .find(|entry| entry.style_layer.id == layer.style_layer_id)
            .map(|entry| entry.content_revision())
    });
    let mut h = FxHasher::default();
    layer.coords.hash(&mut h);
    layer.style_layer_id.hash(&mut h);
    index.hash(&mut h);
    rev.hash(&mut h);
    layer.features.len().hash(&mut h);
    layer.buffer.symbol_index_count().hash(&mut h);
    layer
        .atlas
        .as_ref()
        .map_or(0_usize, |atlas| Arc::as_ptr(atlas) as usize)
        .hash(&mut h);
    // Pure wrapping addition over 64-bit hashes is strictly commutative, independent of
    // tile iteration order.
    h.finish()
}

pub(in crate::layers::sdf::collision_system) fn terrain_signature(
    world: &crate::tcs::world::World,
) -> u64 {
    let Some(coverage) = world
        .resources
        .get::<crate::terrain::coverage::TerrainCoverageIndex>()
    else {
        return 0;
    };
    let mut acc = coverage.exaggeration().to_bits()
        ^ coverage.min_elevation().to_bits().rotate_left(13)
        ^ coverage.max_elevation().to_bits().rotate_left(29);
    for coords in coverage.rendered_tiles() {
        let mut h = FxHasher::default();
        coords.hash(&mut h);
        coverage.loaded_dem_for(coords).hash(&mut h);
        acc = acc.wrapping_add(h.finish());
    }
    acc
}

/// Populates an existing collision grid with the host's screen-space obstacles, reusing backing storage.
pub(in crate::layers::sdf::collision_system) fn populate_obstructed_grid(
    grid: &mut CollisionGrid,
    width: f64,
    height: f64,
    obstacles: Option<&crate::sdf::obstacles::LabelObstacles>,
) {
    grid.reset(width, height);
    for &rect in obstacles.map_or(&[][..], crate::sdf::obstacles::LabelObstacles::boxes) {
        grid.insert_as(rect, false);
    }
}

/// The collision grid of a `width` by `height` view, holding the host's obstacles before any
/// label, so labels are placed around them.
#[cfg(test)]
pub(in crate::layers::sdf::collision_system) fn obstructed_grid(
    width: f64,
    height: f64,
    obstacles: Option<&crate::sdf::obstacles::LabelObstacles>,
) -> CollisionGrid {
    let mut grid = CollisionGrid::new(width, height);
    populate_obstructed_grid(&mut grid, width, height, obstacles);
    grid
}

/// Returns `true` when the main pass or a custom graph node writes non-zero scene depth that
/// symbol anchors must test against via `symbol_depth.copy`.
pub(in crate::layers::sdf::collision_system) fn has_symbol_depth_occluders(
    world: &crate::tcs::world::World,
    render_graph: &crate::render::graph::RenderGraph,
    pitch: f64,
) -> bool {
    use crate::render::render_phase::{LayerItem, RenderPhase};
    if render_graph.has_custom_scene_depth_writers() {
        return true;
    }
    if world
        .resources
        .get::<crate::render::ground::FrameGround>()
        .is_some_and(|ground| ground.0.is_some())
    {
        return true;
    }
    if world
        .resources
        .get::<crate::terrain::TerrainFrame>()
        .is_some_and(|terrain| terrain.active)
    {
        return true;
    }
    let flat_view = pitch.abs() < 1e-4;
    world
        .resources
        .get::<RenderPhase<LayerItem>>()
        .is_some_and(|layers| layers.has_depth_occluders(flat_view))
}
