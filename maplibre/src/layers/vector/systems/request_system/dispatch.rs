use std::{rc::Rc, sync::Arc};

use super::worker::fetch_vector_apc;
use crate::{
    environment::Environment,
    io::{
        apc::{AsyncProcedureCall, Input, ProcedureTag},
        frame_style::FrameStyle,
        tile_retry::{self, RequestKind},
    },
    kernel::Kernel,
    schedule::system::{SystemError, SystemResult},
    vector::{transferables::VectorTransferables, VectorLayerBucketComponent},
};

pub(super) fn request_tile<E: Environment, T: VectorTransferables>(
    kernel: &Rc<Kernel<E>>,
    coords: crate::coords::WorldTileCoords,
    style: &mut FrameStyle,
    world: &mut crate::tcs::world::World,
    (overscaled_zoom, pixel_ratio): (u8, f32),
    only_sources: Option<Vec<String>>,
    (vectors_disabled, symbols_disabled): (bool, bool),
) -> SystemResult {
    if world.tiles.spawn_mut(coords).is_none() {
        return Err(SystemError::InvalidTile { coords });
    }
    let refetch = tile_retry::due(world, coords, RequestKind::Vector);
    let attempt = tile_retry::next_attempt(world);
    let issued_for = only_sources.clone();
    let worker_style = style.filtered_worker_snapshot(vectors_disabled, symbols_disabled);
    // What the worker is asked to build: its style's non-symbol layers, for the refreshed
    // sources alone when the request is limited to them.
    let requested: Arc<[String]> = if only_sources.is_none() && !vectors_disabled {
        style.style().cached_vector_layer_ids()
    } else {
        vector_layer_ids(&worker_style, false, only_sources.as_deref())
    };
    let requested_symbols: Arc<[String]> = if symbols_disabled {
        Arc::from([])
    } else {
        vector_layer_ids(&worker_style, true, only_sources.as_deref())
    };
    kernel
        .apc()
        .call_tagged(
            ProcedureTag::FetchVector,
            Input {
                coords,
                style: worker_style,
                attempt,
                overscaled_zoom,
                pixel_ratio,
                only_sources,
                refetch,
            },
            fetch_vector_apc::<E::OffscreenKernelEnvironment, T, _>,
        )
        .map_err(|source| SystemError::TileRequest {
            kind: "vector",
            coords,
            source,
        })?;
    begin_vector_tile_request(world, coords, overscaled_zoom, requested, requested_symbols);
    tile_retry::started(
        world,
        coords,
        RequestKind::Vector,
        attempt,
        issued_for.as_deref(),
    );
    if let Some(replaced) =
        crate::sdf::provided::restarted(world, coords, pixel_ratio, issued_for.as_deref())
    {
        kernel.apc().cancel(replaced);
    }
    tracing::debug!(%coords, "vector tile request accepted");
    Ok(())
}

/// Ids of `style`'s vector-tile layers, symbol or non-symbol by `symbols`, limited to
/// `only_sources` when given.
fn vector_layer_ids(
    style: &crate::style::Style,
    symbols: bool,
    only_sources: Option<&[String]>,
) -> Arc<[String]> {
    style
        .layers
        .iter()
        .filter(|layer| {
            (layer.type_ == "symbol") == symbols
                && crate::style::mutation::from_vector_tiles(layer)
                && only_sources.is_none_or(|sources| {
                    layer
                        .source
                        .as_ref()
                        .is_some_and(|source| sources.contains(source))
                })
        })
        .map(|layer| layer.id.clone())
        .collect::<Vec<_>>()
        .into()
}

fn begin_vector_tile_request(
    world: &mut crate::tcs::world::World,
    coords: crate::coords::WorldTileCoords,
    overscaled_zoom: u8,
    requested: Arc<[String]>,
    requested_symbols: Arc<[String]>,
) {
    let prev_done_zoom = world
        .tiles
        .query::<&VectorLayerBucketComponent>(coords)
        .filter(|tile| tile.done && !tile.failed && tile.overscaled_zoom != overscaled_zoom)
        .map(|tile| tile.overscaled_zoom);
    crate::vector::content::begin(world, coords, requested, requested_symbols);
    if let Some(prev_zoom) = prev_done_zoom
        && let Some(replacements) = world
            .tiles
            .query_mut::<&mut crate::vector::content::LayerReplacements>(coords)
    {
        replacements.previous_overscaled_zoom = Some(prev_zoom);
    }
    if let Some(tile) = world
        .tiles
        .query_mut::<&mut VectorLayerBucketComponent>(coords)
    {
        tile.overscaled_zoom = overscaled_zoom;
    }
}

/// Whether tiles are laid out for the zoom they are magnified to: layout and filter
/// expressions are evaluated at that zoom, and labels along a line space themselves by it.
pub fn depends_on_overscaling(style: &crate::style::Style) -> bool {
    style.layers.iter().any(|layer| layer.paint.is_some())
}

/// Skips redundant `overscaled_zoom` re-layouts on already-committed `maxzoom` tiles during
/// rapid wheel/pinch zoom so destination zoom performs one clean re-layout when motion slows.
pub(super) fn should_defer_overscaled_relayout(
    world: &mut crate::tcs::world::World,
    style: &crate::style::Style,
    coords: crate::coords::WorldTileCoords,
    (rapid_zoom, max_zoom, magnifies, overscaled_zoom, pixel_ratio): (
        bool,
        Option<u8>,
        bool,
        u8,
        f32,
    ),
) -> bool {
    if !rapid_zoom || !magnifies {
        return false;
    }
    let Some(max_z) = max_zoom else {
        return false;
    };
    if u8::from(coords.z) < max_z || overscaled_zoom < max_z {
        return false;
    }
    let Some(tile) = world.tiles.query::<&VectorLayerBucketComponent>(coords) else {
        return false;
    };
    tile.done
        && !tile.failed
        && tile.overscaled_zoom >= max_z
        && !crate::sdf::provided::drawn_for_another_ratio(world, coords, pixel_ratio)
        && !tile_retry::due(world, coords, RequestKind::Vector)
        && !style.has_active_transitions()
}
