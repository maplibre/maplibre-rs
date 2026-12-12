use super::*;

fn raster_shapes(
    targets: Vec<WorldTileCoords>,
    covering: Vec<WorldTileCoords>,
    loaded: Vec<WorldTileCoords>,
) -> Vec<WorldTileCoords> {
    LOADED_RASTER.with(|tiles| *tiles.borrow_mut() = loaded.into_iter().collect());
    let mut sources = ViewTileSources::default();
    sources.add::<LoadedRaster>(TileKind::Raster);
    let pattern: TileViewPattern<TestQueue, TestBuffer> =
        TileViewPattern::new(BackingBufferDescriptor::new(TestBuffer, 0));
    pattern
        .generate_pattern(
            &ViewRegion::from_tiles(targets, ZoomLevel::new(12), 32),
            &sources,
            &[("image".into(), covering)],
            Zoom::new(12.15),
            &World::default(),
        )
        .iter()
        .flat_map(|tile| shape_coords(&tile.raster[0].1))
        .collect()
}

#[test]
fn a_loaded_ancestor_stays_under_each_partial_child_arrival() {
    let target = tile(2423, 1389, 12);
    let parent = target.get_parent().expect("parent");
    let children = target.get_children();
    for count in 0..=4 {
        let mut loaded = vec![parent];
        loaded.extend_from_slice(&children[..count]);
        let selected = raster_shapes(vec![target], children.to_vec(), loaded);
        if count < 4 {
            let mut expected = vec![parent];
            expected.extend_from_slice(&children[..count]);
            assert_eq!(selected, expected, "only {count} children loaded");
        } else {
            assert_eq!(
                selected.into_iter().collect::<HashSet<_>>(),
                children.into()
            );
        }
    }
}

#[test]
fn a_mixed_zoom_cover_draws_over_the_ancestor_until_the_last_quadrant() {
    let target = tile(2423, 1389, 12);
    let parent = target.get_parent().expect("parent");
    let children = target.get_children();
    let mut covering = children[..3].to_vec();
    covering.extend(children[3].get_children());
    for count in 1..=covering.len() {
        let mut loaded = vec![parent];
        loaded.extend_from_slice(&covering[..count]);
        let selected = raster_shapes(vec![target], covering.clone(), loaded);
        if count < covering.len() {
            let mut expected = vec![parent];
            expected.extend_from_slice(&covering[..count]);
            assert_eq!(selected, expected, "only {count} covering tiles loaded");
        } else {
            assert_eq!(selected, covering);
        }
    }
}

#[test]
fn complete_covering_removes_overlapping_and_duplicate_tiles() {
    let target = tile(2423, 1389, 12);
    let children = target.get_children();
    let covering = vec![target, children[0], children[0]];
    assert_eq!(
        raster_shapes(vec![target], covering.clone(), covering),
        vec![target]
    );
}

#[test]
fn partial_covering_does_not_blend_overlapping_tiles_twice() {
    let target = tile(2423, 1389, 12);
    let child = target.get_children()[0];
    let grandchild = child.get_children()[0];
    let covering = vec![child, grandchild, child];
    assert_eq!(
        raster_shapes(vec![target], covering.clone(), covering),
        vec![child]
    );
}

#[test]
fn one_ancestor_is_drawn_once_for_adjacent_view_tiles() {
    let parent = tile(1211, 694, 11);
    let children = parent.get_children();
    assert_eq!(
        raster_shapes(children.to_vec(), vec![parent], vec![parent]),
        vec![parent]
    );
}

#[test]
fn available_deep_children_remain_drawable_without_an_ancestor() {
    let target = tile(2423, 1389, 12);
    let mut deep = target;
    for _ in 0..6 {
        deep = deep.get_children()[0];
    }
    assert_eq!(
        raster_shapes(vec![target], vec![deep], vec![deep]),
        vec![deep]
    );
}

fn vector_shapes(
    targets: Vec<WorldTileCoords>,
    loaded: Vec<WorldTileCoords>,
) -> Vec<WorldTileCoords> {
    LOADED_VECTOR.with(|tiles| *tiles.borrow_mut() = loaded.into_iter().collect());
    let mut sources = ViewTileSources::default();
    sources.add::<LoadedVector>(TileKind::Vector);
    let pattern: TileViewPattern<TestQueue, TestBuffer> =
        TileViewPattern::new(BackingBufferDescriptor::new(TestBuffer, 0));
    let view_z = targets.first().map_or(ZoomLevel::new(0), |t| t.z);
    pattern
        .generate_pattern(
            &ViewRegion::from_tiles(targets, view_z, 32),
            &sources,
            &[],
            Zoom::new(f64::from(u8::from(view_z))),
            &World::default(),
        )
        .iter()
        .flat_map(|tile| shape_coords(&tile.vector))
        .collect()
}

#[test]
fn vector_partial_children_overlay_coarse_parent_until_complete() {
    let target = tile(525, 336, 10);
    let parent = tile(65, 42, 7);
    let children = target.get_children();
    for count in 0..=children.len() {
        let mut loaded = vec![parent];
        loaded.extend_from_slice(&children[..count]);
        let selected = vector_shapes(vec![target], loaded);
        if count < children.len() {
            let mut expected = vec![parent];
            expected.extend_from_slice(&children[..count]);
            assert_eq!(selected, expected, "only {count} children loaded");
        } else {
            assert_eq!(
                selected.into_iter().collect::<HashSet<_>>(),
                children.into()
            );
        }
    }
}

#[test]
fn vector_shared_coarse_parent_is_emitted_once_with_partial_children() {
    let parent = tile(65, 42, 7);
    let t0 = tile(524, 336, 10);
    let t1 = tile(525, 336, 10);
    let child_a = t0.get_children()[0];
    let child_b = t1.get_children()[1];
    let selected = vector_shapes(vec![t0, t1], vec![parent, child_a, child_b]);
    assert_eq!(
        selected.iter().filter(|&&c| c == parent).count(),
        1,
        "shared coarse ancestor must be emitted once across adjacent view tiles"
    );
    assert_eq!(selected, vec![parent, child_a, child_b]);
}
