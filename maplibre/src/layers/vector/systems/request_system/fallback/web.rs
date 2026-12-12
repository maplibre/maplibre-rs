use super::*;

const MAX_COLD_BOOT_OVERVIEW_ANCESTORS: usize = 1;
const COLD_BOOT_OVERVIEW_DELTA: u8 = 4;

pub(super) struct WebFallbackPlan {
    pub extra_requests: Vec<WorldTileCoords>,
    pub handoff_parents: Vec<WorldTileCoords>,
    pub skip_empty: bool,
}

pub(super) fn plan_web_fallbacks(
    style: &Style,
    view_state: &ViewState,
    world: &mut World,
    view_tiles: &[WorldTileCoords],
    (level, max_zoom, min_zoom, tight_covering): (u8, Option<u8>, Option<u8>, bool),
) -> WebFallbackPlan {
    let mut extra_requests = Vec::new();
    let mut handoff_parents = Vec::new();
    let source_z = max_zoom.map_or(level, |m| level.min(m));
    let ahead_view = world
        .resources
        .get::<crate::render::xr::PrefetchView>()
        .and_then(|pv| pv.view_state.clone());
    if source_z < 3 && ahead_view.is_none() {
        return WebFallbackPlan {
            extra_requests,
            handoff_parents,
            skip_empty: tight_covering,
        };
    }
    let allow_new_coarse = super::super::velocity::should_request_coarse_fallback(
        world,
        view_state,
        ahead_view.is_some(),
    );
    let mut view_set: Option<FxHashSet<WorldTileCoords>> = None;
    if source_z >= 3 {
        collect_coarse_ancestors(
            world,
            view_tiles,
            (source_z - 3, max_zoom, min_zoom, allow_new_coarse),
            &mut view_set,
            &mut extra_requests,
            &mut handoff_parents,
        );
    }
    if !allow_new_coarse && extra_requests.is_empty() && source_z >= COLD_BOOT_OVERVIEW_DELTA {
        collect_cold_boot_overview(
            world,
            view_tiles,
            (source_z - COLD_BOOT_OVERVIEW_DELTA, max_zoom, min_zoom),
            &mut view_set,
            &mut extra_requests,
        );
    }
    if let Some(ahead) = ahead_view {
        collect_pan_lookahead(
            style,
            &ahead,
            world,
            ZoomLevel::new(level),
            view_tiles,
            &mut view_set,
            &mut extra_requests,
        );
    }
    WebFallbackPlan {
        extra_requests,
        handoff_parents,
        skip_empty: false,
    }
}

fn ensure_seen<'a>(
    view_set: &'a mut Option<FxHashSet<WorldTileCoords>>,
    view_tiles: &[WorldTileCoords],
) -> &'a mut FxHashSet<WorldTileCoords> {
    view_set.get_or_insert_with(|| view_tiles.iter().copied().collect())
}

fn collect_coarse_ancestors(
    world: &World,
    view_tiles: &[WorldTileCoords],
    (coarse_z, max_zoom, min_zoom, allow_new_coarse): (u8, Option<u8>, Option<u8>, bool),
    view_set: &mut Option<FxHashSet<WorldTileCoords>>,
    extra_requests: &mut Vec<WorldTileCoords>,
    handoff_parents: &mut Vec<WorldTileCoords>,
) {
    let pool = match world.resources.get::<Eventually<VectorBufferPool>>() {
        Some(Eventually::Initialized(pool)) => Some(pool),
        _ => None,
    };
    let mut candidates = Vec::new();
    let mut seen_ancestors = FxHashSet::default();
    for &coords in view_tiles {
        let Some((wrapped, _)) = coords.wrapped() else {
            continue;
        };
        let cur_z = u8::from(wrapped.z);
        if cur_z <= coarse_z {
            continue;
        }
        let shift = u32::from(cur_z - coarse_z);
        let ancestor = WorldTileCoords {
            x: wrapped.x >> shift,
            y: wrapped.y >> shift,
            z: ZoomLevel::new(coarse_z),
        };
        if !seen_ancestors.insert(ancestor) {
            continue;
        }
        let spawned = tile_spawned(world, ancestor);
        if !spawned && !allow_new_coarse {
            continue;
        }
        let uncovered = !all_children_uploaded(world, pool, view_tiles, max_zoom, ancestor);
        if spawned || uncovered {
            candidates.push((ancestor, uncovered));
        }
    }
    candidates.sort_by_key(|(_, uncovered)| !*uncovered);
    let seen_extra = ensure_seen(view_set, view_tiles);
    for (ancestor, _) in candidates.into_iter().take(MAX_COARSE_ANCESTORS) {
        if seen_extra.insert(ancestor) {
            extra_requests.push(ancestor);
        }
        if !tile_spawned(world, ancestor) || !crate::vector::geometry_uploaded(ancestor, world) {
            if let Some(parent) = ancestor.get_parent() {
                if min_zoom.is_none_or(|m| u8::from(parent.z) >= m) && tile_spawned(world, parent) {
                    handoff_parents.push(parent);
                }
            }
        }
    }
}

fn child_uploaded(coords: WorldTileCoords, world: &World, pool: Option<&VectorBufferPool>) -> bool {
    match pool {
        Some(pool) => tile_geometry_uploaded(coords, world, pool),
        None => world
            .tiles
            .query::<&VectorLayerBucketComponent>(coords)
            .is_some_and(|b| b.done && b.uploaded_stamp.is_some()),
    }
}

fn child_has_uploaded_descendant(
    coords: WorldTileCoords,
    world: &World,
    pool: Option<&VectorBufferPool>,
) -> bool {
    use crate::render::{tile_availability::HasTile, tile_view_pattern::CHILDREN_SEARCH_DEPTH};
    match pool {
        Some(pool) => pool.has_descendant_candidates(coords, CHILDREN_SEARCH_DEPTH, world),
        None => world
            .tiles
            .pyramid_of::<VectorLayerBucketComponent>()
            .get_available_children(coords, world, CHILDREN_SEARCH_DEPTH)
            .is_some_and(|children| {
                children
                    .into_iter()
                    .any(|desc| child_uploaded(desc, world, None))
            }),
    }
}

fn child_covered_on_gpu(
    coords: WorldTileCoords,
    world: &World,
    pool: Option<&VectorBufferPool>,
) -> bool {
    child_uploaded(coords, world, pool) || child_has_uploaded_descendant(coords, world, pool)
}

fn collect_cold_boot_overview(
    world: &World,
    view_tiles: &[WorldTileCoords],
    (overview_z, max_zoom, min_zoom): (u8, Option<u8>, Option<u8>),
    view_set: &mut Option<FxHashSet<WorldTileCoords>>,
    extra_requests: &mut Vec<WorldTileCoords>,
) {
    if min_zoom.is_some_and(|m| overview_z < m) {
        return;
    }
    let pool = match world.resources.get::<Eventually<VectorBufferPool>>() {
        Some(Eventually::Initialized(pool)) => Some(pool),
        _ => None,
    };
    if pool.is_some_and(|p| !p.has_capacity()) {
        return;
    }
    let mut uncovered_counts = rustc_hash::FxHashMap::<WorldTileCoords, usize>::default();
    for &coords in view_tiles {
        let Some((wrapped, _)) = coords.wrapped() else {
            continue;
        };
        let source_child = clamp_to_max_zoom(wrapped, max_zoom);
        let cz = u8::from(source_child.z);
        if cz <= overview_z || child_covered_on_gpu(source_child, world, pool) {
            continue;
        }
        let shift = u32::from(cz - overview_z);
        let ancestor = WorldTileCoords {
            x: source_child.x >> shift,
            y: source_child.y >> shift,
            z: ZoomLevel::new(overview_z),
        };
        *uncovered_counts.entry(ancestor).or_insert(0) += 1;
    }
    let mut best: Vec<(WorldTileCoords, usize)> = uncovered_counts.into_iter().collect();
    best.sort_by_key(|(coords, count)| (std::cmp::Reverse(*count), coords.x, coords.y));
    let seen_extra = ensure_seen(view_set, view_tiles);
    for (ancestor, _) in best.into_iter().take(MAX_COLD_BOOT_OVERVIEW_ANCESTORS) {
        if seen_extra.insert(ancestor) {
            extra_requests.push(ancestor);
        }
    }
}

fn tile_geometry_uploaded(coords: WorldTileCoords, world: &World, pool: &VectorBufferPool) -> bool {
    let Some(buckets) = world.tiles.query::<&VectorLayerBucketComponent>(coords) else {
        return false;
    };
    if !buckets.done {
        return false;
    }
    if buckets
        .uploaded_stamp
        .is_some_and(|(_, eviction_gen)| eviction_gen == pool.eviction_generation())
    {
        return true;
    }
    buckets.layers.iter().all(|layer| match layer {
        crate::vector::VectorLayerBucket::AvailableLayer(bucket) => {
            !bucket.buffer.has_drawable_geometry() || pool.has_layer(coords, &bucket.style_layer_id)
        }
        crate::vector::VectorLayerBucket::Missing(_) => true,
    })
}

fn all_children_uploaded(
    world: &World,
    pool: Option<&VectorBufferPool>,
    view_tiles: &[WorldTileCoords],
    max_zoom: Option<u8>,
    ancestor: WorldTileCoords,
) -> bool {
    if pool.is_some_and(|p| !p.has_capacity()) {
        return false;
    }
    let az = u8::from(ancestor.z);
    let mut any_covered = false;
    for &child in view_tiles {
        let Some((wrapped, _)) = child.wrapped() else {
            continue;
        };
        let source_child = clamp_to_max_zoom(wrapped, max_zoom);
        let cz = u8::from(source_child.z);
        if cz <= az {
            continue;
        }
        let shift = u32::from(cz - az);
        if source_child.x >> shift == ancestor.x && source_child.y >> shift == ancestor.y {
            any_covered = true;
            if !child_covered_on_gpu(source_child, world, pool) {
                return false;
            }
        }
    }
    any_covered
}

fn collect_pan_lookahead(
    style: &Style,
    ahead: &ViewState,
    world: &World,
    visible_level: ZoomLevel,
    view_tiles: &[WorldTileCoords],
    view_set: &mut Option<FxHashSet<WorldTileCoords>>,
    extra_requests: &mut Vec<WorldTileCoords>,
) {
    let Ok(Some(region)) =
        view_region_for_projection(style, ahead, world, visible_level, ViewStatePadding::Tight)
    else {
        return;
    };
    let seen_extra = ensure_seen(view_set, view_tiles);
    let mut lookahead_count = 0;
    for coords in region.iter() {
        if seen_extra.insert(coords) {
            extra_requests.push(coords);
            lookahead_count += 1;
            if lookahead_count >= MAX_PAN_LOOKAHEAD_TILES {
                break;
            }
        }
    }
}
