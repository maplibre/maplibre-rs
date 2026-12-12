//! Fast per-frame DEM lookup cache shared by 3D vector structure and landmark mesh elevation.

use std::cell::Cell;

use crate::{
    coords::{WorldTileCoords, ZoomLevel, EXTENT},
    tcs::{pyramid::TilePyramid, tiles::Tiles},
    terrain::{dem::dem_tile_coords, source::DemSource, DemTile, DemTileComponent},
};

const MAX_TILE_COORD: f64 = EXTENT * (1.0 - 1e-12);

type ResolvedDem<'a> = (WorldTileCoords, f64, &'a DemTile);
type LastDemLookup<'a> = (WorldTileCoords, Option<ResolvedDem<'a>>);

/// Pre-indexed view of every loaded [`DemTile`] in the world, avoiding repeated ECS
/// `tiles.query` lookups and `2_f64.powi` power calls per elevated vertex or mesh center.
pub(crate) struct DemLookup<'a> {
    dems: TilePyramid<&'a DemTile>,
    exaggeration: f64,
    minzoom: u8,
    maxzoom: u8,
    finest_zoom: u8,
    finest_scale: f64,
    last: Cell<Option<LastDemLookup<'a>>>,
}

impl<'a> DemLookup<'a> {
    /// Collects all loaded DEM tiles once for a batch of structure or mesh cache misses.
    pub(crate) fn build(tiles: &'a Tiles, dem: &DemSource) -> Self {
        let mut dems = TilePyramid::new();
        for coords in tiles
            .pyramid_of::<DemTileComponent>()
            .coords_coarse_to_fine()
        {
            if let Some(DemTileComponent::Loaded(tile)) = tiles.query::<&DemTileComponent>(coords) {
                dems.insert(coords, &**tile);
            }
        }
        let finest_zoom = dem.maxzoom.saturating_add(1).min(24);
        Self {
            dems,
            exaggeration: f64::from(dem.exaggeration),
            minzoom: dem.minzoom,
            maxzoom: dem.maxzoom,
            finest_zoom,
            finest_scale: 2_f64.powi(i32::from(finest_zoom)),
            last: Cell::new(None),
        }
    }

    /// Samples the finest loaded DEM height at Mercator coordinates `(mercator_x, mercator_y)` in
    /// `0..1`, matching [`crate::terrain::coverage::TerrainCoverageIndex::loaded_ground_cached`].
    #[inline]
    pub(crate) fn finest(&self, mercator_x: f64, mercator_y: f64) -> Option<f64> {
        if !(0.0..1.0).contains(&mercator_y) {
            return None;
        }
        let wrapped_x = mercator_x - mercator_x.floor();
        let finest_coords = WorldTileCoords {
            x: (wrapped_x * self.finest_scale).floor() as i32,
            y: (mercator_y * self.finest_scale).floor() as i32,
            z: ZoomLevel::new(self.finest_zoom),
        };
        let (dem_coords, dem_scale, dem) = self.resolve_dem(finest_coords)?;
        let x = ((wrapped_x * dem_scale - f64::from(dem_coords.x)) * EXTENT).min(MAX_TILE_COORD);
        let y = ((mercator_y * dem_scale - f64::from(dem_coords.y)) * EXTENT).min(MAX_TILE_COORD);
        Some(dem.elevation_at_tile_coords(x, y) * self.exaggeration)
    }

    #[inline]
    fn resolve_dem(
        &self,
        finest_coords: WorldTileCoords,
    ) -> Option<(WorldTileCoords, f64, &'a DemTile)> {
        if let Some((cached_key, cached_val)) = self.last.get()
            && cached_key == finest_coords
        {
            return cached_val;
        }
        let target = dem_tile_coords(finest_coords, self.minzoom, self.maxzoom)?;
        let resolved = self
            .dems
            .nearest_ancestor_or_self(target)
            .map(|(dem_coords, &dem)| {
                let dem_scale = 2_f64.powi(i32::from(u8::from(dem_coords.z)));
                (dem_coords, dem_scale, dem)
            });
        self.last.set(Some((finest_coords, resolved)));
        resolved
    }
}
