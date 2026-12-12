use rustc_hash::FxHashSet as HashSet;

use crate::coords::WorldTileCoords;

const SYMBOL_DESCENDANT_SEARCH_DEPTH: usize = 2;

fn collect_ready_descendants(
    coords: WorldTileCoords,
    depth: usize,
    ready: &impl Fn(WorldTileCoords) -> bool,
    has_descendants: &impl Fn(WorldTileCoords, usize) -> bool,
    out: &mut Vec<WorldTileCoords>,
) -> bool {
    if depth == 0
        || usize::from(u8::from(coords.z)) + 1 >= crate::coords::MAX_ZOOM
        || !has_descendants(coords, depth)
    {
        return false;
    }
    let mut complete = true;
    for child in coords.get_children() {
        if ready(child) {
            out.push(child);
        } else if !collect_ready_descendants(child, depth - 1, ready, has_descendants, out) {
            complete = false;
        }
    }
    complete
}

pub(super) fn select_with_status(
    targets: &[WorldTileCoords],
    ready: impl Fn(WorldTileCoords) -> bool,
    has_descendants: impl Fn(WorldTileCoords, usize) -> bool,
) -> (Vec<WorldTileCoords>, bool) {
    let mut selected = HashSet::default();
    let mut all_targets_ready = !targets.is_empty();
    let mut descendants = Vec::new();
    for &target in targets {
        if ready(target) {
            selected.insert(target);
            continue;
        }
        all_targets_ready = false;
        descendants.clear();
        let complete = collect_ready_descendants(
            target,
            SYMBOL_DESCENDANT_SEARCH_DEPTH,
            &ready,
            &has_descendants,
            &mut descendants,
        );
        selected.extend(descendants.drain(..));
        if !complete {
            let mut current = target;
            while let Some(parent) = current.get_parent() {
                if ready(parent) {
                    selected.insert(parent);
                    break;
                }
                current = parent;
            }
        }
    }
    // Fine labels keep their placement while a neighbour still needs a parent. Collision
    // priority resolves duplicate anchors across levels without hiding an entire region.
    let mut result: Vec<_> = selected.into_iter().collect();
    result.sort_by_key(|tile| (tile.z, tile.y, tile.x));
    (result, all_targets_ready)
}

#[cfg(test)]
pub(in crate::layers::sdf) fn select(
    targets: &[WorldTileCoords],
    ready: impl Fn(WorldTileCoords) -> bool,
) -> Vec<WorldTileCoords> {
    select_with_status(targets, ready, |_, _| true).0
}
