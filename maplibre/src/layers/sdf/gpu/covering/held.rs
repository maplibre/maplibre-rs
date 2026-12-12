use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::{coords::WorldTileCoords, sdf::SymbolBufferPool, style::StyleLayerId};

const MAX_HELD_ZOOM_DELTA: usize = 4;

/// Tracks which tiles and visible style layers currently have committed placement metadata in
/// `CollisionSystem::uploaded`.
#[derive(Default)]
pub(crate) struct PlacedSymbolTiles {
    placed: HashSet<WorldTileCoords>,
    placed_layers: HashSet<(WorldTileCoords, StyleLayerId)>,
    version: u64,
}

impl PlacedSymbolTiles {
    #[inline]
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    #[inline]
    pub(crate) fn contains(&self, coords: WorldTileCoords) -> bool {
        self.placed.contains(&coords)
    }

    #[inline]
    pub(crate) fn contains_layer(&self, coords: WorldTileCoords, layer_id: StyleLayerId) -> bool {
        self.placed_layers.contains(&(coords, layer_id))
    }

    pub(in crate::layers::sdf) fn sync_from_uploaded<V>(
        &mut self,
        pool: &SymbolBufferPool,
        uploaded: &HashMap<(WorldTileCoords, StyleLayerId), V>,
        mut allocation_id: impl FnMut(&V) -> u64,
    ) {
        let mut next = HashSet::default();
        let mut next_layers = HashSet::default();
        let pool_index = pool.as_ref();
        for &(coords, _) in uploaded.keys() {
            if next.contains(&coords) {
                continue;
            }
            if let Some(entries) = pool_index.get_layers(coords) {
                let mut any_placed = false;
                for entry in entries {
                    if uploaded
                        .get(&(coords, entry.style_layer_id))
                        .is_some_and(|cached| allocation_id(cached) == entry.allocation_id())
                    {
                        next_layers.insert((coords, entry.style_layer_id));
                        any_placed = true;
                    }
                }
                if any_placed {
                    next.insert(coords);
                }
            }
        }
        if next != self.placed || next_layers != self.placed_layers {
            self.placed = next;
            self.placed_layers = next_layers;
            self.version = self.version.wrapping_add(1);
        }
    }
}

/// Returns `true` if `a` and `b` are equal or one is an ancestor of the other within `Δz <= 4`.
pub(crate) fn tiles_overlap(a: WorldTileCoords, b: WorldTileCoords) -> bool {
    if a == b {
        return true;
    }
    let az = u8::from(a.z);
    let bz = u8::from(b.z);
    let (mut deeper, target) = if az > bz { (a, b) } else { (b, a) };
    let diff = usize::from(az.abs_diff(bz));
    if diff > MAX_HELD_ZOOM_DELTA {
        return false;
    }
    for _ in 0..diff {
        let Some(parent) = deeper.get_parent() else {
            return false;
        };
        if parent == target {
            return true;
        }
        deeper = parent;
    }
    false
}

/// Returns `true` when `coords` has visible symbol buckets in `pool` that have not yet committed
/// placement metadata into `placed`.
pub(crate) fn tile_needs_placement(
    pool: &SymbolBufferPool,
    visible_layers: &[StyleLayerId],
    placed: &PlacedSymbolTiles,
    coords: WorldTileCoords,
) -> bool {
    pool.as_ref().get_layers(coords).is_some_and(|entries| {
        entries.iter().any(|entry| {
            visible_layers.contains(&entry.style_layer_id)
                && !placed.contains_layer(coords, entry.style_layer_id)
        })
    })
}

/// Retains placed previous tiles that overlap any newly selected primary tile still awaiting
/// `CollisionSystem` commit so labels do not vanish across tile switches.
pub(crate) fn select_held_tiles(
    pool: Option<&SymbolBufferPool>,
    visible_layers: &[StyleLayerId],
    placed: Option<&PlacedSymbolTiles>,
    next_tiles: &[WorldTileCoords],
    prev_candidates: &[WorldTileCoords],
) -> Vec<WorldTileCoords> {
    let (Some(pool), Some(placed)) = (pool, placed) else {
        return Vec::new();
    };
    let unplaced: Vec<WorldTileCoords> = next_tiles
        .iter()
        .copied()
        .filter(|&coords| tile_needs_placement(pool, visible_layers, placed, coords))
        .collect();
    if unplaced.is_empty() {
        return Vec::new();
    }
    let next_set: HashSet<WorldTileCoords> = next_tiles.iter().copied().collect();
    let mut seen = HashSet::default();
    let mut held = Vec::new();
    let pool_index = pool.as_ref();
    for &prev in prev_candidates {
        if next_set.contains(&prev) || !seen.insert(prev) {
            continue;
        }
        if placed.contains(prev)
            && pool_index.get_layers(prev).is_some()
            && unplaced.iter().any(|&target| tiles_overlap(prev, target))
        {
            held.push(prev);
        }
    }
    held.sort_by_key(|tile| (tile.z, tile.y, tile.x));
    held
}
