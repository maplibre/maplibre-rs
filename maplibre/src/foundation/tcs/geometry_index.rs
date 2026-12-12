//! Tile-local geometry and property storage for point queries.

#![deny(missing_docs)]

mod clip;
mod lazy_mvt;
mod lookup;
mod mesh;
mod processor;
pub mod wire;
use std::{collections::BTreeMap, sync::Arc};

use cgmath::{num_traits::Signed, Bounded};
use geo::{prelude::*, Distance, Euclidean};
use geo_types::{Coord, CoordFloat, LineString, Point, Polygon};
pub(crate) use lazy_mvt::register_mvt_materializer;
pub use lazy_mvt::LazyMvtIndex;
pub(crate) use lookup::properties_bytes;
pub use mesh::IndexedMesh;
pub use processor::IndexProcessor;
pub(crate) use processor::LayerIndexConfig;
use rstar::{Envelope, PointDistance, RTree, RTreeObject, AABB};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    coords::{
        InnerCoords, Quadkey, WorldCoords, WorldTileCoords, Zoom, ZoomLevel, EXTENT, TILE_SIZE,
    },
    style::expression::FeatureProperties,
    util::math::bounds_from_points,
};

struct StoredTileIndex {
    index: TileIndex,
    bytes: usize,
}

/// Query indexes keyed by canonical tile quadkeys; each tile has one replaceable entry for every
/// source that contributed to it.
pub struct GeometryIndex {
    index: FxHashMap<Quadkey, BTreeMap<Option<String>, StoredTileIndex>>,
    coords_map: FxHashMap<Quadkey, WorldTileCoords>,
    total_bytes: usize,
}

impl GeometryIndex {
    /// Creates an index with no tiles.
    pub fn new() -> Self {
        Self {
            index: FxHashMap::default(),
            coords_map: FxHashMap::default(),
            total_bytes: 0,
        }
    }

    /// Replaces the index a source holds at `coords`, leaving other sources' entries in place;
    /// unaddressable tile coordinates are ignored. A source is the style's name for it, or
    /// `None` for layers that name no source.
    pub fn index_tile(
        &mut self,
        coords: &WorldTileCoords,
        source: Option<String>,
        tile_index: TileIndex,
    ) {
        if let Some(key) = coords.build_quad_key() {
            let bytes = tile_index.approximate_bytes();
            self.coords_map.insert(key, *coords);
            if let Some(replaced) = self.index.entry(key).or_default().insert(
                source,
                StoredTileIndex {
                    index: tile_index,
                    bytes,
                },
            ) {
                self.total_bytes = self.total_bytes.saturating_sub(replaced.bytes);
            }
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }
    }

    /// The indexes of every source at `coords`, or `None` when the tile has none.
    pub fn tile_indexes(
        &self,
        coords: &WorldTileCoords,
    ) -> Option<impl Iterator<Item = (Option<&str>, &TileIndex)>> {
        let sources = self.index.get(&coords.build_quad_key()?)?;
        Some(
            sources
                .iter()
                .map(|(source, stored)| (source.as_deref(), &stored.index)),
        )
    }

    /// Every tile coordinate currently indexed by at least one source.
    pub fn indexed_coords(&self) -> impl Iterator<Item = WorldTileCoords> + '_ {
        self.coords_map.values().copied()
    }

    /// Forgets a tile's index when the tile leaves the store.
    pub fn remove(&mut self, coords: &WorldTileCoords) {
        if let Some(key) = coords.build_quad_key() {
            self.coords_map.remove(&key);
            if let Some(removed) = self.index.remove(&key) {
                let bytes: usize = removed.values().map(|stored| stored.bytes).sum();
                self.total_bytes = self.total_bytes.saturating_sub(bytes);
            }
        }
    }

    /// Memory the index holds, estimated from its geometries and properties.
    #[inline]
    pub fn approximate_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Estimated memory retained by one tile's geometries and query properties.
    #[inline]
    pub(crate) fn tile_bytes(&self, coords: WorldTileCoords) -> usize {
        coords
            .build_quad_key()
            .and_then(|key| self.index.get(&key))
            .map_or(0, |sources| sources.values().map(|s| s.bytes).sum())
    }

    /// Records the `Arc<FeatureProperties>` pointers already counted by [`Self::tile_bytes`] at
    /// `coords` so other tile components sharing those allocations do not double-count them.
    pub(crate) fn record_tile_property_ptrs(
        &self,
        coords: WorldTileCoords,
        seen: &mut FxHashSet<*const FeatureProperties>,
    ) {
        let Some(sources) = coords.build_quad_key().and_then(|key| self.index.get(&key)) else {
            return;
        };
        for stored in sources.values() {
            let mut record = |geom: &IndexedGeometry<f64>| {
                seen.insert(Arc::as_ptr(&geom.properties));
            };
            match &stored.index {
                TileIndex::Spatial { tree } => tree.iter().for_each(&mut record),
                TileIndex::Linear { list } => list.iter().for_each(&mut record),
                TileIndex::LazyMvt(lazy) => {
                    lazy.materialized_slice()
                        .into_iter()
                        .flatten()
                        .for_each(&mut record);
                }
            }
        }
    }

    /// Calls `f` on every indexed `Arc<FeatureProperties>` stored at `coords`.
    pub(crate) fn for_each_tile_property(
        &self,
        coords: WorldTileCoords,
        mut f: impl FnMut(&Arc<FeatureProperties>),
    ) {
        let Some(sources) = coords.build_quad_key().and_then(|key| self.index.get(&key)) else {
            return;
        };
        for stored in sources.values() {
            let mut visit = |geom: &IndexedGeometry<f64>| f(&geom.properties);
            match &stored.index {
                TileIndex::Spatial { tree } => tree.iter().for_each(&mut visit),
                TileIndex::Linear { list } => list.iter().for_each(&mut visit),
                TileIndex::LazyMvt(lazy) => {
                    lazy.materialized_slice()
                        .into_iter()
                        .flatten()
                        .for_each(&mut visit);
                }
            }
        }
    }

    /// Synchronizes runtime `feature-state` in-place across all indexed tiles of `source`,
    /// preserving shared `Arc<FeatureProperties>` identity across `memo`.
    pub(crate) fn sync_source_feature_state_with_memo(
        &mut self,
        source: &str,
        promote_id: Option<&crate::style::source::PromoteId>,
        source_state: Option<&crate::style::feature_state::SourceFeatureState>,
        memo: &mut crate::style::feature_state::FeatureStateArcMemo,
    ) {
        for sources in self.index.values_mut() {
            let Some(stored) = sources.get_mut(&Some(source.to_owned())) else {
                continue;
            };
            let mut any_changed = false;
            let mut sync_one = |geom: &mut IndexedGeometry<f64>| {
                let layer = (!geom.source_layer.is_empty()).then_some(geom.source_layer.as_ref());
                let promote_prop = promote_id.and_then(|p| p.property_for(layer));
                any_changed |= crate::style::feature_state::sync_arc_properties_feature_state(
                    &mut geom.properties,
                    geom.id,
                    promote_prop,
                    source_state,
                    layer,
                    memo,
                );
            };
            match &mut stored.index {
                TileIndex::Spatial { tree } => tree.iter_mut().for_each(&mut sync_one),
                TileIndex::Linear { list } => list.iter_mut().for_each(&mut sync_one),
                TileIndex::LazyMvt(lazy) => {
                    if let Some(list) = lazy.materialized_mut() {
                        list.iter_mut().for_each(&mut sync_one);
                    } else {
                        lazy.update_unmaterialized_state(
                            promote_id.cloned(),
                            source_state.cloned().map(Arc::new),
                        );
                    }
                }
            }
            if any_changed {
                let new_bytes = stored.index.approximate_bytes();
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(stored.bytes)
                    .saturating_add(new_bytes);
                stored.bytes = new_bytes;
            }
        }
    }

    /// Finds geometries at world pixels measured at `zoom`, in the tile at grid level `z`.
    ///
    /// Returns `None` if that tile has no index; an indexed tile with no hits yields `Some`
    /// of an empty vector. Does not search loaded ancestors, wrap coordinates, filter style
    /// layers, or sort by draw order. See [`TileIndex::point_query`] for hit tolerance.
    pub fn query_point(
        &self,
        world_coords: &WorldCoords,
        z: ZoomLevel,
        zoom: Zoom,
    ) -> Option<Vec<&IndexedGeometry<f64>>> {
        let world_tile_coords = world_coords.into_world_tile(z, zoom);

        if let Some(sources) = world_tile_coords
            .build_quad_key()
            .and_then(|key| self.index.get(&key))
        {
            let scale = zoom.scale_to_zoom_level(z);

            let delta_x = world_coords.x / TILE_SIZE * scale - world_tile_coords.x as f64;
            let delta_y = world_coords.y / TILE_SIZE * scale - world_tile_coords.y as f64;

            let x = delta_x * EXTENT;
            let y = delta_y * EXTENT;
            Some(
                sources
                    .values()
                    .flat_map(|stored| stored.index.point_query(InnerCoords { x, y }))
                    .collect(),
            )
        } else {
            None
        }
    }
}

impl Default for GeometryIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl maplibre_tcs::tiles::TileGeometryStore for GeometryIndex {
    fn remove_tile(&mut self, coords: &WorldTileCoords) {
        self.remove(coords);
    }
}

/// Geometries for one tile, stored either in input order or in a spatial tree.
pub enum TileIndex {
    /// Spatial storage; query hits are ordered by distance, with unspecified tie order.
    Spatial {
        /// Tree whose envelopes and geometry use the same tile-local units.
        tree: RTree<IndexedGeometry<f64>>,
    },
    /// Sequential storage; query hits retain their position in the list.
    Linear {
        /// Geometries in the order to return matching entries.
        list: Vec<IndexedGeometry<f64>>,
    },
    /// Deferred raw-MVT storage materialized on first query.
    LazyMvt(LazyMvtIndex),
}

impl TileIndex {
    /// Memory the tile's index holds, estimated from its geometries and properties.
    pub fn approximate_bytes(&self) -> usize {
        if let TileIndex::LazyMvt(lazy) = self {
            return lazy.approximate_bytes();
        }
        let mut shared = FxHashSet::default();
        let mut total = 0;
        let mut count = |geometry: &IndexedGeometry<f64>| {
            total += geometry.geometry_bytes();
            if shared.insert(Arc::as_ptr(&geometry.properties)) {
                total += properties_bytes(&geometry.properties);
            }
        };
        match self {
            TileIndex::Spatial { tree } => tree.iter().for_each(&mut count),
            TileIndex::Linear { list } => list.iter().for_each(&mut count),
            TileIndex::LazyMvt(_) => {}
        }
        total
    }

    /// Returns polygon interiors and lines within eight tile-local units of the point.
    ///
    /// Polygon boundaries and holes are excluded. Coordinates use the 4096-unit tile grid;
    /// the line tolerance is not a screen-pixel distance. No style visibility, layer order,
    /// or feature deduplication is applied; multipart features can yield several entries.
    pub fn point_query(&self, inner_coords: InnerCoords) -> Vec<&IndexedGeometry<f64>> {
        let point = Point::new(inner_coords.x, inner_coords.y);
        let coordinate: Coord<_> = point.into();
        let matches = |geometry: &&IndexedGeometry<f64>| match &geometry.exact {
            ExactGeometry::Polygon(exact) => exact.contains(&coordinate),
            ExactGeometry::LineString(exact) => exact.distance_2(&point) <= 64.0,
            ExactGeometry::Point(_) | ExactGeometry::Mesh(_) => false,
        };

        match self {
            TileIndex::Spatial { tree } => {
                tree.nearest_neighbor_iter(&point).filter(matches).collect()
            }
            TileIndex::Linear { list } => list.iter().filter(matches).collect(),
            TileIndex::LazyMvt(lazy) => lazy.geometries().iter().filter(matches).collect(),
        }
    }
}

/// What identifies the feature a geometry part belongs to: shared by all its parts.
#[derive(Debug, Clone, Default)]
pub struct FeatureMeta {
    /// Typed feature properties, shared by every part of the feature.
    pub properties: Arc<FeatureProperties>,
    /// The source layer the feature was read from.
    pub source_layer: Arc<str>,
    /// The feature's id, when the source assigned one.
    pub id: Option<u64>,
    /// The feature's place in its source layer, which orders query results top-down as GL JS
    /// orders them by feature index.
    pub feature_index: u32,
}

/// A nonempty tile-local geometry, its enclosing bounds and the feature it belongs to.
///
/// Callers constructing entries directly must provide finite coordinates and bounds enclosing
/// the complete geometry. Spatial distance queries use the geometry, including polygon holes.
#[derive(Debug, Clone)]
pub struct IndexedGeometry<T>
where
    T: CoordFloat + Bounded + Signed,
{
    /// Envelope enclosing `exact`, in the same coordinate units.
    pub bounds: AABB<Point<T>>,
    /// Geometry used for hit tests and spatial distance.
    pub exact: ExactGeometry<T>,
    /// Typed feature properties, shared by every part of the feature.
    pub properties: Arc<FeatureProperties>,
    /// The source layer the feature was read from.
    pub source_layer: Arc<str>,
    /// The feature's id, when the source assigned one.
    pub id: Option<u64>,
    /// The feature's place in its source layer, which orders query results top-down as GL JS
    /// orders them by feature index.
    pub feature_index: u32,
}

/// A single polygon, line or point part in tile-local coordinates.
#[derive(Debug, Clone)]
pub enum ExactGeometry<T>
where
    T: CoordFloat + Bounded + Signed,
{
    /// Polygon exterior and any interior holes.
    Polygon(Polygon<T>),
    /// Ordered vertices of a line.
    LineString(LineString<T>),
    /// One point, as each point of a multi-point is its own part.
    Point(Point<T>),
    /// Unclipped 3D triangle mesh from an MLT v2 `Meshes` layer.
    Mesh(IndexedMesh),
}

impl<T> IndexedGeometry<T>
where
    T: CoordFloat + Bounded + Signed + PartialOrd,
{
    /// Memory the geometry holds: its coordinates, and its properties, which parts of one
    /// feature share; [`TileIndex::approximate_bytes`] counts those once.
    pub fn approximate_bytes(&self) -> usize {
        self.geometry_bytes() + properties_bytes(&self.properties)
    }

    /// Memory of the geometry alone.
    pub(super) fn geometry_bytes(&self) -> usize {
        const TREE_OVERHEAD: usize = 32;
        let payload = match &self.exact {
            ExactGeometry::Polygon(polygon) => {
                (polygon.exterior().0.len()
                    + polygon.interiors().iter().map(|r| r.0.len()).sum::<usize>())
                    * std::mem::size_of::<Coord<T>>()
            }
            ExactGeometry::LineString(line) => line.0.len() * std::mem::size_of::<Coord<T>>(),
            ExactGeometry::Point(_) => std::mem::size_of::<Coord<T>>(),
            ExactGeometry::Mesh(mesh) => mesh.geometry_bytes(),
        };
        std::mem::size_of::<Self>() + payload + TREE_OVERHEAD
    }

    /// Builds an indexed polygon part when its exterior ring has finite, non-empty bounds.
    pub fn from_polygon(polygon: Polygon<T>, meta: FeatureMeta) -> Option<Self> {
        let (min, max) = bounds_from_points(polygon.exterior().points())?;

        Some(Self {
            exact: ExactGeometry::Polygon(polygon),
            bounds: AABB::from_corners(Point::from(min), Point::from(max)),
            properties: meta.properties,
            source_layer: meta.source_layer,
            id: meta.id,
            feature_index: meta.feature_index,
        })
    }

    /// Builds an indexed point part.
    pub fn from_point(point: Point<T>, meta: FeatureMeta) -> Option<Self> {
        Some(Self {
            exact: ExactGeometry::Point(point),
            bounds: AABB::from_corners(point, point),
            properties: meta.properties,
            source_layer: meta.source_layer,
            id: meta.id,
            feature_index: meta.feature_index,
        })
    }

    /// Builds an indexed line part when its vertices have finite, non-empty bounds.
    pub fn from_linestring(linestring: LineString<T>, meta: FeatureMeta) -> Option<Self> {
        let (min, max) = bounds_from_points(linestring.points())?;

        Some(Self {
            exact: ExactGeometry::LineString(linestring),
            bounds: AABB::from_corners(Point::from(min), Point::from(max)),
            properties: meta.properties,
            source_layer: meta.source_layer,
            id: meta.id,
            feature_index: meta.feature_index,
        })
    }
}

impl<T> RTreeObject for IndexedGeometry<T>
where
    T: CoordFloat + Bounded + Signed + PartialOrd,
{
    type Envelope = AABB<Point<T>>;

    fn envelope(&self) -> Self::Envelope {
        self.bounds
    }
}

impl<T> PointDistance for IndexedGeometry<T>
where
    T: geo::GeoFloat,
{
    fn distance_2(
        &self,
        point: &<Self::Envelope as Envelope>::Point,
    ) -> <<Self::Envelope as Envelope>::Point as rstar::Point>::Scalar {
        let distance = match &self.exact {
            ExactGeometry::Polygon(polygon) => Euclidean.distance(polygon, point),
            ExactGeometry::LineString(line) => Euclidean.distance(line, point),
            ExactGeometry::Point(at) => Euclidean.distance(at, point),
            ExactGeometry::Mesh(mesh) => {
                let d = mesh.distance_2d(
                    point.x().to_f64().unwrap_or(0.0),
                    point.y().to_f64().unwrap_or(0.0),
                );
                T::from(d).unwrap_or_else(T::zero)
            }
        };
        distance * distance
    }
}

#[cfg(test)]
mod tests;
