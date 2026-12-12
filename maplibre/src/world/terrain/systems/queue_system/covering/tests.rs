use super::{bounded_covering, covers};
use crate::coords::{WorldTileCoords, ZoomLevel};

#[test]
fn distant_tiles_coarsen_without_losing_ground_coverage() {
    let tiles: Vec<_> = (0..16)
        .flat_map(|y| {
            (0..16).map(move |x| WorldTileCoords {
                x,
                y,
                z: ZoomLevel::new(8),
            })
        })
        .collect();
    for limit in [1, 12, 32, 96, 256] {
        let kept = bounded_covering(tiles.iter().copied(), limit);
        assert!(kept.len() <= limit);
        for tile in &tiles {
            assert_eq!(
                kept.iter().filter(|parent| covers(**parent, *tile)).count(),
                1
            );
        }
        for (index, tile) in kept.iter().enumerate() {
            assert!(!kept
                .iter()
                .skip(index + 1)
                .any(|other| covers(*tile, *other) || covers(*other, *tile)));
        }
    }
}

#[test]
fn equal_detail_demand_is_balanced_across_the_entire_visible_area() {
    let foreground = WorldTileCoords::from((8708, 5741, ZoomLevel::new(14)));
    let mut tiles = vec![foreground];
    tiles.extend(
        (0..16)
            .flat_map(|y| {
                (0..32)
                    .map(move |x| WorldTileCoords::from((8704 + x, 5736 + y, ZoomLevel::new(14))))
            })
            .filter(|tile| *tile != foreground),
    );
    for budget in [16, 32] {
        let covering = bounded_covering(tiles.iter().copied(), budget);
        assert!(covering.len() <= budget);
        let finest = covering
            .iter()
            .map(|tile| u8::from(tile.z))
            .max()
            .unwrap_or(0);
        let coarsest = covering
            .iter()
            .map(|tile| u8::from(tile.z))
            .min()
            .unwrap_or(0);
        assert!(
            finest <= coarsest + 1,
            "detail must not concentrate in one patch: {covering:?}"
        );
        for tile in &tiles {
            assert_eq!(
                covering
                    .iter()
                    .filter(|parent| covers(**parent, *tile))
                    .count(),
                1
            );
        }
    }
}

#[test]
fn completed_children_release_fallbacks_and_allow_further_refinement() {
    use crate::terrain::drape_cache::{DrapeCache, DrapeState};
    let root = WorldTileCoords::default();
    let children = root.get_children();
    let mut cache = DrapeCache::<u8>::default();
    cache.acquire(root, 0, true, || 1);
    let kept = super::retained_textures(children.into_iter(), |tile| cache.get(tile).is_some());
    assert!(kept.contains(&root));
    for child in children {
        cache.acquire(child, 1, true, || 2);
    }
    let kept = super::retained_textures(children.into_iter(), |tile| cache.get(tile).is_some());
    assert!(
        !kept.contains(&root),
        "completed descendants must release ancestor textures"
    );
    cache.retain(|coords| kept.contains(coords));
    let grandchild = children[0].get_children()[0];
    assert_eq!(cache.acquire(grandchild, 2, false, || 3), DrapeState::New);
    assert_eq!(
        cache.total_textures(),
        5,
        "refinement reuses the released parent"
    );
    for child in children {
        assert!(cache.get(child).is_some());
    }
}

#[test]
fn zoom_out_retains_active_child_drapes_until_coarse_target_is_ready() {
    use crate::terrain::drape_cache::DrapeCache;
    let coarse = WorldTileCoords::from((2, 3, ZoomLevel::new(4)));
    let children = coarse.get_children();
    let mut cache = DrapeCache::<u8>::default();
    for child in children {
        cache.acquire(child, 1, true, || 2);
    }

    let kept_while_unready =
        super::retained_textures_with_zoom_out(&[coarse], &[false], 16, |tile| {
            cache.get(tile).is_some()
        });
    assert!(kept_while_unready.contains(&coarse));
    for child in children {
        assert!(
            kept_while_unready.contains(&child),
            "unready zoom-out target keeps active child drape {child:?}"
        );
    }

    let kept_once_ready = super::retained_textures_with_zoom_out(&[coarse], &[true], 16, |tile| {
        cache.get(tile).is_some()
    });
    assert!(kept_once_ready.contains(&coarse));
    for child in children {
        assert!(
            !kept_once_ready.contains(&child),
            "ready zoom-out target releases child drape {child:?}"
        );
    }
}

#[test]
fn zoom_out_keeps_fine_child_drapes_when_only_distant_globe_ancestor_is_present() {
    use crate::terrain::drape_cache::DrapeCache;
    let distant_root = WorldTileCoords::from((0, 0, ZoomLevel::new(2)));
    let target = WorldTileCoords::from((16, 24, ZoomLevel::new(7)));
    let child = target.get_children()[0];
    let mut cache = DrapeCache::<u8>::default();
    cache.acquire(distant_root, 0, true, || 1);
    cache.acquire(child, 1, true, || 2);

    let kept = super::retained_textures_with_zoom_out(&[target], &[false], 16, |tile| {
        cache.get(tile).is_some()
    });
    assert!(kept.contains(&distant_root));
    assert!(
        kept.contains(&child),
        "distant (>2 levels coarser) ancestor must not evict active child drapes during zoom-out"
    );
}

#[test]
fn critical_memory_allowance_coarsens_excess_tiles_with_zero_holes() {
    use crate::{
        projection::tile_covering::CoveringFocus,
        render::memory_budget::{MemoryBudget, CRITICAL_MEMORY_BYTES},
        tcs::world::World,
        terrain::drape_share::allowance,
    };
    let mut world = World::default();
    let tiles: Vec<_> = (0..8)
        .flat_map(|y| {
            (0..8).map(move |x| WorldTileCoords::from((184 + x, 384 + y, ZoomLevel::new(10))))
        })
        .collect();
    let budget = MemoryBudget {
        available_bytes: Some(CRITICAL_MEMORY_BYTES - 1),
    };
    let grant = allowance(&mut world, budget, tiles.len());
    assert!(grant.targets < tiles.len());
    let focus = CoveringFocus::Spherical(cgmath::Vector3::new(0.0, 0.5, 0.8660254));
    let kept = super::for_frame(&mut world, tiles.clone(), grant.targets, focus);
    assert!(kept.len() <= grant.targets);
    for tile in &tiles {
        assert_eq!(
            kept.iter().filter(|parent| covers(**parent, *tile)).count(),
            1,
            "tile {tile:?} lost drape coverage under critical memory coarsening"
        );
    }
}
