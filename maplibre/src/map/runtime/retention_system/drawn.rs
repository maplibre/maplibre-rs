//! The tiles the frame draws from.

use rustc_hash::FxHashSet;

use crate::{
    coords::WorldTileCoords,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        tile_view_pattern::WgpuTileViewPattern,
    },
    tcs::world::World,
};

/// The tiles the frame draws from, with the tiles whose shapes stand in for them.
pub(crate) fn drawn_tiles(world: &World) -> FxHashSet<WorldTileCoords> {
    let mut drawn = FxHashSet::default();
    if let Some(Initialized(pattern)) = world.resources.get::<Eventually<WgpuTileViewPattern>>() {
        for view_tile in pattern.iter() {
            drawn.insert(view_tile.coords());
            view_tile.render(|shape| {
                drawn.insert(shape.coords());
            });
        }
    }
    if let Some(covering) = world
        .resources
        .get::<crate::sdf::covering::SymbolCovering>()
    {
        drawn.extend(covering.tiles.iter().copied());
        drawn.extend(covering.held_tiles.iter().copied());
    }
    drawn
}
