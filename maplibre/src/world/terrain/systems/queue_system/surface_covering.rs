//! Texture budgets do not change the mesh or DEM resolution under a surface.
use rustc_hash::FxHashMap;

pub(crate) use crate::terrain::coverage::SurfaceTiles;
use crate::{coords::WorldTileCoords, tcs::world::World, terrain::drape_targets::TargetSpec};

/// How many worlds over each surface tile is seen again: its copies beside the main world.
#[derive(Clone, Default)]
pub(crate) struct SurfaceCopies(pub FxHashMap<WorldTileCoords, Vec<i32>>);

impl SurfaceCopies {
    /// The copies of the world the view sees its tiles in, keyed by the tile they repeat.
    pub(crate) fn of(tiles: impl Iterator<Item = WorldTileCoords>) -> Self {
        let mut copies: FxHashMap<WorldTileCoords, Vec<i32>> = FxHashMap::default();
        for (tile, wrap) in tiles.filter_map(WorldTileCoords::wrapped) {
            if wrap != 0 {
                let wraps = copies.entry(tile).or_default();
                if !wraps.contains(&wrap) {
                    wraps.push(wrap);
                }
            }
        }
        Self(copies)
    }
}

pub(crate) fn coords_for_frame(
    world: &mut World,
    drapes: &[TargetSpec],
    sources: &[Option<WorldTileCoords>],
) -> (Vec<WorldTileCoords>, Vec<Option<WorldTileCoords>>) {
    let surfaces = world
        .resources
        .get::<SurfaceTiles>()
        .map(|surface| surface.0.clone())
        .unwrap_or_default();
    let cohort_enabled = world
        .resources
        .get::<super::cohort::TextureCohort>()
        .is_some_and(|state| state.enabled);
    if cohort_enabled {
        let coordinates: Vec<_> = drapes.iter().map(|drape| drape.coords).collect();
        if let Some(active) = super::cohort::active_sources(world, &coordinates, sources) {
            return super::cohort::surface_pieces(&surfaces, &active);
        }
    }
    let mapped = if surfaces.len() == drapes.len()
        && surfaces
            .iter()
            .zip(drapes)
            .all(|(surface, drape)| *surface == drape.coords)
    {
        sources.to_vec()
    } else {
        map_sources(&surfaces, drapes, sources)
    };
    expand_zoom_out_surfaces(world, surfaces, mapped)
}

#[cfg(test)]
pub(super) fn for_frame(
    world: &mut World,
    drapes: &[TargetSpec],
    sources: &[Option<WorldTileCoords>],
) -> (Vec<TargetSpec>, Vec<Option<WorldTileCoords>>) {
    let (surfaces, mapped) = coords_for_frame(world, drapes, sources);
    let specs = surfaces
        .into_iter()
        .map(|coords| TargetSpec {
            absent_sources: Vec::new(),
            coords,
            shapes: Vec::new(),
        })
        .collect();
    (specs, mapped)
}

fn map_sources(
    surfaces: &[WorldTileCoords],
    drapes: &[TargetSpec],
    sources: &[Option<WorldTileCoords>],
) -> Vec<Option<WorldTileCoords>> {
    let mut by_coords: FxHashMap<WorldTileCoords, Option<WorldTileCoords>> =
        FxHashMap::with_capacity_and_hasher(drapes.len(), Default::default());
    for (drape, &source) in drapes.iter().zip(sources) {
        by_coords.entry(drape.coords).or_insert(source);
    }
    surfaces
        .iter()
        .map(|&coords| {
            let mut current = Some(coords);
            while let Some(candidate) = current {
                if let Some(&source) = by_coords.get(&candidate) {
                    return source;
                }
                current = candidate.get_parent();
            }
            None
        })
        .collect()
}

fn expand_zoom_out_surfaces(
    world: &World,
    surfaces: Vec<WorldTileCoords>,
    mapped: Vec<Option<WorldTileCoords>>,
) -> (Vec<WorldTileCoords>, Vec<Option<WorldTileCoords>>) {
    use crate::{
        render::eventually::{Eventually, Eventually::Initialized},
        terrain::resources::TerrainResources,
    };
    let Some(Initialized(terrain)) = world.resources.get::<Eventually<TerrainResources>>() else {
        return (surfaces, mapped);
    };
    let needs_expansion = surfaces.iter().zip(&mapped).any(|(coords, source)| {
        source.is_none_or(|s| u8::from(coords.z).saturating_sub(u8::from(s.z)) > 2)
    });
    if !needs_expansion {
        return (surfaces, mapped);
    }
    let mut out_surfaces = Vec::with_capacity(surfaces.len());
    let mut out_sources = Vec::with_capacity(mapped.len());
    for (coords, source) in surfaces.into_iter().zip(mapped) {
        let distant_ancestor =
            source.is_some_and(|s| u8::from(coords.z).saturating_sub(u8::from(s.z)) > 2);
        if (!distant_ancestor && source.is_some()) || !has_descendant_drape(coords, terrain, 3) {
            out_surfaces.push(coords);
            out_sources.push(source);
        } else {
            subdivide_to_descendant_drapes(
                coords,
                source,
                terrain,
                3,
                &mut out_surfaces,
                &mut out_sources,
            );
        }
    }
    (out_surfaces, out_sources)
}

fn has_descendant_drape(
    coords: WorldTileCoords,
    terrain: &crate::terrain::resources::TerrainResources,
    depth: u8,
) -> bool {
    if depth == 0 || usize::from(u8::from(coords.z)) + 1 >= crate::coords::MAX_ZOOM {
        return false;
    }
    coords.get_children().into_iter().any(|child| {
        terrain.drape_texture(child).is_some() || has_descendant_drape(child, terrain, depth - 1)
    })
}

fn subdivide_to_descendant_drapes(
    coords: WorldTileCoords,
    fallback: Option<WorldTileCoords>,
    terrain: &crate::terrain::resources::TerrainResources,
    depth: u8,
    out_surfaces: &mut Vec<WorldTileCoords>,
    out_sources: &mut Vec<Option<WorldTileCoords>>,
) {
    if terrain.drape_texture(coords).is_some() {
        out_surfaces.push(coords);
        out_sources.push(Some(coords));
        return;
    }
    if depth == 0
        || usize::from(u8::from(coords.z)) + 1 >= crate::coords::MAX_ZOOM
        || !has_descendant_drape(coords, terrain, depth)
    {
        out_surfaces.push(coords);
        out_sources.push(fallback);
        return;
    }
    for child in coords.get_children() {
        subdivide_to_descendant_drapes(
            child,
            fallback,
            terrain,
            depth - 1,
            out_surfaces,
            out_sources,
        );
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn fit_metadata(
    specs: &[TargetSpec],
    ready: &mut [bool],
    remaining: usize,
) -> (usize, bool) {
    let all_redraw = vec![true; specs.len()];
    fit_metadata_with_redraw(specs, ready, &all_redraw, remaining)
}

/// Counts metadata slots consumed only by drapes that actually need a redraw this frame
/// (`needs_redraw[i] == true`), so already-resident unchanged drapes never starve new ones.
pub(crate) fn fit_metadata_with_redraw(
    specs: &[TargetSpec],
    ready: &mut [bool],
    needs_redraw: &[bool],
    mut remaining: usize,
) -> (usize, bool) {
    let mut needed_shapes = 0_usize;
    let mut clipped = false;
    for (idx, (spec, ready)) in specs.iter().zip(ready).enumerate() {
        if !*ready {
            continue;
        }
        if !needs_redraw.get(idx).copied().unwrap_or(true) {
            continue;
        }
        let len = spec.shapes.len();
        if len > remaining {
            *ready = false;
            clipped = true;
        } else {
            remaining -= len;
            needed_shapes += len;
        }
    }
    (needed_shapes, clipped)
}

#[cfg(test)]
mod tests;
