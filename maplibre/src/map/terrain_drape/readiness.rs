//! A cached drape is replaced only by a complete, uploaded set of visible layers.

use crate::{
    io::tile_sources::RASTER_LAYER_TYPES, render::tile_view_pattern::coverage::covers_target,
    style::Style, tcs::world::World, terrain::drape_targets::TargetSpec, vector::geometry_uploaded,
};
#[cfg(feature = "raster")]
use crate::{
    raster::resource::RasterResources,
    render::eventually::{Eventually, Eventually::Initialized},
};

#[cfg(feature = "raster")]
fn source_min_zoom(style: &Style, source: Option<&crate::io::tile_sources::RasterSourceId>) -> u8 {
    match source
        .and_then(|s| s.name())
        .and_then(|name| style.sources.get(name))
    {
        Some(crate::style::source::Source::Raster(source)) => source.minzoom,
        Some(crate::style::source::Source::RasterDem(source)) => source.minzoom,
        _ => None,
    }
    .unwrap_or(0)
}

#[cfg(not(feature = "raster"))]
fn source_min_zoom(
    _style: &Style,
    _source: Option<&crate::io::tile_sources::RasterSourceId>,
) -> u8 {
    0
}

pub(super) fn ready(
    spec: &TargetSpec,
    style: &Style,
    zoom: f64,
    world: &World,
    strict: bool,
) -> bool {
    let has_existing_drape = matches!(
        world
            .resources
            .get::<crate::render::eventually::Eventually<crate::terrain::resources::TerrainResources>>(),
        Some(crate::render::eventually::Eventually::Initialized(terrain))
            if terrain.drape_texture(spec.coords).is_some()
    );
    ready_with_existing_drape(spec, style, zoom, world, strict, has_existing_drape)
}

pub(super) fn ready_with_existing_drape(
    spec: &TargetSpec,
    style: &Style,
    zoom: f64,
    world: &World,
    strict: bool,
    has_existing_drape: bool,
) -> bool {
    let shapes_uploaded = !spec.shapes.is_empty()
        && spec.shapes.iter().all(|shape| {
            !shape.raster_layers.is_empty()
                || shape.empty_raster_source.is_some()
                || ((!strict || shape.source == spec.coords)
                    && geometry_uploaded(shape.source, world))
        });
    if !shapes_uploaded {
        return false;
    }

    let mut has_base_raster_cover = false;
    let mut layer_statuses: Vec<(bool, bool)> = Vec::new();
    let paint_zoom = crate::tcs::paint_zoom::current_zoom(world, zoom);
    #[cfg(feature = "raster")]
    let raster_resources = world.resources.get::<Eventually<RasterResources>>();
    #[cfg(not(feature = "raster"))]
    let raster_resources: Option<&()> = None;
    for layer in style.layers.iter().filter(|layer| {
        RASTER_LAYER_TYPES.contains(&layer.type_.as_str())
            && layer.is_visible_at(zoom)
            && super::layer_specs::raster_layer_has_opacity(layer, raster_resources, paint_zoom)
    }) {
        #[cfg(feature = "raster")]
        let layer_source = match world.resources.get::<Eventually<RasterResources>>() {
            Some(Initialized(resources)) => resources.layer_source(&layer.id),
            _ => None,
        };
        #[cfg(not(feature = "raster"))]
        let layer_source: Option<&crate::io::tile_sources::RasterSourceId> = None;

        let shapes: Vec<_> = spec
            .shapes
            .iter()
            .filter(|shape| {
                shape.raster_layers.iter().any(|(id, _, _)| id == &layer.id)
                    || (layer_source.is_some()
                        && shape.empty_raster_source.as_ref() == layer_source)
            })
            .collect();
        let sources: Vec<_> = shapes.iter().map(|shape| shape.source).collect();
        #[cfg(feature = "raster")]
        let absent = layer_source.is_some_and(|source| spec.absent_sources.contains(source));
        #[cfg(not(feature = "raster"))]
        let absent = true;
        let has_loaded_cover = !absent
            && (covers_target(spec.coords, &sources)
                || (!shapes.is_empty() && shapes.iter().all(|shape| shape.view_complete)));
        has_base_raster_cover |= has_loaded_cover;
        let covered = absent || has_loaded_cover;
        let deferrable_high_minzoom = !has_existing_drape
            && shapes.is_empty()
            && source_min_zoom(style, layer_source) > u8::from(spec.coords.z);
        layer_statuses.push((covered, deferrable_high_minzoom));
    }

    layer_statuses
        .into_iter()
        .all(|(covered, deferrable)| covered || (has_base_raster_cover && deferrable))
}

#[cfg(all(test, feature = "raster"))]
mod tests;
