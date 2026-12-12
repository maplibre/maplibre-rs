#![allow(clippy::expect_used, clippy::panic)]

use super::{fingerprint, DrapeCache, DrapeState, SourceContent, PARKED_TEXTURES};
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    terrain::drape_targets::{ShapeSpec, TargetSpec, VectorLayerSpec},
};

fn tile(x: i32, y: i32, z: u8) -> WorldTileCoords {
    WorldTileCoords {
        x,
        y,
        z: ZoomLevel::new(z),
    }
}

fn spec(coords: WorldTileCoords, sources: &[WorldTileCoords]) -> TargetSpec {
    TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: sources
            .iter()
            .map(|source| ShapeSpec {
                view_complete: false,
                source: *source,
                is_vector: false,
                vector_layers: vec![VectorLayerSpec {
                    id: crate::style::StyleLayerId::intern("water"),
                    index: 2,
                    is_line: false,
                    coords: *source,
                    content_revision: 1,
                }],
                raster_layers: vec![("osm".to_string(), 1, false)],
                empty_raster_source: None,
            })
            .collect(),
    }
}

fn counting_create(counter: &mut u32) -> impl FnOnce() -> u32 + '_ {
    move || {
        *counter = counter.wrapping_add(1);
        *counter
    }
}

#[test]
fn cache_hit_reuses_the_texture_and_skips_rendering() {
    let mut cache = DrapeCache::<u32>::default();
    let mut created = 0_u32;

    assert_eq!(
        cache.acquire(tile(1, 1, 3), 7, true, counting_create(&mut created)),
        DrapeState::New
    );
    assert_eq!(
        cache.acquire(tile(1, 1, 3), 7, true, counting_create(&mut created)),
        DrapeState::Unchanged
    );

    assert_eq!(created, 1);
    assert_eq!(cache.get(tile(1, 1, 3)), Some(&1));
}

#[test]
fn a_changed_fingerprint_redraws_into_the_same_texture() {
    let mut cache = DrapeCache::<u32>::default();
    let mut created = 0_u32;
    cache.acquire(tile(1, 1, 3), 7, true, counting_create(&mut created));

    assert_eq!(
        cache.acquire(tile(1, 1, 3), 8, true, counting_create(&mut created)),
        DrapeState::Changed
    );

    assert_eq!(created, 1, "no new texture");
    assert_eq!(cache.get(tile(1, 1, 3)), Some(&1));
}

#[test]
fn tiles_leaving_the_view_are_parked_and_hand_their_textures_on_once_parking_is_full() {
    let mut cache = DrapeCache::<u32>::default();
    let mut created = 0_u32;
    cache.acquire(tile(1, 1, 3), 1, true, counting_create(&mut created));
    cache.acquire(tile(2, 1, 3), 2, true, counting_create(&mut created));

    cache.retain(|coords| [tile(2, 1, 3)].contains(coords));
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.parked_len(), 1, "the leaving tile keeps its texture");
    assert_eq!(cache.free_len(), 0);
    assert_eq!(cache.get(tile(1, 1, 3)), None);

    assert_eq!(
        cache.acquire(tile(3, 1, 3), 3, true, counting_create(&mut created)),
        DrapeState::New
    );
    assert_eq!(
        created, 3,
        "a new tile gets a new texture while parking has room"
    );

    // Enough leaving tiles to fill the parking; the oldest hands its texture on.
    for x in 4..(4 + PARKED_TEXTURES as i32) {
        cache.acquire(tile(x, 1, 3), 1, true, counting_create(&mut created));
    }
    cache.retain(|_| false);
    assert_eq!(cache.parked_len(), PARKED_TEXTURES);
    assert_eq!(cache.free_len(), 3);
    let before = created;
    assert_eq!(
        cache.acquire(tile(1, 2, 3), 9, true, counting_create(&mut created)),
        DrapeState::New
    );
    assert_eq!(created, before, "the freed texture is reused");
}

/// Every layer loaded, or none.
struct Loaded(bool);

impl SourceContent for Loaded {
    fn vector_layer_revision(
        &self,
        _: WorldTileCoords,
        _: crate::style::StyleLayerId,
        cached_revision: u64,
    ) -> Option<u64> {
        self.0.then_some(cached_revision)
    }

    fn raster_revision(&self, _: WorldTileCoords, _: &str) -> Option<u64> {
        self.0.then_some(0)
    }

    fn raster_paint_fingerprint(&self, _: &str) -> Option<u64> {
        None
    }

    fn dem_layer_fingerprint(&self, _: &str) -> Option<u64> {
        None
    }
}

#[test]
fn fingerprint_follows_sources_layers_and_loaded_content_but_not_shape_order() {
    let clear = wgpu::Color::WHITE;
    let a = spec(tile(4, 4, 5), &[tile(8, 8, 6), tile(9, 8, 6)]);
    let reordered = spec(tile(4, 4, 5), &[tile(9, 8, 6), tile(8, 8, 6)]);
    let other_source = spec(tile(4, 4, 5), &[tile(8, 8, 6), tile(9, 9, 6)]);
    let mut other_layer = spec(tile(4, 4, 5), &[tile(8, 8, 6), tile(9, 8, 6)]);
    other_layer.shapes[0].raster_layers.clear();

    let base = fingerprint(&a, &Loaded(true), clear, 8.0);
    assert_eq!(fingerprint(&reordered, &Loaded(true), clear, 8.0), base);
    assert_ne!(fingerprint(&other_source, &Loaded(true), clear, 8.0), base);
    assert_ne!(fingerprint(&other_layer, &Loaded(true), clear, 8.0), base);
    assert_ne!(
        fingerprint(&a, &Loaded(false), clear, 8.0),
        base,
        "content arriving on the GPU changes the drape"
    );
    assert_ne!(
        fingerprint(&a, &Loaded(true), wgpu::Color::BLACK, 8.0),
        base
    );
    assert_ne!(
        fingerprint(
            &spec(tile(5, 4, 5), &[tile(8, 8, 6), tile(9, 8, 6)]),
            &Loaded(true),
            clear,
            8.0,
        ),
        base
    );

    struct PaintContent(Option<u64>);
    impl SourceContent for PaintContent {
        fn vector_layer_revision(
            &self,
            _: WorldTileCoords,
            _: crate::style::StyleLayerId,
            cached_revision: u64,
        ) -> Option<u64> {
            Some(cached_revision)
        }

        fn raster_revision(&self, _: WorldTileCoords, _: &str) -> Option<u64> {
            Some(1)
        }

        fn raster_paint_fingerprint(&self, _: &str) -> Option<u64> {
            self.0
        }

        fn dem_layer_fingerprint(&self, _: &str) -> Option<u64> {
            None
        }
    }
    let paint_a = fingerprint(&a, &PaintContent(Some(101)), clear, 8.0);
    let paint_b = fingerprint(&a, &PaintContent(Some(202)), clear, 8.0);
    assert_ne!(
        paint_a, paint_b,
        "raster paint changes (such as zoom-interpolated TAC opacity) must invalidate the drape"
    );
}

#[test]
fn a_deferred_tile_is_acquired_as_changed_on_the_next_frame() {
    let mut cache: DrapeCache<u32> = DrapeCache::default();
    let coords = WorldTileCoords {
        x: 1,
        y: 2,
        z: crate::coords::ZoomLevel::new(3),
    };
    assert_eq!(cache.acquire(coords, 7, true, || 0), DrapeState::New);
    assert_eq!(cache.acquire(coords, 7, true, || 0), DrapeState::Unchanged);
    cache.defer(coords, DrapeState::Changed);
    assert_eq!(cache.acquire(coords, 7, true, || 0), DrapeState::Changed);
    assert_eq!(cache.acquire(coords, 7, true, || 0), DrapeState::Unchanged);
    assert_eq!(cache.acquire(coords, 8, true, || 0), DrapeState::Changed);
}

#[test]
fn a_tile_that_leaves_the_view_and_returns_keeps_its_content() {
    let mut counter = 0;
    let mut cache = DrapeCache::default();
    assert_eq!(
        cache.acquire(tile(1, 1, 3), 7, true, counting_create(&mut counter)),
        DrapeState::New
    );
    cache.retain(|_| false);
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.parked_len(), 1);

    assert_eq!(
        cache.acquire(tile(1, 1, 3), 7, true, counting_create(&mut counter)),
        DrapeState::Unchanged,
        "the parked texture still holds the tile's content"
    );
    assert_eq!(counter, 1, "no texture was created for the return");
    cache.retain(|_| false);
    assert_eq!(
        cache.acquire(tile(1, 1, 3), 8, true, counting_create(&mut counter)),
        DrapeState::Changed,
        "content that changed while parked is drawn again into the same texture"
    );
    assert_eq!(counter, 1);
}

#[test]
fn a_texture_is_withheld_when_none_is_spare_and_the_budget_allows_no_new_one() {
    let mut cache: DrapeCache<u32> = DrapeCache::default();
    let mut created = 0_u32;
    let mut create = || {
        created = created.wrapping_add(1);
        created
    };
    assert_eq!(
        cache.acquire(tile(0, 0, 4), 1, true, &mut create),
        DrapeState::New
    );
    assert_eq!(
        cache.acquire(tile(1, 0, 4), 1, true, &mut create),
        DrapeState::New
    );
    // The first tile leaves the view: its texture is parked with its content.
    cache.retain(|coords| [tile(1, 0, 4)].contains(coords));
    assert_eq!(cache.total_textures(), 2);
    // With no new texture allowed, a third tile takes the parked one over.
    assert_eq!(
        cache.acquire(tile(2, 0, 4), 1, false, &mut create),
        DrapeState::New
    );
    assert_eq!(cache.total_textures(), 2);
    // Nothing is spare or parked now, so a fourth tile is withheld.
    assert_eq!(
        cache.acquire(tile(3, 0, 4), 1, false, &mut create),
        DrapeState::Withheld
    );
    assert!(cache.get(tile(3, 0, 4)).is_none());
    assert_eq!(created, 2, "no texture was created past the budget");
    // Shedding the spares drops what is parked and free.
    cache.retain(|_| false);
    cache.shed_spares();
    assert_eq!(cache.total_textures(), 0);
}

#[test]
fn deferred_new_textures_stay_hidden_across_frames_and_parking() {
    let mut cache = DrapeCache::<u32>::default();
    let coords = tile(1, 1, 3);
    for _ in 0..3 {
        let state = cache.acquire(coords, u64::MAX, true, || 123);
        assert_eq!(state, DrapeState::New);
        cache.defer(coords, state);
        assert!(cache.get(coords).is_none());
        cache.retain(|_| false);
    }
    assert_eq!(
        cache.acquire(coords, u64::MAX, true, || 456),
        DrapeState::New
    );
    assert_eq!(cache.get(coords), Some(&123));
    assert_eq!(
        cache.acquire(coords, u64::MAX, true, || 456),
        DrapeState::Unchanged
    );
}

#[test]
fn deferred_redraw_does_not_alias_a_different_fingerprint() {
    let mut cache = DrapeCache::<u32>::default();
    let coords = tile(1, 1, 3);
    cache.acquire(coords, 7, true, || 123);
    let state = cache.acquire(coords, 8, true, || 456);
    cache.defer(coords, state);
    assert_eq!(cache.get(coords), Some(&123));
    assert_eq!(cache.acquire(coords, 9, true, || 456), DrapeState::Changed);
}

#[test]
fn paint_changes_invalidate_cached_drapes_without_head_jitter_redraws() {
    let target = spec(tile(4, 4, 5), &[tile(4, 4, 5)]);
    let key = |zoom| fingerprint(&target, &Loaded(true), wgpu::Color::WHITE, zoom);
    assert_eq!(key(8.0), key(8.01));
    assert_ne!(key(8.0), key(8.5));
}

#[test]
fn a_drape_prepared_ahead_keeps_its_content_until_a_view_shows_its_tile() {
    let mut cache = DrapeCache::<u32>::default();
    let ahead = tile(1, 0, 4);
    assert_eq!(cache.acquire_ahead(ahead, 1, true, || 7), DrapeState::New);
    // The looser covering it follows shifts as the view moves; that alone draws nothing.
    assert_eq!(
        cache.acquire_ahead(ahead, 2, true, || 8),
        DrapeState::Unchanged
    );
    assert!(!cache.holds_shown(ahead));
    // Once a view shows the tile, its own fingerprint decides.
    assert_eq!(cache.acquire(ahead, 3, true, || 9), DrapeState::Changed);
    assert!(cache.holds_shown(ahead));
}

#[test]
fn only_drapes_a_view_has_shown_are_parked_when_their_tiles_leave() {
    let mut cache = DrapeCache::<u32>::default();
    let (shown, ahead) = (tile(0, 0, 4), tile(1, 0, 4));
    cache.acquire(shown, 1, true, || 1);
    cache.acquire_ahead(ahead, 1, true, || 2);
    cache.retain(|_| false);
    assert_eq!(
        cache.parked_len(),
        1,
        "the shown drape waits for its tile's return"
    );
    assert_eq!(
        cache.free_len(),
        1,
        "the unshown one gives its texture back"
    );
    assert_eq!(cache.acquire(shown, 1, false, || 3), DrapeState::Unchanged);
}

#[test]
fn a_view_takes_an_unshown_drape_s_texture_before_a_parked_one() {
    let mut cache = DrapeCache::<u32>::default();
    let (parked, ahead, needed) = (tile(0, 0, 4), tile(1, 0, 4), tile(2, 0, 4));
    cache.acquire(parked, 1, true, || 1);
    cache.retain(|_| false);
    cache.acquire_ahead(ahead, 1, true, || 2);
    assert_eq!(cache.acquire(needed, 1, false, || 3), DrapeState::New);
    assert_eq!(cache.get(needed), Some(&2));
    assert_eq!(
        cache.parked_len(),
        1,
        "the parked drape is kept for its tile"
    );
    // A drape prepared ahead takes neither from another prepared drape nor a parked one.
    assert_eq!(
        cache.acquire_ahead(tile(3, 0, 4), 1, false, || 4),
        DrapeState::Withheld
    );
}

#[test]
fn hard_max_drape_textures_caps_allocations_even_when_creation_is_allowed() {
    let mut cache = DrapeCache::<u32>::default();
    let mut created = 0_u32;
    for index in 0..(super::HARD_MAX_DRAPE_TEXTURES as i32 + 12) {
        cache.acquire(
            tile(index % 16, index / 16, 5),
            1,
            true,
            counting_create(&mut created),
        );
    }
    assert_eq!(created as usize, super::HARD_MAX_DRAPE_TEXTURES);
    assert_eq!(cache.total_textures(), super::HARD_MAX_DRAPE_TEXTURES);
}

#[test]
fn tiered_matching_upgrades_distant_tile_and_reuses_same_size_spares() {
    let mut cache = DrapeCache::<u32>::default();
    let focus = tile(1, 1, 5);
    let horizon = tile(4, 4, 5);

    assert_eq!(
        cache.acquire_ahead_matching(horizon, 10, true, |s| *s >= 256, |s| *s == 256, || 256),
        DrapeState::New
    );
    assert_eq!(cache.get(horizon), Some(&256));

    // Horizon tile moves into camera focus (`1024`): upgrades and recycles `256` into free list.
    assert_eq!(
        cache.acquire_matching(horizon, 10, true, |s| *s >= 1024, |s| *s == 1024, || 1024),
        DrapeState::New
    );
    assert_eq!(cache.get(horizon), Some(&1024));
    assert_eq!(cache.free_len(), 1);

    // Next horizon tile reuses the recycled `256` texture without creating a new one.
    let mut created_far = 0_u32;
    assert_eq!(
        cache.acquire_matching(
            focus,
            11,
            true,
            |s| *s >= 256,
            |s| *s == 256,
            || {
                created_far += 1;
                256
            }
        ),
        DrapeState::New
    );
    assert_eq!(created_far, 0, "recycled 256px spare must be reused");
    assert_eq!(cache.get(focus), Some(&256));
}

#[test]
fn undersized_tile_upgrades_when_cache_at_limit_and_may_create_false() {
    let mut cache = DrapeCache::<u32>::default();
    let target = tile(0, 0, 5);
    assert_eq!(
        cache.acquire_ahead_matching(target, 10, true, |s| *s >= 256, |s| *s == 256, || 256),
        DrapeState::New
    );
    for idx in 1..super::HARD_MAX_DRAPE_TEXTURES as i32 {
        assert_eq!(
            cache.acquire_matching(
                tile(idx % 16, idx / 16, 5),
                1,
                true,
                |_| true,
                |_| true,
                || 1024
            ),
            DrapeState::New
        );
    }
    assert_eq!(cache.total_textures(), super::HARD_MAX_DRAPE_TEXTURES);
    assert_eq!(cache.free_len(), 0);

    // Focusing the 256px tile with `may_create = false` must evict its undersized texture and
    // allocate the full-resolution replacement instead of pinning it at 256px forever.
    assert_eq!(
        cache.acquire_matching(target, 10, false, |s| *s >= 2048, |s| *s == 2048, || 2048),
        DrapeState::New
    );
    assert_eq!(cache.get(target), Some(&2048));
    assert_eq!(cache.total_textures(), super::HARD_MAX_DRAPE_TEXTURES);
}
