#![allow(clippy::expect_used)]

use std::collections::HashSet;

use super::*;

#[derive(Default)]
struct LoadedTiles(HashSet<WorldTileCoords>);

impl HasTile for LoadedTiles {
    fn has_tile(&self, coords: WorldTileCoords, _world: &World) -> bool {
        self.0.contains(&coords)
    }
}

fn selected(
    target: WorldTileCoords,
    covering: Vec<WorldTileCoords>,
    loaded: Vec<WorldTileCoords>,
) -> Vec<WorldTileCoords> {
    selected_as(target, covering, loaded, Arrivals::Together)
}

fn selected_as(
    target: WorldTileCoords,
    covering: Vec<WorldTileCoords>,
    loaded: Vec<WorldTileCoords>,
    arrivals: Arrivals,
) -> Vec<WorldTileCoords> {
    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add_resource_query::<&LoadedTiles>(TileKind::Raster);
    world.resources.insert(sources);
    world
        .resources
        .insert(LoadedTiles(loaded.into_iter().collect()));
    select_targets_as_with(
        std::iter::once(target),
        &world,
        &[("relief".into(), covering)],
        arrivals,
        &|_, _, _| false,
        &|_| 0,
    )
    .pop()
    .expect("target")
    .1
    .into_iter()
    .filter(|shape| shape.raster_source.as_ref().and_then(RasterSourceId::name) == Some("relief"))
    .map(|shape| shape.coords)
    .collect()
}

#[test]
fn every_partial_child_subset_keeps_the_loaded_parent_without_overlap() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    for bits in 0_u8..16 {
        let mut loaded = vec![target];
        loaded.extend(
            children
                .iter()
                .enumerate()
                .filter(|(i, _)| bits & (1 << i) != 0)
                .map(|(_, c)| *c),
        );
        let selected = selected(target, children.to_vec(), loaded);
        if bits == 15 {
            assert_eq!(
                selected.into_iter().collect::<HashSet<_>>(),
                children.into_iter().collect()
            );
        } else {
            assert_eq!(selected, vec![target], "loaded child mask {bits:04b}");
        }
    }
}

#[test]
fn partial_children_without_an_ancestor_wait_for_complete_coverage() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    assert!(selected(target, children.to_vec(), children[..3].to_vec()).is_empty());
}

#[test]
fn mixed_lod_covering_switches_only_when_its_last_gap_is_loaded() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    let mut covering = children[..3].to_vec();
    covering.extend(children[3].get_children());
    for count in 0..=covering.len() {
        let mut loaded = covering[..count].to_vec();
        loaded.push(target.get_parent().expect("ancestor"));
        let selected = selected(target, covering.clone(), loaded);
        if count == covering.len() {
            assert_eq!(
                selected.into_iter().collect::<HashSet<_>>(),
                covering.iter().copied().collect()
            );
        } else {
            assert_eq!(selected, vec![target.get_parent().expect("ancestor")]);
        }
    }
}

#[test]
fn a_view_panning_over_loaded_children_keeps_the_whole_set() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let grandchildren: Vec<_> = target
        .get_children()
        .iter()
        .flat_map(|child| child.get_children())
        .collect();
    let whole: HashSet<_> = grandchildren.iter().copied().collect();
    // Every window of the view over the terrain tile, from one tile to all of them.
    for start in 0..grandchildren.len() {
        for end in start + 1..=grandchildren.len() {
            let selected = selected(
                target,
                grandchildren[start..end].to_vec(),
                grandchildren.clone(),
            );
            assert_eq!(selected.len(), whole.len(), "window {start}..{end}");
            assert_eq!(selected.into_iter().collect::<HashSet<_>>(), whole);
        }
    }
}

#[test]
fn a_partly_loaded_level_retains_resident_children_in_canonical_order() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    let mut loaded = children[..3].to_vec();
    loaded.push(target);
    let expected = vec![target, children[0], children[1], children[2]];
    assert_eq!(
        selected(target, children[..2].to_vec(), loaded.clone()),
        expected
    );
    assert_eq!(selected(target, children[1..3].to_vec(), loaded), expected);
}

/// An eye in flight may never hold every tile it wants under a terrain tile, so a tile that
/// has arrived must not wait for the rest to show.
#[test]
fn an_eyes_mixed_lod_covering_shows_each_tile_over_its_ancestor_as_it_arrives() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let ancestor = target.get_parent().expect("ancestor");
    let children = target.get_children();
    let mut covering = children[..3].to_vec();
    covering.extend(children[3].get_children());
    for count in 0..=covering.len() {
        let mut loaded = covering[..count].to_vec();
        loaded.push(ancestor);
        let selected = selected_as(target, covering.clone(), loaded, Arrivals::OverStandIn);
        let expected: HashSet<_> = if count == covering.len() {
            covering.iter().copied().collect()
        } else {
            covering[..count]
                .iter()
                .copied()
                .chain([ancestor])
                .collect()
        };
        if count < covering.len() {
            assert_eq!(
                selected.first(),
                Some(&ancestor),
                "the stand-in is drawn first"
            );
        }
        assert_eq!(selected.len(), expected.len(), "{count} loaded");
        assert_eq!(
            selected.into_iter().collect::<HashSet<_>>(),
            expected,
            "{count} loaded"
        );
    }
}

#[test]
fn an_eyes_partial_children_without_an_ancestor_wait_for_complete_coverage() {
    let target = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = target.get_children();
    assert!(selected_as(
        target,
        children.to_vec(),
        children[..3].to_vec(),
        Arrivals::OverStandIn
    )
    .is_empty());
}

#[test]
fn missing_high_minzoom_overlay_settles_at_source_minzoom_and_marks_absent() {
    let target = WorldTileCoords::from((173, 390, 10_u8.into()));
    let covering: Vec<WorldTileCoords> = target
        .get_children()
        .into_iter()
        .flat_map(|c| c.get_children())
        .collect();
    let vfr_terminal = RasterSourceId::from("vfr_terminal");
    let mut missing = HashSet::new();
    for z12 in &covering {
        missing.insert(*z12);
    }
    for z11 in target.get_children() {
        missing.insert(z11);
    }
    // `request_system` stops missing_tile_fallback at source.minzoom (10), so z9 is never requested.
    missing.insert(target);

    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add_resource_query::<&LoadedTiles>(TileKind::Raster);
    world.resources.insert(sources);
    world.resources.insert(LoadedTiles::default());

    let shapes: Vec<_> = select_targets_as_with(
        std::iter::once(target),
        &world,
        &[(vfr_terminal.clone(), covering)],
        Arrivals::OverStandIn,
        &|src, coords, _| src == &vfr_terminal && missing.contains(&coords),
        &|src| if src == &vfr_terminal { 10 } else { 0 },
    )
    .pop()
    .expect("target")
    .1
    .into_iter()
    .filter(|s| s.raster_source.as_ref() == Some(&vfr_terminal))
    .collect();

    assert_eq!(shapes.len(), 1);
    assert!(
        shapes[0].absent,
        "high-minzoom overlay whose z10..12 chain is missing must settle as absent without waiting for z9"
    );
}

fn select_source_shapes(
    target: WorldTileCoords,
    source_id: &RasterSourceId,
    covering: Vec<WorldTileCoords>,
    loaded: Vec<WorldTileCoords>,
    missing: &HashSet<WorldTileCoords>,
    minzoom: u8,
) -> Vec<ShapeSource> {
    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add_resource_query::<&LoadedTiles>(TileKind::Raster);
    world.resources.insert(sources);
    world
        .resources
        .insert(LoadedTiles(loaded.into_iter().collect()));
    select_targets_as_with(
        std::iter::once(target),
        &world,
        &[(source_id.clone(), covering)],
        Arrivals::OverStandIn,
        &|src, coords, _| src == source_id && missing.contains(&coords),
        &|src| if src == source_id { minzoom } else { 0 },
    )
    .pop()
    .expect("target")
    .1
    .into_iter()
    .filter(|s| s.raster_source.as_ref() == Some(source_id))
    .collect()
}

#[test]
fn partial_high_minzoom_overlay_keeps_loaded_tiles_with_view_complete_false_while_loading() {
    let target = WorldTileCoords::from((146, 195, 9_u8.into()));
    let covering: Vec<WorldTileCoords> = target
        .get_children()
        .into_iter()
        .flat_map(|c| c.get_children())
        .flat_map(|c| c.get_children())
        .take(4)
        .collect();
    let vfr_terminal = RasterSourceId::from("vfr_terminal");
    let loaded = covering[..3].to_vec();
    let missing = HashSet::new();

    let shapes = select_source_shapes(
        target,
        &vfr_terminal,
        covering,
        loaded.clone(),
        &missing,
        10,
    );
    let coords: Vec<_> = shapes.iter().map(|s| s.coords).collect();
    assert_eq!(
        coords, loaded,
        "must keep loaded TAC children while 4th tile loads"
    );
    assert!(
        shapes.iter().all(|s| !s.absent && !s.view_complete),
        "partial in-flight overlay must stay view_complete=false so readiness holds existing drape"
    );
}

#[test]
fn settled_partial_footprint_descendant_level_stabilizes_panning_across_tac_border() {
    let target = WorldTileCoords::from((146, 195, 9_u8.into()));
    let z10_children = target.get_children();
    let grandchildren: Vec<WorldTileCoords> =
        z10_children.iter().flat_map(|c| c.get_children()).collect();
    let vfr_terminal = RasterSourceId::from("vfr_terminal");
    let loaded: HashSet<_> = grandchildren[..8].iter().copied().collect();
    let mut missing: HashSet<_> = grandchildren[8..].iter().copied().collect();
    missing.extend(z10_children[2..].iter().copied());

    let mut expected_set: Vec<_> = grandchildren[..8].to_vec();
    expected_set.sort_by_key(|c| (c.x, c.y));

    for start in 0..grandchildren.len() {
        for end in start + 1..=grandchildren.len() {
            let window = grandchildren[start..end].to_vec();
            let shapes = select_source_shapes(
                target,
                &vfr_terminal,
                window,
                loaded.iter().copied().collect(),
                &missing,
                10,
            );
            let mut got: Vec<_> = shapes.iter().map(|s| s.coords).collect();
            got.sort_by_key(|c| (c.x, c.y));
            assert_eq!(got, expected_set, "window {start}..{end}");
            assert!(shapes.iter().all(|s| !s.absent && s.view_complete));
        }
    }
}

#[test]
fn panning_to_missing_half_of_tac_border_tile_retains_loaded_descendants() {
    let target = WorldTileCoords::from((146, 195, 9_u8.into()));
    let z10_children = target.get_children();
    let grandchildren: Vec<WorldTileCoords> =
        z10_children.iter().flat_map(|c| c.get_children()).collect();
    let vfr_terminal = RasterSourceId::from("vfr_terminal");
    // Only part of the terrain tile is resident, some offscreen tiles are still unrequested,
    // and the visible frustum window only covers the 404 NE edge (whose z10 parent is also 404).
    let loaded = grandchildren[..4].to_vec();
    let mut missing: HashSet<_> = grandchildren[12..14].iter().copied().collect();
    missing.insert(z10_children[3]);
    let window = grandchildren[12..14].to_vec();

    let shapes = select_source_shapes(target, &vfr_terminal, window, loaded.clone(), &missing, 10);
    let coords: HashSet<_> = shapes.iter().map(|s| s.coords).collect();
    assert_eq!(coords, loaded.into_iter().collect());
    assert!(shapes.iter().all(|s| !s.absent && s.view_complete));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn depth_four_terrain_to_hidpi_raster_stabilizes_panning() {
    let target = WorldTileCoords::from((73, 97, 8_u8.into()));
    let z12_children: Vec<WorldTileCoords> = target
        .get_children()
        .into_iter()
        .flat_map(|c| c.get_children())
        .flat_map(|c| c.get_children())
        .flat_map(|c| c.get_children())
        .collect();
    assert_eq!(z12_children.len(), 256);
    let vfr_sectional = RasterSourceId::from("vfr_sectional");
    let loaded = z12_children[..160].to_vec();
    let missing: HashSet<_> = z12_children[160..].iter().copied().collect();

    let window_a = z12_children[0..64].to_vec();
    let window_b = z12_children[48..144].to_vec();
    let shapes_a = select_source_shapes(
        target,
        &vfr_sectional,
        window_a,
        loaded.clone(),
        &missing,
        0,
    );
    let shapes_b = select_source_shapes(target, &vfr_sectional, window_b, loaded, &missing, 0);
    let coords_a: Vec<_> = shapes_a.iter().map(|s| s.coords).collect();
    let coords_b: Vec<_> = shapes_b.iter().map(|s| s.coords).collect();
    assert_eq!(coords_a.len(), 160);
    assert_eq!(coords_a, coords_b);
}

#[test]
fn zoom_in_partial_z12_keeps_loaded_z11_instead_of_degrading_to_coarse_target() {
    let target = WorldTileCoords::from((292, 390, 10_u8.into()));
    let z11_children = target.get_children();
    let z12_covering: Vec<WorldTileCoords> =
        z11_children.iter().flat_map(|c| c.get_children()).collect();
    let mut loaded = vec![target];
    loaded.extend(z11_children);
    loaded.extend(z12_covering[..8].iter().copied());

    let together = selected_as(
        target,
        z12_covering.clone(),
        loaded.clone(),
        Arrivals::Together,
    );
    assert_eq!(
        together.iter().copied().collect::<HashSet<_>>(),
        z11_children.into_iter().collect::<HashSet<_>>()
    );
    assert!(
        !together.contains(&target),
        "must not fall back to blurry z10 parent when z11 children cover the terrain tile"
    );

    let over_stand_in = selected_as(target, z12_covering.clone(), loaded, Arrivals::OverStandIn);
    let expected_over: HashSet<_> = z11_children
        .into_iter()
        .chain(z12_covering[..8].iter().copied())
        .collect();
    assert_eq!(
        over_stand_in.iter().copied().collect::<HashSet<_>>(),
        expected_over
    );
    assert!(!over_stand_in.contains(&target));
}

#[test]
fn zoom_in_depth_three_keeps_finest_complete_per_quadrant() {
    let target = WorldTileCoords::from((146, 195, 9_u8.into()));
    let z10 = target.get_children();
    let z11: Vec<WorldTileCoords> = z10.iter().flat_map(|c| c.get_children()).collect();
    let z12: Vec<WorldTileCoords> = z11.iter().flat_map(|c| c.get_children()).collect();

    let mut loaded = vec![target];
    loaded.extend(z10);
    loaded.extend(z11.iter().copied());
    let full_z11 = selected(target, z12.clone(), loaded);
    assert_eq!(
        full_z11.iter().copied().collect::<HashSet<_>>(),
        z11.iter().copied().collect::<HashSet<_>>()
    );

    let mut mixed_loaded = vec![target];
    mixed_loaded.extend(z10);
    mixed_loaded.extend(z10[0].get_children());
    let mixed = selected(target, z12, mixed_loaded);
    let expected_mixed: HashSet<_> = z10[0]
        .get_children()
        .into_iter()
        .chain([z10[1], z10[2], z10[3]])
        .collect();
    assert_eq!(
        mixed.iter().copied().collect::<HashSet<_>>(),
        expected_mixed
    );
    assert!(!mixed.contains(&target));
}
