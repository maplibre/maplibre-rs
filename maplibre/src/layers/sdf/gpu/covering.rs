//! Keeps symbol tiles until replacement glyphs and GPU geometry are ready.
use rustc_hash::FxHashSet as HashSet;

use crate::{
    coords::WorldTileCoords,
    io::tile_sources::TileKind,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        shaders::SymbolTileUniform,
        tile_view_pattern::{HasTile, WgpuTileViewPattern},
        view_state::ViewState,
    },
    sdf::{SymbolBufferPool, SymbolLayersDataComponent, SymbolPipeline},
    style::Style,
    tcs::world::World,
};

type SelectionKey = (u64, u64, u64, u64, u64, (u64, u64), usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CoveringViewKey {
    pure_globe: bool,
    gpu_vp_bits: Option<[[u64; 4]; 4]>,
    zoom_bits: u64,
    style_zoom_bits: u64,
    viewport_bits: (u64, u64),
}

fn is_pure_globe(style: &Style, view: &ViewState) -> bool {
    style
        .projection
        .as_ref()
        .is_some_and(|spec| spec.projection_type.globe_transition(view.zoom().value()) >= 1.0)
}

impl CoveringViewKey {
    fn of(view: &ViewState, gpu_vp: Option<&crate::render::camera::ViewProjection>) -> Self {
        let gpu_vp_bits = gpu_vp.map(|vp| {
            let m: [[f64; 4]; 4] = vp.0.into();
            m.map(|col| col.map(f64::to_bits))
        });
        Self {
            pure_globe: gpu_vp.is_none(),
            gpu_vp_bits,
            zoom_bits: view.zoom().value().to_bits(),
            style_zoom_bits: view.style_zoom().value().to_bits(),
            viewport_bits: (view.width().to_bits(), view.height().to_bits()),
        }
    }
}

pub(crate) struct SymbolCovering {
    pub tiles: Vec<WorldTileCoords>,
    pub held_tiles: Vec<WorldTileCoords>,
    pub buffer: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub slot_stride: u32,
    selection_key: Option<SelectionKey>,
    last_upload_view: Option<CoveringViewKey>,
    uniform_bytes_scratch: Vec<u8>,
    last_uploaded_bytes: Vec<u8>,
    pub(in crate::layers::sdf) tiles_version: u64,
    pub(in crate::layers::sdf) phase_key: Option<(u64, u64, u64, u64, u64, u64)>,
    pub(in crate::layers::sdf) queue_scratch: Vec<crate::render::render_phase::TranslucentItem>,
    visible_key: Option<(u64, bool, f64, f64)>,
    pub(in crate::layers::sdf) visible_hash: u64,
    visible_ids: Vec<crate::style::StyleLayerId>,
}

impl SymbolCovering {
    #[inline]
    pub(in crate::layers::sdf) fn visible_layer_ids(&self) -> &[crate::style::StyleLayerId] {
        &self.visible_ids
    }
}

impl Drop for SymbolCovering {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

pub(in crate::layers::sdf) fn targets(world: &World) -> Vec<WorldTileCoords> {
    let mut seen = HashSet::default();
    let mut targets = Vec::new();
    if let Some(Initialized(pattern)) = world.resources.get::<Eventually<WgpuTileViewPattern>>() {
        for tile in pattern.iter() {
            tile.render_kind(TileKind::Vector, |shape| {
                if seen.insert(shape.coords()) {
                    targets.push(shape.coords());
                }
            });
        }
    }
    targets
}

pub(in crate::layers::sdf) fn upload_tiles(world: &World) -> Vec<WorldTileCoords> {
    let mut tiles = world
        .resources
        .get::<SymbolCovering>()
        .map(|covering| {
            covering
                .tiles
                .iter()
                .chain(covering.held_tiles.iter())
                .copied()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut seen: HashSet<_> = tiles.iter().copied().collect();
    for target in targets(world) {
        if seen.insert(target) {
            tiles.push(target);
        }
        let mut current = target;
        while let Some(parent) = current.get_parent() {
            current = parent;
            if world
                .tiles
                .query::<&SymbolLayersDataComponent>(parent)
                .is_some_and(|symbols| !symbols.pending_assets)
            {
                if seen.insert(parent) {
                    tiles.push(parent);
                }
                break;
            }
        }
    }
    tiles
}

pub(crate) mod held;
mod select;
mod uniforms;
mod visible;
pub(crate) use held::PlacedSymbolTiles;
#[cfg(test)]
pub(in crate::layers::sdf) use select::select;
use select::select_with_status;
use uniforms::{pack_tile_uniforms, uniform_slot_stride};
use visible::{compute_visible_symbols, sync_visible_symbols, visible_key_matches};

fn ready(
    world: &World,
    visible_layers: &[crate::style::StyleLayerId],
    coords: WorldTileCoords,
) -> bool {
    let Some(symbols) = world.tiles.query::<&SymbolLayersDataComponent>(coords) else {
        return false;
    };
    if symbols.pending_assets {
        return false;
    }
    let keep_symbols = world
        .tiles
        .query::<&crate::sdf::SymbolLayerReplacements>(coords)
        .is_some_and(|rep| rep.keep_symbols);
    if !keep_symbols
        && symbols.uploaded_stamp.is_none()
        && world
            .resources
            .get::<crate::render::tile_view_pattern::ViewTileSources>()
            .is_some_and(|sources| {
                sources
                    .of_kind(TileKind::Vector)
                    .is_in_flight(coords, world)
            })
    {
        return false;
    }
    if world
        .tiles
        .query::<&crate::sdf::SymbolLayerReplacements>(coords)
        .is_some_and(|rep| !rep.keep_symbols && !rep.symbols.is_empty())
    {
        return false;
    }
    let Some(Initialized(pool)) = world.resources.get::<Eventually<SymbolBufferPool>>() else {
        return false;
    };
    let loaded = pool.as_ref().get_layers(coords);
    symbols.layers.iter().all(|layer| {
        let style_id = crate::style::StyleLayerId::intern(&layer.style_layer_id);
        !visible_layers.contains(&style_id)
            || layer.buffer.usable_indices == 0
            || !layer.buffer.has_symbol_indices()
            || loaded.is_some_and(|entries| entries.iter().any(|e| e.style_layer_id == style_id))
    })
}

pub(in crate::layers::sdf) fn update(
    world: &mut World,
    style: &Style,
    view: &ViewState,
    device: &wgpu::Device,
    queue: &crate::render::upload_queue::UploadQueue,
) {
    let style_zoom = view.style_zoom().value();
    let pitch_rad = view.camera().get_pitch().0;
    let vis_hash = sync_visible_symbols(world, style, style_zoom, pitch_rad);
    let key = covering_selection_key(world, style, vis_hash);
    let can_reuse = crate::render::eye_covering::EyeInFrame::reuses_content(world)
        || world
            .resources
            .get::<SymbolCovering>()
            .is_some_and(|c| c.selection_key == Some(key));
    if can_reuse {
        refresh_reused_covering(world, style, view, queue);
        return;
    }
    let prev_candidates: Vec<WorldTileCoords> = world
        .resources
        .get::<SymbolCovering>()
        .map(|c| c.tiles.iter().chain(c.held_tiles.iter()).copied().collect())
        .unwrap_or_default();
    let pitched = pitch_rad > 0.175;
    let visible_layers = world
        .resources
        .get_mut::<SymbolCovering>()
        .filter(|c| visible_key_matches(c.visible_key, style.revision(), pitched, style_zoom))
        .map_or_else(
            || compute_visible_symbols(style, style_zoom, pitch_rad).1,
            |c| std::mem::take(&mut c.visible_ids),
        );
    let (tiles, held_tiles) = select_tiles_and_held(world, &visible_layers, &prev_candidates);
    if let Some(covering) = world.resources.get_mut::<SymbolCovering>()
        && covering.visible_ids.is_empty()
    {
        covering.visible_ids = visible_layers;
    }
    if tiles.is_empty() {
        if let Some(covering) = world.resources.get_mut::<SymbolCovering>() {
            if !covering.tiles.is_empty() || !covering.held_tiles.is_empty() {
                covering.tiles.clear();
                covering.held_tiles.clear();
                covering.tiles_version = covering.tiles_version.wrapping_add(1);
                covering.phase_key = None;
            }
            covering.selection_key = Some(key);
            covering.last_upload_view = None;
        }
        return;
    }
    upload_covering_tiles(
        world,
        style,
        view,
        device,
        queue,
        (tiles, held_tiles),
        Some(key),
    );
}

fn select_tiles_and_held(
    world: &World,
    visible_layers: &[crate::style::StyleLayerId],
    prev_candidates: &[WorldTileCoords],
) -> (Vec<WorldTileCoords>, Vec<WorldTileCoords>) {
    let (tiles, _) = select_with_status(
        &targets(world),
        |coords| ready(world, visible_layers, coords),
        |coords, depth| {
            world
                .tiles
                .pyramid_of::<SymbolLayersDataComponent>()
                .has_descendants(coords, depth)
        },
    );
    let pool = match world.resources.get::<Eventually<SymbolBufferPool>>() {
        Some(Initialized(pool)) => Some(pool),
        _ => None,
    };
    let placed = world.resources.get::<PlacedSymbolTiles>();
    let held_tiles = held::select_held_tiles(pool, visible_layers, placed, &tiles, prev_candidates);
    (tiles, held_tiles)
}

fn covering_selection_key(world: &World, style: &Style, visible_hash: u64) -> SelectionKey {
    let topology_gen = match world.resources.get::<Eventually<WgpuTileViewPattern>>() {
        Some(Initialized(pattern)) => pattern.topology_generation(),
        _ => 0,
    };
    let (pool_rev, pool_evict) = match world.resources.get::<Eventually<SymbolBufferPool>>() {
        Some(Initialized(pool)) => (pool.revision(), pool.eviction_generation()),
        _ => (0, 0),
    };
    let placed_ver = world
        .resources
        .get::<PlacedSymbolTiles>()
        .map_or(0, PlacedSymbolTiles::version);
    (
        topology_gen,
        pool_rev,
        pool_evict ^ placed_ver.rotate_left(19),
        style.revision(),
        visible_hash,
        (
            crate::tcs::tile_epochs::vector_arrival_epoch(world),
            crate::tcs::tile_epochs::symbol_arrival_epoch(world),
        ),
        world.tiles.len(),
    )
}

pub(in crate::layers::sdf) fn frame_gpu_view_projection(
    world: &World,
    style: &Style,
    view: &ViewState,
) -> crate::render::camera::ViewProjection {
    world
        .resources
        .get::<crate::render::resolved_view::ResolvedFrameView>()
        .filter(|resolved| resolved.matches(style, view))
        .map_or_else(
            || view.gpu_view_projection(),
            |resolved| resolved.gpu_view_projection,
        )
}

fn refresh_reused_covering(
    world: &mut World,
    style: &Style,
    view: &ViewState,
    queue: &crate::render::upload_queue::UploadQueue,
) {
    let pure_globe = is_pure_globe(style, view);
    if pure_globe {
        let fast_key = CoveringViewKey::of(view, None);
        if world
            .resources
            .get::<SymbolCovering>()
            .is_some_and(|c| c.tiles.is_empty() || c.last_upload_view == Some(fast_key))
        {
            return;
        }
    }
    let gpu_vp = frame_gpu_view_projection(world, style, view);
    let view_key = CoveringViewKey::of(view, (!pure_globe).then_some(&gpu_vp));
    let Some(covering) = world.resources.get_mut::<SymbolCovering>() else {
        return;
    };
    if covering.tiles.is_empty() || covering.last_upload_view == Some(view_key) {
        return;
    }
    let SymbolCovering {
        tiles,
        held_tiles,
        buffer,
        slot_stride,
        last_upload_view,
        uniform_bytes_scratch,
        last_uploaded_bytes,
        ..
    } = covering;
    pack_tile_uniforms(
        tiles.iter().chain(held_tiles.iter()).copied(),
        view,
        &gpu_vp,
        *slot_stride as usize,
        uniform_bytes_scratch,
    );
    if !uniform_bytes_scratch.is_empty() && last_uploaded_bytes != uniform_bytes_scratch {
        queue.write_buffer(buffer, 0, uniform_bytes_scratch);
        last_uploaded_bytes.clear();
        last_uploaded_bytes.extend_from_slice(uniform_bytes_scratch);
    }
    *last_upload_view = Some(view_key);
}

fn upload_covering_tiles(
    world: &mut World,
    style: &Style,
    view: &ViewState,
    device: &wgpu::Device,
    queue: &crate::render::upload_queue::UploadQueue,
    (tiles, held_tiles): (Vec<WorldTileCoords>, Vec<WorldTileCoords>),
    selection_key: Option<SelectionKey>,
) {
    let gpu_vp = frame_gpu_view_projection(world, style, view);
    let pure_globe = is_pure_globe(style, view);
    let slot_stride = uniform_slot_stride(device);
    let tile_count = tiles.len() + held_tiles.len();
    let required = ((tile_count as u64) * u64::from(slot_stride)).max(u64::from(slot_stride));
    ensure_covering_buffer(world, device, queue, required, slot_stride);
    let view_key = CoveringViewKey::of(view, (!pure_globe).then_some(&gpu_vp));
    if let Some(covering) = world.resources.get_mut::<SymbolCovering>() {
        pack_tile_uniforms(
            tiles.iter().chain(held_tiles.iter()).copied(),
            view,
            &gpu_vp,
            covering.slot_stride as usize,
            &mut covering.uniform_bytes_scratch,
        );
        if !covering.uniform_bytes_scratch.is_empty()
            && covering.last_uploaded_bytes != covering.uniform_bytes_scratch
        {
            queue.write_buffer(&covering.buffer, 0, &covering.uniform_bytes_scratch);
            covering.last_uploaded_bytes.clear();
            covering
                .last_uploaded_bytes
                .extend_from_slice(&covering.uniform_bytes_scratch);
        }
        if covering.tiles != tiles || covering.held_tiles != held_tiles {
            covering.tiles = tiles;
            covering.held_tiles = held_tiles;
            covering.tiles_version = covering.tiles_version.wrapping_add(1);
            covering.phase_key = None;
        }
        covering.selection_key = selection_key;
        covering.last_upload_view = Some(view_key);
    }
}

fn ensure_covering_buffer(
    world: &mut World,
    device: &wgpu::Device,
    queue: &crate::render::upload_queue::UploadQueue,
    required: u64,
    slot_stride: u32,
) {
    if world
        .resources
        .get::<SymbolCovering>()
        .is_some_and(|covering| covering.buffer.size() >= required)
    {
        return;
    }
    let (prev_vis_key, prev_vis_hash, prev_vis_ids, prev_tiles_ver, prev_queue_scratch) =
        world.resources.remove::<SymbolCovering>().map_or_else(
            || (None, 0, Vec::new(), 0, Vec::new()),
            |mut old| {
                queue.cancel_staged_buffer(&old.buffer);
                old.buffer.destroy();
                (
                    old.visible_key,
                    old.visible_hash,
                    std::mem::take(&mut old.visible_ids),
                    old.tiles_version,
                    std::mem::take(&mut old.queue_scratch),
                )
            },
        );
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("symbol tile uniforms"),
        size: required.next_power_of_two(),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let layout = SymbolPipeline::tile_uniform_layout(device);
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("symbol tile uniform bind group"),
        layout: &layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: std::num::NonZeroU64::new(size_of::<SymbolTileUniform>() as u64),
            }),
        }],
    });
    world.resources.insert(SymbolCovering {
        tiles: Vec::new(),
        held_tiles: Vec::new(),
        buffer,
        bind_group,
        slot_stride,
        selection_key: None,
        last_upload_view: None,
        uniform_bytes_scratch: Vec::new(),
        last_uploaded_bytes: Vec::new(),
        tiles_version: prev_tiles_ver,
        phase_key: None,
        queue_scratch: prev_queue_scratch,
        visible_key: prev_vis_key,
        visible_hash: prev_vis_hash,
        visible_ids: prev_vis_ids,
    });
}

#[cfg(test)]
mod tests;
