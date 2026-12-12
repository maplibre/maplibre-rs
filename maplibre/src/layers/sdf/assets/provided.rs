//! The tiles whose labels name provided images: which names they drew, at what pixel ratio,
//! and whether their worker still waits for some of them.
//!
//! A tile's worker lays its labels out at once with what is ready and keeps waiting for the
//! rest; the map keeps drawing frames while it does, so the labels it sends again when the
//! images arrive reach the screen of an otherwise idle map. A tile that leaves the view stops
//! its waiting worker. A tile is requested again only when its images must be made anew: its
//! namespace was invalidated, the display's pixel ratio changed, or a provider was
//! temporarily unavailable.

use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    coords::WorldTileCoords,
    io::{
        apc::{IntoMessage, Message, MessageTag},
        tile_retry::{self, RequestKind},
    },
    tcs::{tiles::TileComponent, world::World},
};

/// The wait before a tile whose provider was unavailable is requested again, doubling with
/// each unavailable request in a row up to [`RETRY_LAST`].
const RETRY_FIRST: Duration = Duration::from_secs(1);
/// The longest wait between requests of a tile whose provider stays unavailable.
const RETRY_LAST: Duration = Duration::from_secs(60);

/// Where a tile's worker is with the provided images its labels name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProvidedImagesState {
    /// Labels were sent with the images that were ready; the worker waits for the rest.
    Awaiting,
    /// Every image has an answer, and labels that gained one were sent again.
    Settled,
    /// A provider was temporarily unavailable; the tile is requested again after a back-off.
    Retry,
}

/// A worker's report on the provided images one tile's labels name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProvidedImagesReport {
    /// The tile.
    pub coords: WorldTileCoords,
    /// The request the report belongs to.
    pub attempt: Option<u64>,
    /// Legacy/flat provided names (used when `sources` is empty on full-tile reports).
    pub names: Vec<String>,
    /// Per-source provided names `(source_name, names)` reported for this request.
    #[serde(default)]
    pub sources: Vec<(String, Vec<String>)>,
    /// Whether only the sources listed in `sources` were processed (`only_sources` refresh).
    #[serde(default)]
    pub partial: bool,
    /// The pixel ratio the images were asked for.
    pub pixel_ratio: f32,
    /// Where the worker is.
    pub state: ProvidedImagesState,
}

/// Routes [`ProvidedImagesReport`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProvidedImagesTag;

impl MessageTag for ProvidedImagesTag {
    fn dyn_clone(&self) -> Box<dyn MessageTag> {
        Box::new(*self)
    }
}

impl ProvidedImagesReport {
    /// The tag reports travel under.
    pub fn message_tag() -> &'static dyn MessageTag {
        &ProvidedImagesTag
    }
}

impl IntoMessage for ProvidedImagesReport {
    fn into(self) -> Message {
        Message::new(Self::message_tag(), Box::new(self)).with_intermediate(true)
    }
}

/// Device pixels per layout pixel of the display, as the host reported it. Without it the
/// ratio is read from the surface and viewport sizes, which rounding makes slightly off.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplayPixelRatio(pub(crate) f32);

/// Records the display's pixel ratio, which provided images are made for.
pub(crate) fn set_pixel_ratio(world: &mut World, ratio: f64) {
    world.resources.insert(DisplayPixelRatio(ratio as f32));
}

/// The provided images of one tile's labels, keyed by vector/GeoJSON source name so partial
/// `only_sources` refreshes preserve provided images belonging to untouched sources.
#[derive(Default)]
pub(crate) struct TileProvidedImages {
    by_source: BTreeMap<String, Vec<String>>,
    pixel_ratio: f32,
    /// The request whose worker still waits for images.
    awaiting: Option<u64>,
    /// Requests in a row that found a provider unavailable, which the back-off doubles with.
    unavailable: u32,
}

impl TileComponent for TileProvidedImages {}

/// Records the display density class (`pixel_ratio > 1.0`) a tile's sprite icons were loaded for.
#[derive(Default)]
struct TileSpriteDensity {
    retina: bool,
    has_icons: bool,
}

impl TileComponent for TileSpriteDensity {}

/// Applies a worker's report, unless a newer request for the tile replaced the one it is from.
pub(crate) fn apply(world: &mut World, report: ProvidedImagesReport) {
    let coords = report.coords;
    if !tile_retry::accepts(world, coords, RequestKind::Vector, report.attempt) {
        return;
    }
    let has_any_reported = !report.names.is_empty()
        || report.sources.iter().any(|(_, names)| !names.is_empty())
        || report.state == ProvidedImagesState::Awaiting;
    if world.tiles.query::<&TileProvidedImages>(coords).is_none() {
        if !has_any_reported {
            return;
        }
        let Some(mut tile) = world.tiles.spawn_mut(coords) else {
            return;
        };
        tile.insert(TileProvidedImages::default());
    }
    let mut retry = None;
    if let Some(tile) = world.tiles.query_mut::<&mut TileProvidedImages>(coords) {
        if report.partial {
            for (source, names) in report.sources {
                if names.is_empty() {
                    tile.by_source.remove(&source);
                } else {
                    tile.by_source.insert(source, names);
                }
            }
        } else {
            tile.by_source.clear();
            if report.sources.is_empty() {
                if !report.names.is_empty() {
                    tile.by_source.insert(String::new(), report.names);
                }
            } else {
                for (source, names) in report.sources {
                    if !names.is_empty() {
                        tile.by_source.insert(source, names);
                    }
                }
            }
        }
        tile.pixel_ratio = report.pixel_ratio;
        tile.awaiting = (report.state == ProvidedImagesState::Awaiting)
            .then_some(report.attempt)
            .flatten();
        match report.state {
            ProvidedImagesState::Awaiting => {}
            ProvidedImagesState::Settled => tile.unavailable = 0,
            ProvidedImagesState::Retry => {
                retry = Some(RETRY_FIRST.saturating_mul(1 << tile.unavailable.min(6)));
                tile.unavailable = tile.unavailable.saturating_add(1);
            }
        }
    }
    if let Some(delay) = retry {
        tile_retry::retry_later(world, coords, RequestKind::Vector, delay.min(RETRY_LAST));
    }
    crate::render::frame_signals::mark_dirty(world);
}

/// Whether the tile's labels currently wait on unresolved provided images.
pub(crate) fn is_awaiting(world: &World, coords: WorldTileCoords) -> bool {
    world
        .tiles
        .query::<&TileProvidedImages>(coords)
        .is_some_and(|images| images.awaiting.is_some())
}

/// Whether the tile's labels draw provided images or still wait for some.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn uses_images(world: &World, coords: WorldTileCoords) -> bool {
    world
        .tiles
        .query::<&TileProvidedImages>(coords)
        .is_some_and(|images| {
            images.by_source.values().any(|names| !names.is_empty()) || images.awaiting.is_some()
        })
}

/// Whether a tile's worker still waits for images, so frames must keep coming to show them.
pub(crate) fn awaiting(world: &World) -> bool {
    world
        .tiles
        .pyramid_of::<TileProvidedImages>()
        .coords_coarse_to_fine()
        .any(|coords| {
            world
                .tiles
                .query::<&TileProvidedImages>(coords)
                .is_some_and(|images| images.awaiting.is_some())
        })
}

/// Notes that `coords` committed symbol geometry backed by sprite icons.
pub(crate) fn mark_sprite_icons(world: &mut World, coords: WorldTileCoords) {
    let retina = world
        .resources
        .get::<DisplayPixelRatio>()
        .is_some_and(|ratio| ratio.0 > 1.0);
    if let Some(density) = world.tiles.query_mut::<&mut TileSpriteDensity>(coords) {
        density.has_icons = true;
        return;
    }
    if let Some(mut tile) = world.tiles.spawn_mut(coords) {
        tile.insert(TileSpriteDensity {
            retina,
            has_icons: true,
        });
    }
}

/// Whether the tile drew provided images or sprite icons for another pixel ratio than `pixel_ratio`.
pub(crate) fn drawn_for_another_ratio(
    world: &World,
    coords: WorldTileCoords,
    pixel_ratio: f32,
) -> bool {
    let provided_mismatch = world
        .tiles
        .query::<&TileProvidedImages>(coords)
        .is_some_and(|images| {
            images.by_source.values().any(|names| !names.is_empty())
                && images.pixel_ratio != pixel_ratio
        });
    let sprite_mismatch = world
        .tiles
        .query::<&TileSpriteDensity>(coords)
        .is_some_and(|density| density.has_icons && density.retina != (pixel_ratio > 1.0));
    provided_mismatch || sprite_mismatch
}

/// Notes that a tile was requested anew for `pixel_ratio`, so it is not requested again for
/// that ratio before its worker reports, and forgets its wait, returning the attempt whose
/// worker waited: the new request reports its own images, and the old one's labels would be
/// refused. When `only_sources` is `Some`, only those sources' provided-image entries are
/// cleared while untouched sources retain both their provided image bookkeeping and sprite state.
pub(crate) fn restarted(
    world: &mut World,
    coords: WorldTileCoords,
    pixel_ratio: f32,
    only_sources: Option<&[String]>,
) -> Option<u64> {
    if only_sources.is_none() {
        if let Some(density) = world.tiles.query_mut::<&mut TileSpriteDensity>(coords) {
            density.retina = pixel_ratio > 1.0;
            density.has_icons = false;
        } else if let Some(mut tile) = world.tiles.spawn_mut(coords) {
            tile.insert(TileSpriteDensity {
                retina: pixel_ratio > 1.0,
                has_icons: false,
            });
        }
    }
    let images = world.tiles.query_mut::<&mut TileProvidedImages>(coords)?;
    images.pixel_ratio = pixel_ratio;
    // The new request reports the names it draws; a style or source update that dropped them leaves none.
    match only_sources {
        None => images.by_source.clear(),
        Some(sources) => {
            for source in sources {
                images.by_source.remove(source);
            }
        }
    }
    images.awaiting.take()
}

/// Stops the waiting workers of tiles no longer wanted, returning their attempts.
pub(crate) fn release_unwanted<S: std::hash::BuildHasher>(
    world: &mut World,
    wanted: &HashSet<WorldTileCoords, S>,
) -> Vec<u64> {
    let coords: Vec<WorldTileCoords> = world
        .tiles
        .pyramid_of::<TileProvidedImages>()
        .coords_coarse_to_fine()
        .filter(|coords| !wanted.contains(coords))
        .collect();
    let mut released = Vec::new();
    let mut interrupted = Vec::new();
    for coords in coords {
        if let Some(images) = world.tiles.query_mut::<&mut TileProvidedImages>(coords) {
            if let Some(attempt) = images.awaiting.take() {
                released.push(attempt);
                interrupted.push(coords);
            }
        }
    }
    if !interrupted.is_empty() {
        // Tiles interrupted mid-`lay_out_again` still carry their partial pre-image tessellation;
        // mark them due for a quiet refresh so they fetch complete icons when re-entering view.
        tile_retry::refresh_tiles(world, RequestKind::Vector, &interrupted);
    }
    released
}

/// Forgets the answers of `namespace` in `providers` and requests again the tiles that drew
/// them, returning how many: what a map does when a host invalidates a namespace.
pub(crate) fn invalidate_namespace(
    providers: Option<&crate::sdf::assets::ImageProviders>,
    world: &mut World,
    namespace: &str,
) -> usize {
    if let Some(providers) = providers {
        providers.invalidate(namespace);
    }
    invalidate(world, namespace)
}

/// Requests again the tiles whose labels name an image of `namespace`, returning how many.
pub(crate) fn invalidate(world: &mut World, namespace: &str) -> usize {
    let prefix = format!("{namespace}:");
    let tiles: Vec<WorldTileCoords> = world
        .tiles
        .pyramid_of::<TileProvidedImages>()
        .coords_coarse_to_fine()
        .filter(|coords| {
            world
                .tiles
                .query::<&TileProvidedImages>(*coords)
                .is_some_and(|images| {
                    images
                        .by_source
                        .values()
                        .flatten()
                        .any(|name| name.starts_with(&prefix))
                })
        })
        .collect();
    tile_retry::refresh_tiles(world, RequestKind::Vector, &tiles);
    tiles.len()
}

#[cfg(test)]
mod tests;
