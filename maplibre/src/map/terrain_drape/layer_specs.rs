//! Layer specification collection and raster-aware target selection for terrain draping.

use crate::{
    coords::WorldTileCoords,
    io::tile_sources::RasterSourceId,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        tile_view_pattern::RasterCoverings,
    },
    style::Style,
    tcs::world::World,
    terrain::drape_targets::{
        is_drapeable, select_targets_as_with_depth as select_targets_as_with_depth_inner, Arrivals,
        ShapeSource, ShapeSpec, TargetSpec, VectorLayerSpec,
    },
    vector::VectorBufferPool,
};
#[cfg(feature = "raster")]
use crate::{
    hillshade::dem_layer_kind, io::tile_sources::RASTER_LAYER_TYPES,
    raster::resource::RasterResources,
};

/// Pairs every view tile with the source tiles that hold its data, checking raster missing state.
#[cfg(test)]
pub(crate) fn select_targets(
    coords: impl Iterator<Item = WorldTileCoords>,
    style: &Style,
    world: &World,
    raster_coverings: &RasterCoverings,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    select_targets_as(coords, style, world, raster_coverings, Arrivals::Together)
}

/// [`select_targets`] with the say over how a loading raster set shows.
#[cfg(test)]
pub(crate) fn select_targets_as(
    coords: impl Iterator<Item = WorldTileCoords>,
    style: &Style,
    world: &World,
    raster_coverings: &RasterCoverings,
    arrivals: Arrivals,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    select_targets_as_with_depth(
        coords,
        style,
        world,
        raster_coverings,
        arrivals,
        crate::terrain::drape_targets::DEFAULT_DESCENDANT_DEPTH,
    )
}

/// [`select_targets_as`] with an explicit descendant depth cap (e.g. `3` under steep pitch).
pub(crate) fn select_targets_as_with_depth(
    coords: impl Iterator<Item = WorldTileCoords>,
    style: &Style,
    world: &World,
    raster_coverings: &RasterCoverings,
    arrivals: Arrivals,
    max_descendant_depth: u8,
) -> Vec<(WorldTileCoords, Vec<ShapeSource>)> {
    select_targets_as_with_depth_inner(
        coords,
        world,
        raster_coverings,
        arrivals,
        max_descendant_depth,
        &source_tile_missing,
        &|source| source_min_zoom(style, source),
    )
}

fn source_min_zoom(style: &Style, source: &RasterSourceId) -> u8 {
    match source.name().and_then(|name| style.sources.get(name)) {
        Some(crate::style::source::Source::Raster(source)) => source.minzoom,
        Some(crate::style::source::Source::RasterDem(source)) => source.minzoom,
        _ => None,
    }
    .unwrap_or(0)
}

fn source_tile_missing(source: &RasterSourceId, coords: WorldTileCoords, world: &World) -> bool {
    #[cfg(feature = "raster")]
    {
        world
            .tiles
            .query::<&crate::raster::RasterLayersDataComponent>(coords)
            .is_some_and(|component| component.source_is_missing(source))
    }
    #[cfg(not(feature = "raster"))]
    {
        let _ = (source, coords, world);
        false
    }
}

/// Lists the drapeable layers each source tile currently holds.
pub(crate) fn collect_layer_specs(
    targets: Vec<(WorldTileCoords, Vec<ShapeSource>)>,
    style: &Style,
    world: &World,
    zoom: f64,
) -> Vec<TargetSpec> {
    let vector = world.resources.get::<Eventually<VectorBufferPool>>();
    #[cfg(feature = "raster")]
    let raster = world.resources.get::<Eventually<RasterResources>>();
    #[cfg(feature = "raster")]
    let paint_zoom = crate::tcs::paint_zoom::current_zoom(world, zoom);
    #[cfg(feature = "raster")]
    let raster_layers = visible_raster_layers(style, raster, zoom, paint_zoom);
    #[cfg(not(feature = "raster"))]
    let _ = style;
    targets
        .into_iter()
        .map(|(coords, shapes)| {
            #[cfg(feature = "raster")]
            let raster_ctx = (raster, raster_layers.as_slice());
            #[cfg(not(feature = "raster"))]
            let raster_ctx = ();
            build_target_spec(coords, shapes, vector, world, raster_ctx, zoom)
        })
        .collect()
}

#[cfg(feature = "raster")]
type RasterLayerRef = (String, u32, RasterSourceId, bool);

#[cfg(feature = "raster")]
pub(super) fn raster_layer_has_opacity(
    layer: &crate::style::layer::StyleLayer,
    raster: Option<&Eventually<RasterResources>>,
    paint_zoom: f64,
) -> bool {
    if dem_layer_kind(&layer.type_).is_some() {
        return true;
    }
    if let Some(Initialized(resources)) = raster
        && let Some(opacity) = resources.layer_opacity(&layer.id)
    {
        return opacity > 0.001;
    }
    match &layer.paint {
        Some(crate::style::layer::LayerPaint::Raster(paint)) => paint
            .raster_opacity
            .as_ref()
            .and_then(|prop| prop.evaluate_at_zoom(paint_zoom))
            .is_none_or(|opacity| opacity > 0.001),
        _ => true,
    }
}

#[cfg(not(feature = "raster"))]
pub(super) fn raster_layer_has_opacity<T>(
    _layer: &crate::style::layer::StyleLayer,
    _raster: Option<T>,
    _paint_zoom: f64,
) -> bool {
    true
}

#[cfg(feature = "raster")]
fn visible_raster_layers(
    style: &Style,
    raster: Option<&Eventually<RasterResources>>,
    zoom: f64,
    paint_zoom: f64,
) -> Vec<RasterLayerRef> {
    style
        .layers
        .iter()
        .filter(|layer| {
            RASTER_LAYER_TYPES.contains(&layer.type_.as_str())
                && layer.layer_blend().is_normal()
                && layer.is_visible_at(zoom)
                && raster_layer_has_opacity(layer, raster, paint_zoom)
        })
        .filter_map(|layer| {
            let Some(Initialized(resources)) = raster else {
                return None;
            };
            Some((
                layer.id.clone(),
                layer.index,
                resources.layer_source(&layer.id)?.clone(),
                dem_layer_kind(&layer.type_).is_some(),
            ))
        })
        .collect()
}

#[cfg(feature = "raster")]
type RasterCtx<'a> = (
    Option<&'a Eventually<RasterResources>>,
    &'a [RasterLayerRef],
);
#[cfg(not(feature = "raster"))]
type RasterCtx<'a> = ();

#[cfg(feature = "raster")]
fn shape_raster_layers(
    shape: &ShapeSource,
    (raster, raster_layers): RasterCtx<'_>,
) -> Vec<(String, u32, bool)> {
    if raster_layers.is_empty() {
        return Vec::new();
    }
    raster_layers
        .iter()
        .filter(|(_, _, source, _)| shape.raster_source.as_ref() == Some(source))
        .filter(|(id, _, _, _)| {
            matches!(
                raster,
                Some(Initialized(resources)) if resources.layer_texture(id, &shape.coords).is_some()
            )
        })
        .map(|(id, index, _, dem)| (id.clone(), *index, *dem))
        .collect()
}

#[cfg(not(feature = "raster"))]
fn shape_raster_layers(
    _shape: &ShapeSource,
    _raster_ctx: RasterCtx<'_>,
) -> Vec<(String, u32, bool)> {
    Vec::new()
}

fn build_target_spec(
    coords: WorldTileCoords,
    shapes: Vec<ShapeSource>,
    vector: Option<&Eventually<VectorBufferPool>>,
    world: &World,
    raster_ctx: RasterCtx<'_>,
    zoom: f64,
) -> TargetSpec {
    #[cfg(not(feature = "raster"))]
    let _ = world;
    let absent_sources = if shapes.iter().any(|shape| shape.absent) {
        shapes
            .iter()
            .filter(|shape| shape.absent)
            .filter_map(|shape| shape.raster_source.clone())
            .collect()
    } else {
        Vec::new()
    };
    let specs = shapes
        .into_iter()
        .filter(|shape| !shape.absent)
        .map(|shape| {
            let raster_layers = shape_raster_layers(&shape, raster_ctx);
            #[cfg(feature = "raster")]
            let empty_raster_source = shape
                .raster_source
                .as_ref()
                .filter(|src| {
                    raster_layers.is_empty()
                        && world
                            .tiles
                            .query::<&crate::raster::RasterLayersDataComponent>(shape.coords)
                            .is_some_and(|data| data.has_empty_source(src))
                })
                .cloned();
            #[cfg(not(feature = "raster"))]
            let empty_raster_source = None;
            ShapeSpec {
                view_complete: shape.view_complete,
                source: shape.coords,
                is_vector: shape.raster_source.is_none(),
                vector_layers: match (&shape.raster_source, vector) {
                    (None, Some(Initialized(pool))) => vector_layer_specs(pool, shape.coords, zoom),
                    _ => Vec::new(),
                },
                raster_layers,
                empty_raster_source,
            }
        })
        .collect();
    TargetSpec {
        coords,
        shapes: specs,
        absent_sources,
    }
}

fn vector_layer_specs(
    pool: &VectorBufferPool,
    source: WorldTileCoords,
    zoom: f64,
) -> Vec<VectorLayerSpec> {
    let Some(entries) = pool.as_ref().get_layers(source) else {
        return Vec::new();
    };
    let mut specs = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.style_layer.is_visible_at(zoom)
            && is_drapeable(&entry.style_layer.type_)
            && entry.style_layer.layer_blend().is_normal()
            && crate::vector::structures::kind(&entry.style_layer).is_none()
        {
            specs.push(VectorLayerSpec {
                id: entry.style_layer_id,
                index: entry.style_layer.index,
                is_line: entry.style_layer.type_ == "line",
                coords: entry.coords,
                content_revision: entry.content_revision(),
            });
        }
    }
    specs
}

#[cfg(all(test, feature = "raster"))]
mod tests;
