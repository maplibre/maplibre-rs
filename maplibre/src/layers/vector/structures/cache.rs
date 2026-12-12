use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{
    bucket_signature, digest_style_structures, prepare_layer, structure_pacing_reached,
    DemSampleContext, SpatialBuffer, StructureKind, StyleMeta,
};
use crate::{
    coords::WorldTileCoords,
    render::eventually::{Eventually, Eventually::Initialized},
    style::{layer::StyleLayer, Style},
    tcs::{pyramid::TilePyramid, tiles::Tiles, world::World},
    terrain::{
        coverage::TerrainCoverageIndex,
        dem::dem_tile_coords,
        dem_lookup::DemLookup,
        source::{dem_source, DemSource},
        DemTileComponent,
    },
    vector::{content, AvailableVectorLayerBucket, VectorBufferPool},
};

type PrecheckKey = (u64, u64, u64, u64, usize, u64, u64);
type EntryKey = (WorldTileCoords, String);
type EntryStamp = (u64, u64, u64, u64);

const MAX_VERTICES: usize = 524_288;
const MAX_CACHED_ENTRIES: usize = 256;

/// Elevated 3D vector structure buffers for the current frame.
pub(crate) struct FrameStructures {
    /// Every elevated `(coords, style_layer_id, buffer)` active this frame.
    pub(crate) all: Arc<Vec<SpatialBuffer>>,
    /// Subset of [`Self::all`] newly computed or updated by geometry/DEM changes this frame.
    pub(crate) dirty: Vec<SpatialBuffer>,
    /// Whether dirty structure rebuilds overflowed the frame pacing cap and wait for next frame.
    pub(crate) deferred: bool,
}

struct CachedEntry {
    stamp: EntryStamp,
    buffer: Arc<super::OverAlignedVertexBuffer<super::ShaderVertex, super::IndexDataType>>,
    last_used_frame: u64,
}

#[derive(Default)]
struct CachedDemSigs {
    epoch: u64,
    minzoom: u8,
    maxzoom: u8,
    loaded_revs: TilePyramid<u64>,
    subtree_sigs: FxHashMap<WorldTileCoords, u64>,
}

#[derive(Default)]
struct CachedProfiles {
    precheck_key: Option<PrecheckKey>,
    last_all: Arc<Vec<SpatialBuffer>>,
    entries: FxHashMap<EntryKey, CachedEntry>,
    frame_counter: u64,
    dem_sigs: CachedDemSigs,
    style_meta: Option<StyleMeta>,
}

fn marker_drawn_signature(drawn: Option<&TerrainCoverageIndex>) -> u64 {
    let Some(drawn) = drawn else {
        return 0;
    };
    let mut count = 0_u64;
    let mut xor = 0_u64;
    let mut sum = 0_u64;
    for coords in drawn.rendered_tiles() {
        let mut h = rustc_hash::FxHasher::default();
        (coords, drawn.loaded_dem_for(coords)).hash(&mut h);
        let tile_hash = h.finish();
        count = count.wrapping_add(1);
        xor ^= tile_hash;
        sum = sum.wrapping_add(tile_hash);
    }
    let mut out = rustc_hash::FxHasher::default();
    (count, xor, sum).hash(&mut out);
    out.finish()
}

fn hash_sources(sources: &[WorldTileCoords]) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    sources.len().hash(&mut h);
    for coords in sources {
        coords.hash(&mut h);
    }
    h.finish()
}

fn vector_pool_revision(world: &World) -> u64 {
    match world.resources.get::<Eventually<VectorBufferPool>>() {
        Some(Initialized(pool)) => pool.revision(),
        _ => 0,
    }
}

fn fast_precheck_key(
    world: &World,
    sources: &[WorldTileCoords],
    drawn: Option<&TerrainCoverageIndex>,
    style_rev: u64,
    has_markers: bool,
) -> Option<PrecheckKey> {
    let dem_epoch = crate::terrain::dem_arrival_epoch(world);
    let vec_epoch = crate::vector::arrival_epoch(world);
    if dem_epoch == 0 || vec_epoch == 0 {
        return None;
    }
    let pool_rev = vector_pool_revision(world);
    let tiles_len = world.tiles.len();
    let sources_hash = hash_sources(sources);
    let marker_sig = if has_markers {
        marker_drawn_signature(drawn)
    } else {
        0
    };
    Some((
        style_rev,
        dem_epoch,
        vec_epoch,
        pool_rev,
        tiles_len,
        sources_hash,
        marker_sig,
    ))
}

fn refresh_dem_sigs(
    cache: &mut CachedDemSigs,
    tiles: &Tiles,
    dem_epoch: u64,
    (minzoom, maxzoom): (u8, u8),
) {
    if cache.epoch == dem_epoch
        && cache.minzoom == minzoom
        && cache.maxzoom == maxzoom
        && dem_epoch != 0
    {
        return;
    }
    cache.epoch = dem_epoch;
    cache.minzoom = minzoom;
    cache.maxzoom = maxzoom;
    cache.loaded_revs = TilePyramid::new();
    cache.subtree_sigs.clear();
    for coords in tiles
        .pyramid_of::<DemTileComponent>()
        .coords_coarse_to_fine()
    {
        let Some(DemTileComponent::Loaded(dem)) = tiles.query::<&DemTileComponent>(coords) else {
            continue;
        };
        cache.loaded_revs.insert(coords, u64::from(dem.revision));
        let mut h = rustc_hash::FxHasher::default();
        (
            coords,
            dem.revision,
            dem.min().to_bits(),
            dem.max().to_bits(),
        )
            .hash(&mut h);
        let sig = h.finish();
        let mut cur = Some(coords);
        while let Some(anc) = cur {
            let entry = cache.subtree_sigs.entry(anc).or_insert(0);
            *entry = entry.wrapping_add(sig);
            cur = anc.get_parent();
        }
    }
}

fn dem_sig_near(coords: WorldTileCoords, sigs: &CachedDemSigs) -> u64 {
    let mut hash = rustc_hash::FxHasher::default();
    let z = u8::from(coords.z);
    let bound = 1_i32.checked_shl(u32::from(z)).unwrap_or(i32::MAX);
    let hash_one = |c: WorldTileCoords, hash: &mut rustc_hash::FxHasher| {
        if let Some(target) = dem_tile_coords(c, sigs.minzoom, sigs.maxzoom)
            && let Some((dem_coords, &rev)) = sigs.loaded_revs.nearest_ancestor_or_self(target)
        {
            (dem_coords, rev).hash(hash);
        }
        if let Some(&sub) = sigs.subtree_sigs.get(&c) {
            sub.hash(hash);
        }
    };
    hash_one(coords, &mut hash);
    for (dx, dy) in [(-1_i32, 0), (1, 0), (0, -1), (0, 1)] {
        let ny = coords.y + dy;
        if ny < 0 || ny >= bound {
            continue;
        }
        let nx = if bound > 0 {
            (coords.x + dx).rem_euclid(bound)
        } else {
            coords.x
        };
        let neighbor = WorldTileCoords {
            x: nx,
            y: ny,
            z: coords.z,
        };
        if neighbor != coords {
            hash_one(neighbor, &mut hash);
        }
    }
    hash.finish()
}

fn empty_structures(cached: &mut CachedProfiles, precheck: Option<PrecheckKey>) -> FrameStructures {
    cached.precheck_key = precheck;
    if !cached.last_all.is_empty() {
        cached.last_all = Arc::new(Vec::new());
    }
    cached.entries.clear();
    FrameStructures {
        all: cached.last_all.clone(),
        dirty: Vec::new(),
        deferred: false,
    }
}

fn prune_entries(entries: &mut FxHashMap<EntryKey, CachedEntry>, sources: &[WorldTileCoords]) {
    if entries.len() <= MAX_CACHED_ENTRIES {
        return;
    }
    let keep: FxHashSet<WorldTileCoords> = sources.iter().copied().collect();
    entries.retain(|(coords, _), _| keep.contains(coords));
}

struct StructurePass<'a> {
    tiles: &'a Tiles,
    drawn: Option<&'a TerrainCoverageIndex>,
    dem: &'a DemSource,
    all: Vec<SpatialBuffer>,
    dirty: Vec<SpatialBuffer>,
    deferred: bool,
    rebuilt_count: usize,
    #[cfg(not(target_arch = "wasm32"))]
    started: std::time::Instant,
    #[cfg(target_arch = "wasm32")]
    started: (),
    remaining: usize,
    dem_lookup: Option<DemLookup<'a>>,
}

fn push_cached_or_prepare(
    pass: &mut StructurePass<'_>,
    entries: &mut FxHashMap<EntryKey, CachedEntry>,
    (coords, bucket, layer, layer_kind): (
        WorldTileCoords,
        &AvailableVectorLayerBucket,
        &StyleLayer,
        StructureKind,
    ),
    (stamp, frame_now, pacing): (EntryStamp, u64, (bool, bool)),
) {
    let key = (coords, layer.id.clone());
    if let Some(existing) = entries.get_mut(&key)
        && existing.stamp == stamp
    {
        existing.last_used_frame = frame_now;
        pass.all
            .push((coords, layer.id.clone(), Arc::clone(&existing.buffer)));
        return;
    }
    if structure_pacing_reached(pass.rebuilt_count, pacing, &pass.started) {
        pass.deferred = true;
        if let Some(existing) = entries.get_mut(&key) {
            existing.last_used_frame = frame_now;
            pass.all
                .push((coords, layer.id.clone(), Arc::clone(&existing.buffer)));
        }
        return;
    }
    let tiles = pass.tiles;
    let lookup = pass
        .dem_lookup
        .get_or_insert_with(|| DemLookup::build(tiles, pass.dem));
    let ctx = DemSampleContext {
        tiles,
        lookup,
        drawn: pass.drawn,
    };
    let buffer = Arc::new(prepare_layer(coords, bucket, layer, layer_kind, ctx));
    pass.rebuilt_count = pass.rebuilt_count.wrapping_add(1);
    entries.insert(
        key,
        CachedEntry {
            stamp,
            buffer: Arc::clone(&buffer),
            last_used_frame: frame_now,
        },
    );
    pass.dirty
        .push((coords, layer.id.clone(), Arc::clone(&buffer)));
    pass.all.push((coords, layer.id.clone(), buffer));
}

fn collect_structures(
    tiles: &Tiles,
    drawn: Option<&TerrainCoverageIndex>,
    dem: &DemSource,
    sources: &[WorldTileCoords],
    (marker_sig, pacing): (u64, (bool, bool)),
    cache: &mut CachedProfiles,
) -> FrameStructures {
    let Some(meta) = cache.style_meta.as_ref() else {
        return FrameStructures {
            all: Arc::new(Vec::new()),
            dirty: Vec::new(),
            deferred: false,
        };
    };
    let frame_now = cache.frame_counter;
    let mut pass = StructurePass {
        tiles,
        drawn,
        dem,
        all: Vec::new(),
        dirty: Vec::new(),
        deferred: false,
        rebuilt_count: 0,
        #[cfg(not(target_arch = "wasm32"))]
        started: std::time::Instant::now(),
        #[cfg(target_arch = "wasm32")]
        started: (),
        remaining: MAX_VERTICES,
        dem_lookup: None,
    };
    for &coords in sources {
        let tile_dem_sig = dem_sig_near(coords, &cache.dem_sigs);
        let replacement_rev = tiles
            .query::<&content::LayerReplacements>(coords)
            .map_or(0, |pending| pending.revision);
        for bucket in content::vector_layers(tiles, coords) {
            let Some((layer, layer_kind)) = meta.layers_by_id.get(&bucket.style_layer_id) else {
                continue;
            };
            let count = bucket.buffer.vertices.len();
            if count == 0
                || count > pass.remaining
                || super::is_pure_msl_bucket(*layer_kind, &bucket.buffer.vertices)
            {
                continue;
            }
            pass.remaining -= count;
            let stamp: EntryStamp = (
                meta.digest,
                bucket_signature(bucket, replacement_rev),
                tile_dem_sig,
                if matches!(layer_kind, StructureKind::Marker) {
                    marker_sig
                } else {
                    0
                },
            );
            push_cached_or_prepare(
                &mut pass,
                &mut cache.entries,
                (coords, bucket, layer, *layer_kind),
                (stamp, frame_now, pacing),
            );
        }
    }
    FrameStructures {
        all: Arc::new(pass.all),
        dirty: pass.dirty,
        deferred: pass.deferred,
    }
}

pub(crate) fn for_frame(
    world: &mut World,
    style: &Style,
    sources: &[WorldTileCoords],
) -> FrameStructures {
    let Some(dem) = dem_source(style) else {
        let cache = world.resources.get_or_init_mut::<CachedProfiles>();
        return empty_structures(cache, None);
    };
    let style_rev = style.revision();
    let (prev_precheck, has_markers, has_non_overlay) = {
        let cache = world.resources.get_or_init_mut::<CachedProfiles>();
        let refresh_style = cache
            .style_meta
            .as_ref()
            .is_none_or(|meta| meta.rev != style_rev);
        if refresh_style {
            cache.style_meta = Some(digest_style_structures(style, style_rev));
        }
        let (has_markers, has_non_overlay) =
            cache.style_meta.as_ref().map_or((false, false), |meta| {
                (meta.has_markers, meta.has_non_overlay)
            });
        (cache.precheck_key, has_markers, has_non_overlay)
    };
    if !has_non_overlay {
        let cache = world.resources.get_or_init_mut::<CachedProfiles>();
        return empty_structures(cache, None);
    }

    let drawn = world.resources.get::<TerrainCoverageIndex>();
    let precheck = fast_precheck_key(world, sources, drawn, style_rev, has_markers);
    if let Some(precheck_val) = precheck
        && prev_precheck == Some(precheck_val)
    {
        let cache = world.resources.get_or_init_mut::<CachedProfiles>();
        return FrameStructures {
            all: cache.last_all.clone(),
            dirty: Vec::new(),
            deferred: false,
        };
    }

    let pacing = world
        .resources
        .get::<crate::render::memory_budget::FrameUploads>()
        .map_or((false, true), |b| (b.is_moving(), b.is_paced()));
    let marker_sig = if has_markers {
        marker_drawn_signature(drawn)
    } else {
        0
    };
    let dem_epoch = crate::terrain::dem_arrival_epoch(world);
    let mut cache = world
        .resources
        .remove::<CachedProfiles>()
        .unwrap_or_default();
    cache.frame_counter = cache.frame_counter.wrapping_add(1);
    refresh_dem_sigs(
        &mut cache.dem_sigs,
        &world.tiles,
        dem_epoch,
        (dem.minzoom, dem.maxzoom),
    );
    let drawn_ref = world.resources.get::<TerrainCoverageIndex>();
    let structures = collect_structures(
        &world.tiles,
        drawn_ref,
        &dem,
        sources,
        (marker_sig, pacing),
        &mut cache,
    );
    prune_entries(&mut cache.entries, sources);
    cache.last_all = Arc::clone(&structures.all);
    cache.precheck_key = if structures.deferred { None } else { precheck };
    world.resources.insert(cache);
    structures
}
