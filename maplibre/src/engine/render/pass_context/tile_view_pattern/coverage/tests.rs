use super::*;

#[test]
fn coverage_counts_the_union_instead_of_tile_area_or_count() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    assert!(covers_target(target, &children));
    assert!(!covers_target(target, &[children[0]; 4]));
    let mut partial = children[..3].to_vec();
    partial.extend(children[0].get_children());
    assert!(!covers_target(target, &partial));
    partial.push(WorldTileCoords {
        x: target.x + 1,
        ..target
    });
    assert!(!covers_target(target, &partial));
    partial.push(target);
    assert_eq!(complete_cover(target, partial), Some(vec![target]));
}

#[test]
fn mixed_zoom_descendants_must_cover_every_quadrant() {
    let target = WorldTileCoords::from((0, 0, 0_u8.into()));
    let mut tiles = target.get_children().to_vec();
    for _ in 0..10 {
        let split = tiles.remove(0);
        tiles.splice(0..0, split.get_children());
        assert!(covers_target(target, &tiles));
        assert!(!covers_target(target, &tiles[1..]));
    }
}

#[test]
fn invalid_tiles_cannot_supply_coverage_or_overflow_child_coordinates() {
    let root = WorldTileCoords::from((0, 0, 0_u8.into()));
    for invalid in [
        WorldTileCoords::from((-1, 0, 1_u8.into())),
        WorldTileCoords::from((0, 0, 255_u8.into())),
    ] {
        assert!(!covers_target(root, &[invalid]));
        assert!(!covers_target(invalid, &[root]));
    }
    let deepest = WorldTileCoords::from((0, 0, 23_u8.into()));
    assert!(covers_target(deepest, &[deepest]));
    assert!(!covers_target(deepest, &[]));
}

#[derive(Default)]
struct SetTiles(std::collections::HashSet<WorldTileCoords>);

impl HasTile for SetTiles {
    fn has_tile(&self, coords: WorldTileCoords, _world: &World) -> bool {
        self.0.contains(&coords)
    }
}

#[test]
fn finest_loaded_cover_prefers_complete_descendants_even_when_coarse_parent_is_resident() {
    let target = WorldTileCoords::from((146, 195, 9_u8.into()));
    let z10 = target.get_children();
    let z11_quad0 = z10[0].get_children();
    let world = World::default();

    // Mixed depth: z9 + all z10 + z11 children under quadrant 0.
    let mut loaded_set: std::collections::HashSet<WorldTileCoords> =
        z10.iter().copied().chain([target]).collect();
    loaded_set.extend(z11_quad0);
    let tiles = SetTiles(loaded_set);

    let got = finest_loaded_cover(&tiles, target, 2, &world).expect("cover");
    let mut expected = vec![z10[1], z10[2], z10[3]];
    expected.extend(z11_quad0);
    assert_eq!(
        got.iter()
            .copied()
            .collect::<std::collections::HashSet<_>>(),
        expected
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
    );
    assert!(!got.contains(&target));

    // When target itself is absent and descendants are incomplete, fall back to ancestor.
    let parent = target.get_parent().expect("parent");
    let partial = SetTiles([parent, z10[0]].into_iter().collect());
    assert_eq!(
        finest_loaded_cover(&partial, target, 2, &world),
        Some(vec![parent])
    );
}
