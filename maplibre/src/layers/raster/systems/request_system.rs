//! Requests tiles which are currently in view

mod memo;
mod tile_cache;

use std::{borrow::Cow, marker::PhantomData, rc::Rc};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    context::MapContext,
    coords::WorldTileCoords,
    environment::Environment,
    io::{
        apc::{AsyncProcedureCall, Input, ProcedureTag},
        frame_style::FrameStyle,
        tile_backpressure::request_budget,
        tile_retry::{self, RequestKind},
        tile_sources::{missing_tile_fallback, RasterSourceId},
    },
    kernel::Kernel,
    raster::{transferables::RasterTransferables, RasterLayersDataComponent},
    render::{eye_covering::raster_source_regions, view_state::ViewStatePadding},
    schedule::system::{System, SystemError, SystemResult},
    style::Style,
};

pub struct RequestSystem<E: Environment, T: RasterTransferables> {
    kernel: Rc<Kernel<E>>,
    memo: memo::RasterRequestMemo,
    acc: WantedTilesAcc,
    requested_scratch: FxHashSet<WorldTileCoords>,
    phantom_t: PhantomData<T>,
}

impl<E: Environment, T: RasterTransferables> RequestSystem<E, T> {
    pub fn new(kernel: &Rc<Kernel<E>>) -> Self {
        Self {
            kernel: kernel.clone(),
            memo: memo::RasterRequestMemo::default(),
            acc: WantedTilesAcc::default(),
            requested_scratch: FxHashSet::default(),
            phantom_t: Default::default(),
        }
    }
}

impl<E: Environment, T: RasterTransferables> System for RequestSystem<E, T> {
    fn name(&self) -> Cow<'static, str> {
        "raster_request".into()
    }

    fn run(
        &mut self,
        MapContext {
            style,
            view_state,
            world,
            renderer,
        }: &mut MapContext,
    ) -> SystemResult {
        tile_retry::stop_cancelled(world, self.kernel.apc());
        let (has_raster_layers, sources_empty) = self.memo.sync_style(style);
        if !has_raster_layers || sources_empty {
            crate::io::tile_backpressure::set_raster_deferred(world, false);
            self.memo.invalidate();
            return Ok(());
        }
        let multi = world
            .resources
            .get::<crate::render::eye_covering::MultiViewExtractCovering>()
            .filter(|m| m.active)
            .cloned();
        let tight_padding = renderer.settings.tight_tile_requests
            || (cfg!(target_arch = "wasm32")
                && (!view_state.has_external_view() || view_state.request_overscan() <= 1.0));
        let memo_key = memo::RasterRequestMemo::build_key(
            world,
            style,
            view_state,
            tight_padding,
            multi.as_ref(),
        );
        if memo_key
            .as_ref()
            .is_some_and(|key| self.memo.try_reuse(world, key))
        {
            return Ok(());
        }
        crate::io::tile_backpressure::set_raster_deferred(world, false);
        let all_sources = self.memo.cached_sources();
        let stand_ins = drape_stand_ins(style, view_state, world);
        let fresh_regions = if let Some(multi) = &multi {
            self.dispatch_wanted(
                style,
                world,
                &all_sources,
                &multi.raster_regions,
                stand_ins,
                Some(multi),
            );
            None
        } else {
            let resolved = resolve_regions(style, view_state, world, tight_padding)?;
            self.dispatch_wanted(style, world, &all_sources, &resolved.0, stand_ins, None);
            Some(resolved)
        };
        if let Some(memo_key) = memo_key {
            self.memo.record(memo_key, world.tiles.len(), fresh_regions);
        }
        Ok(())
    }
}

fn resolve_regions(
    style: &Style,
    view_state: &crate::render::view_state::ViewState,
    world: &mut crate::tcs::world::World,
    tight_padding: bool,
) -> Result<memo::CachedRasterRegions, SystemError> {
    let request_padding = if tight_padding {
        ViewStatePadding::Tight
    } else {
        ViewStatePadding::Loose
    };
    let computed = raster_source_regions(style, view_state, world, request_padding)?;
    let host_frame = crate::render::frame_signals::host_frame_in_progress(world);
    let terrain_key = crate::render::eye_covering::terrain_index_key(world);
    let cache = world
        .resources
        .get_or_init_mut::<crate::render::eye_covering::FrameLooseCovering>();
    if cache.host_frame != host_frame {
        *cache = crate::render::eye_covering::FrameLooseCovering::for_host_frame(host_frame);
    }
    cache.raster_regions = Some((computed.clone(), request_padding, terrain_key));
    Ok((computed, request_padding, terrain_key))
}

fn pending_sources_for_coord<'a>(
    world: &crate::tcs::world::World,
    coords: WorldTileCoords,
    target_sources: &'a [RasterSourceId],
    retry_due: bool,
) -> Vec<&'a RasterSourceId> {
    target_sources
        .iter()
        .filter(|source| {
            !source_ready_at(world, source, coords)
                || (retry_due && tile_retry::source_pending_refresh(world, coords, source.name()))
        })
        .collect()
}

impl<E: Environment, T: RasterTransferables> RequestSystem<E, T> {
    fn dispatch_wanted(
        &mut self,
        style: &Style,
        world: &mut crate::tcs::world::World,
        all_sources: &[RasterSourceId],
        regions: &[(RasterSourceId, Vec<WorldTileCoords>)],
        stand_ins: Vec<WorldTileCoords>,
        multi: Option<&crate::render::eye_covering::MultiViewExtractCovering>,
    ) {
        let mut requested = std::mem::take(&mut self.requested_scratch);
        requested.clear();
        let mut budget = request_budget(world);
        let mut acc = std::mem::take(&mut self.acc);
        wanted_tiles_with_sources_into(
            &mut acc,
            regions,
            stand_ins,
            style,
            world,
            style.cached_has_media_sources(),
        );
        let mut deferred = false;
        let mut frame_style = FrameStyle::new(style);
        let wanted = std::mem::take(&mut acc.wanted);
        for &coords in &wanted {
            if !requested.insert(coords) {
                continue;
            }
            let retry_due = tile_retry::due(world, coords, RequestKind::Raster);
            if tile_retry::waiting(world, coords, RequestKind::Raster) && !retry_due {
                continue;
            }
            let target_sources = acc
                .sources_by_coord
                .get(&coords)
                .map_or(all_sources, Vec::as_slice);
            let pending_sources =
                pending_sources_for_coord(world, coords, target_sources, retry_due);
            if pending_sources.is_empty() {
                if retry_due {
                    drop(tile_retry::take_refresh_sources(world, coords));
                    tile_retry::clear_due(world, coords, RequestKind::Raster);
                }
                continue;
            }
            if budget == 0 {
                deferred = true;
                continue;
            }
            budget -= 1;
            let _ = retry_due
                .then(|| tile_retry::take_refresh_sources(world, coords))
                .flatten();
            let only_sources = (pending_sources.len() != all_sources.len())
                .then(|| {
                    pending_sources
                        .iter()
                        .map(|s| s.name().map(str::to_owned))
                        .collect::<Option<Vec<String>>>()
                })
                .flatten();
            if let Err(error) = self.request(coords, only_sources.clone(), &mut frame_style, world)
            {
                tracing::warn!(%error, "tile request rejected; it is requested again after a backoff");
                tile_retry::rejected(world, coords, RequestKind::Raster, only_sources.as_deref());
            }
        }
        acc.wanted = wanted;
        self.acc = acc;
        crate::io::tile_backpressure::set_raster_deferred(world, deferred);
        if let Some(multi) = multi {
            requested.extend(multi.skipped_wanted_raster.iter().copied());
        }
        tile_retry::want(world, RequestKind::Raster, &requested);
        self.requested_scratch = requested;
    }
    fn request(
        &self,
        coords: crate::coords::WorldTileCoords,
        only_sources: Option<Vec<String>>,
        style: &mut FrameStyle,
        world: &mut crate::tcs::world::World,
    ) -> SystemResult {
        let exists = world
            .tiles
            .query::<&RasterLayersDataComponent>(coords)
            .is_some();
        let attempt = tile_retry::next_attempt(world);
        let Some(mut tile) = world.tiles.spawn_mut(coords) else {
            return Err(SystemError::InvalidTile { coords });
        };
        let mut input = Input::new(coords, style.worker_snapshot(), attempt);
        input.only_sources = only_sources;
        self.kernel
            .apc()
            .call_tagged(
                ProcedureTag::FetchRaster,
                input,
                fetch_raster_apc::<E::OffscreenKernelEnvironment, T, _>,
            )
            .map_err(|source| SystemError::TileRequest {
                kind: "raster",
                coords,
                source,
            })?;
        if !exists {
            tile.insert(RasterLayersDataComponent::default());
        }
        tile_retry::started(world, coords, RequestKind::Raster, attempt, None);
        tracing::debug!(%coords, "raster tile request accepted");
        Ok(())
    }
}

pub(super) fn source_ready_at(
    world: &crate::tcs::world::World,
    source: &RasterSourceId,
    coords: WorldTileCoords,
) -> bool {
    if world
        .tiles
        .query::<&crate::terrain::DemLayersComponent>(coords)
        .is_some_and(|component| component.contains(source))
    {
        return true;
    }
    let Some(component) = world.tiles.query::<&RasterLayersDataComponent>(coords) else {
        return false;
    };
    let Some(layer) = component.layers.iter().find(|l| l.source() == source) else {
        return false;
    };
    match layer {
        crate::raster::RasterLayerData::Missing(_) | crate::raster::RasterLayerData::Empty(_) => {
            true
        }
        crate::raster::RasterLayerData::Available(avail) if !avail.image.is_empty() => true,
        crate::raster::RasterLayerData::Available(_) => match world
            .resources
            .get::<crate::render::eventually::Eventually<
            crate::raster::resource::RasterResources,
        >>() {
            Some(crate::render::eventually::Eventually::Initialized(resources))
                if resources.draws(source) =>
            {
                resources.get_bound_texture(source, &coords).is_some()
            }
            _ => true,
        },
    }
}

fn record_wanted_source(
    map: &mut FxHashMap<WorldTileCoords, Vec<RasterSourceId>>,
    coords: WorldTileCoords,
    source: &RasterSourceId,
) {
    let list = map.entry(coords).or_default();
    if !list.contains(source) {
        list.push(source.clone());
    }
}

/// The terrain tiles whose coarse stand-ins are queued first whenever terrain is active,
/// ensuring both nadir and pitched views always hold full imagery while fine detail streams in.
fn drape_stand_ins(
    style: &Style,
    _view_state: &crate::render::view_state::ViewState,
    world: &crate::tcs::world::World,
) -> Vec<WorldTileCoords> {
    if style.terrain.is_none() {
        return Vec::new();
    }
    world
        .resources
        .get::<crate::terrain::request_system::DrapeRequests>()
        .map(|requests| requests.0.clone())
        .unwrap_or_default()
}

/// The tile of a source that fills a terrain tile by itself: the tile at its coordinates, or
/// its ancestor at the deepest level the source serves.
fn stand_in_tile(target: WorldTileCoords, minzoom: u8, maxzoom: u8) -> Option<WorldTileCoords> {
    if u8::from(target.z) < minzoom {
        return None;
    }
    let mut current = target;
    while u8::from(current.z) > maxzoom {
        current = current.get_parent()?;
    }
    Some(current)
}

/// The tiles to request, most urgent first.
///
/// An eye in flight keeps wanting new tiles near it, and a terrain tile's drape has nothing of
/// its own to show until a tile covering all of it has loaded. Each of `drape_targets` is
/// therefore requested from every source before any finer tile, so the ground out to the
/// horizon holds imagery while the detail streams in behind it.
#[cfg(test)]
fn wanted_tiles(
    regions: Vec<(RasterSourceId, Vec<WorldTileCoords>)>,
    drape_targets: Vec<WorldTileCoords>,
    style: &crate::style::Style,
    world: &crate::tcs::world::World,
) -> Vec<WorldTileCoords> {
    let mut acc = memo::WantedTilesAcc::default();
    wanted_tiles_with_sources_into(&mut acc, &regions, drape_targets, style, world, false);
    acc.wanted
}

use memo::WantedTilesAcc;

type RasterBounds = Option<(f64, f64, f64, f64)>;
type SourceTileConstraints = (u8, RasterBounds, u8);
type WantedTileFilter = (u8, RasterBounds, bool);

fn source_tile_constraints(
    source: &RasterSourceId,
    style: &crate::style::Style,
) -> SourceTileConstraints {
    let minzoom = match source.name().and_then(|name| style.sources.get(name)) {
        Some(crate::style::source::Source::Raster(source)) => source.minzoom,
        Some(crate::style::source::Source::RasterDem(source)) => source.minzoom,
        _ => None,
    }
    .unwrap_or(0);
    let bounds = match source.name().and_then(|name| style.sources.get(name)) {
        Some(crate::style::source::Source::Raster(source)) => source.bounds,
        Some(crate::style::source::Source::Image(image)) => memo::image_bounds(image),
        _ => None,
    };
    let maxzoom = match source.name().and_then(|name| style.sources.get(name)) {
        Some(crate::style::source::Source::Raster(source)) => source.maxzoom,
        Some(crate::style::source::Source::RasterDem(source)) => source.maxzoom,
        _ => None,
    }
    .unwrap_or(u8::MAX);
    (minzoom, bounds, maxzoom)
}

fn push_source_wanted_tile(
    acc: &mut WantedTilesAcc,
    source: &RasterSourceId,
    coords: WorldTileCoords,
    (minzoom, bounds, is_terrain): WantedTileFilter,
    world: &crate::tcs::world::World,
) {
    // Tiles outside the source's declared bounds are never requested.
    if bounds.is_some_and(|bounds| !crate::io::tile_sources::tile_in_bounds(coords, bounds)) {
        return;
    }
    if let Some(ancestor) = memo::coarse_raster_ancestor(coords, minzoom) {
        if acc.seen_coarse.insert(ancestor) {
            acc.coarse_ancestors.push(ancestor);
        }
        let needs_coarse = !source_ready_at(world, source, coords)
            && (is_terrain || !memo::has_ready_raster_ancestor(world, source, coords, minzoom));
        if needs_coarse {
            acc.needed_coarse.insert(ancestor);
            record_wanted_source(&mut acc.sources_by_coord, ancestor, source);
        }
    }
    record_wanted_source(&mut acc.sources_by_coord, coords, source);
    acc.wanted.push(coords);
    if let Some(parent) = missing_tile_fallback(coords, minzoom, |coords| {
        world
            .tiles
            .query::<&RasterLayersDataComponent>(coords)
            .is_some_and(|component| component.source_is_missing(source))
    }) {
        record_wanted_source(&mut acc.sources_by_coord, parent, source);
        acc.wanted.push(parent);
    }
}

fn wanted_tiles_with_sources_into(
    acc: &mut WantedTilesAcc,
    regions: &[(RasterSourceId, Vec<WorldTileCoords>)],
    drape_targets: Vec<WorldTileCoords>,
    style: &crate::style::Style,
    world: &crate::tcs::world::World,
    skip_media: bool,
) {
    acc.reset();
    let is_terrain = style.terrain.is_some();
    let active: Vec<_> = regions
        .iter()
        .filter(|(source, _)| {
            !skip_media || !crate::raster::media_source::is_media_source(style, source.name())
        })
        .map(|(source, tiles)| {
            (
                source,
                tiles.as_slice(),
                source_tile_constraints(source, style),
            )
        })
        .collect();
    for target in &drape_targets {
        for &(source, tiles, (minzoom, bounds, maxzoom)) in &active {
            if tiles.is_empty() {
                continue;
            }
            if let Some(coords) = stand_in_tile(*target, minzoom, maxzoom)
                && !memo::has_complete_ready_descendants(world, source, coords, 2)
                && bounds.is_none_or(|b| crate::io::tile_sources::tile_in_bounds(coords, b))
            {
                record_wanted_source(&mut acc.sources_by_coord, coords, source);
                if acc.seen_stand_ins.insert(coords) {
                    acc.stand_ins.push(coords);
                }
            }
        }
    }
    let max_len = active
        .iter()
        .map(|(_, tiles, _)| tiles.len())
        .max()
        .unwrap_or(0);
    for rank in 0..max_len {
        for &(source, tiles, (minzoom, bounds, _)) in &active {
            let Some(&coords) = tiles.get(rank) else {
                continue;
            };
            push_source_wanted_tile(acc, source, coords, (minzoom, bounds, is_terrain), world);
        }
    }
    memo::finalize_wanted_order(acc);
}

mod fetch;
pub use fetch::fetch_raster_apc;

#[cfg(test)]
mod tests;
