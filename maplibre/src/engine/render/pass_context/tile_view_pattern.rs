//! Loaded tile coverage and per-frame metadata for stencil masks and tile draws.

#![deny(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub(crate) mod coverage;
mod pattern;

use std::{mem::size_of, ops::Range};

use cgmath::Matrix4;
pub use coverage::COMPLETE_CHILDREN_SEARCH_DEPTH;
pub(crate) use pattern::{
    compute_fast_memo_key, compute_memo_key, CoveringIndex, FastPatternKey, PatternDomainHooks,
    PatternEpochSnapshot, PatternMemoKey,
};
pub use pattern::{
    covering_shapes_for, RasterCoverings, TileMetadataOverflow, TileViewPattern,
    TileViewPatternMemo, CHILDREN_SEARCH_DEPTH, DEFAULT_TILE_VIEW_PATTERN_SIZE,
};

pub(crate) use crate::render::tile_availability::SourceTiles;
pub use crate::render::tile_availability::{HasTile, KindSources, QueryHasTile, ViewTileSources};
use crate::{
    coords::{WorldTileCoords, Zoom, ZoomLevel},
    io::tile_sources::{RasterSourceId, TileKind},
    render::resource::vertex_buffer::formats::ShaderTileMetadata,
};

/// Tile pattern backed by a wgpu metadata buffer and queue.
pub type WgpuTileViewPattern =
    TileViewPattern<crate::render::upload_queue::UploadQueue, wgpu::Buffer>;

pub use crate::render::DEFAULT_TILE_SIZE;

/// This defines the source tile shaped from which the content for the `target` is taken.
/// For example if the target is `(0, 0, 1)` (of [`ViewTile`]) , we might use
/// `SourceShapes::Parent((0, 0, 0))` as source.
/// Similarly if we have the target `(0, 0, 0)` we might use
/// `SourceShapes::Children((0, 0, 1), (0, 1, 1), (1, 0, 1), (1, 1, 1))` as sources.
#[derive(Debug, Clone)]
pub enum SourceShapes {
    /// Parent tile is the source. We construct the `target` from parts of a parent.
    Parent(TileShape),
    /// Children are the source. We construct the `target` from multiple children.
    Children(Vec<TileShape>),
    /// Source and target are equal, so no need to differentiate. We render the `source` shape
    /// exactly at the `target`.
    SourceEqTarget(TileShape),
    /// No data available so nothing to render
    None,
}

impl SourceShapes {
    fn for_each(&self, callback: &mut impl FnMut(&TileShape)) {
        match self {
            Self::Parent(source_shape) | Self::SourceEqTarget(source_shape) => {
                callback(source_shape)
            }
            Self::Children(source_shapes) => {
                for shape in source_shapes {
                    callback(shape)
                }
            }
            Self::None => {}
        }
    }

    fn for_each_mut(&mut self, callback: &mut impl FnMut(&mut TileShape)) {
        match self {
            Self::Parent(source_shape) | Self::SourceEqTarget(source_shape) => {
                callback(source_shape)
            }
            Self::Children(source_shapes) => {
                for shape in source_shapes {
                    callback(shape)
                }
            }
            Self::None => {}
        }
    }
}

/// Defines the `target` tile and the sources its data comes from. Vector and raster sources
/// have shapes of their own, as GL JS gives every source its own tile manager: a 256-pixel
/// raster source draws its four children into a view tile whose vector tile is the tile
/// itself.
#[derive(Debug, Clone)]
pub struct ViewTile {
    target: WorldTileCoords,
    vector: SourceShapes,
    raster: Vec<(RasterSourceId, SourceShapes)>,
}

impl ViewTile {
    /// Tile coordinate represented by this entry.
    pub fn coords(&self) -> WorldTileCoords {
        self.target
    }

    /// Visits vector shapes and each raster source's shapes, including shared coordinates.
    pub fn render<F>(&self, mut callback: F)
    where
        F: FnMut(&TileShape),
    {
        self.vector.for_each(&mut callback);
        for (_, shapes) in &self.raster {
            shapes.for_each(&mut callback);
        }
    }

    /// Visits the shapes drawn for one kind of source.
    pub fn render_kind<F>(&self, kind: TileKind, mut callback: F)
    where
        F: FnMut(&TileShape),
    {
        match kind {
            TileKind::Vector => self.vector.for_each(&mut callback),
            TileKind::Raster => {
                for (_, shapes) in &self.raster {
                    shapes.for_each(&mut callback);
                }
            }
        }
    }

    /// Visits only the shapes owned by one raster source.
    pub fn render_raster_source(
        &self,
        source: &RasterSourceId,
        mut callback: impl FnMut(&TileShape),
    ) {
        for (_, shapes) in self.raster.iter().filter(|(id, _)| id == source) {
            shapes.for_each(&mut callback);
        }
    }
}

/// Defines the exact location where a specific tile on the map is rendered. It defines the shape
/// of the tile with its location for the current zoom factor.
#[derive(Debug, Clone)]
pub struct TileShape {
    coords: WorldTileCoords,
    /// How many worlds from the tile's own this shape is drawn, for a copy of the world.
    pub(crate) wrap: i32,

    zoom_factor: f64,
    transform: Matrix4<f64>,

    buffer_range: Option<Range<wgpu::BufferAddress>>,
    /// The tile whose stencil mask this shape draws within, when it is drawn over that tile
    /// rather than in its own place in the pyramid.
    within: Option<WorldTileCoords>,
    /// Per-frame 7-bit stencil reference (`0..=123`) assigned during upload.
    stencil_reference: u8,
}

impl TileShape {
    fn new(coords: WorldTileCoords, zoom: Zoom) -> Self {
        Self {
            coords,
            wrap: 0,
            zoom_factor: zoom.scale_to_zoom_level(coords.z),
            transform: coords.transform_for_zoom(zoom),
            buffer_range: None,
            within: None,
            stencil_reference: coords.stencil_reference_value_3d(),
        }
    }

    /// The shape drawn inside `tile`'s mask, over that tile.
    #[cfg(feature = "raster")]
    fn within(mut self, tile: WorldTileCoords) -> Self {
        self.within = Some(tile);
        self.stencil_reference = tile.stencil_reference_value_3d();
        self
    }

    /// The tile whose stencil mask the shape draws within: its own, unless it is drawn over
    /// another tile.
    pub fn stencil_coords(&self) -> WorldTileCoords {
        self.within.unwrap_or(self.coords)
    }

    /// Active 7-bit stencil reference (`0..=123`) for clipping this shape's draws.
    pub fn stencil_reference(&self) -> u8 {
        self.stencil_reference
    }

    /// Assigns the 7-bit stencil reference (`0..=123`) used for this frame's upload.
    pub(crate) fn set_stencil_reference(&mut self, reference: u8) {
        self.stencil_reference = reference;
    }

    /// Whether the shape is drawn within another tile's mask and so needs none of its own.
    pub fn is_drawn_within_another(&self) -> bool {
        self.within.is_some()
    }

    /// Creates a shape whose metadata lives at an explicit buffer range, such as a drape entry.
    pub(crate) fn with_buffer_range(
        coords: WorldTileCoords,
        zoom: Zoom,
        buffer_range: Range<wgpu::BufferAddress>,
    ) -> Self {
        let mut shape = Self::new(coords, zoom);
        shape.buffer_range = Some(buffer_range);
        shape
    }

    /// Updates zoom scaling and tile transform in place while keeping coordinates and wrap.
    pub(crate) fn set_zoom(&mut self, zoom: Zoom) {
        self.zoom_factor = zoom.scale_to_zoom_level(self.coords.z);
        let tiles = 1_i64 << u32::from(u8::from(self.coords.z));
        let placed = WorldTileCoords {
            x: (i64::from(self.coords.x) + i64::from(self.wrap) * tiles) as i32,
            ..self.coords
        };
        self.transform = placed.transform_for_zoom(zoom);
    }

    /// The shape drawn `wrap` worlds over, where the view sees a copy of the world.
    fn wrapped(&mut self, wrap: i32, zoom: Zoom) {
        let tiles = 1_i64 << u32::from(u8::from(self.coords.z));
        let placed = WorldTileCoords {
            x: (i64::from(self.coords.x) + i64::from(wrap) * tiles) as i32,
            ..self.coords
        };
        self.wrap = wrap;
        self.transform = placed.transform_for_zoom(zoom);
    }

    fn set_buffer_range(&mut self, index: u64) {
        const STRIDE: u64 = size_of::<ShaderTileMetadata>() as u64;
        self.buffer_range = Some(index * STRIDE..(index + 1) * STRIDE);
    }

    fn clear_buffer_range(&mut self) {
        self.buffer_range = None;
    }

    /// Byte range populated by the latest upload, or `None` before upload or on overflow.
    /// The range is valid until the pattern buffer is uploaded again.
    pub fn buffer_range(&self) -> Option<Range<wgpu::BufferAddress>> {
        self.buffer_range.clone()
    }

    /// Tile coordinate represented by this entry.
    pub fn coords(&self) -> WorldTileCoords {
        self.coords
    }

    /// Whether both shapes draw the same tile at the same place. A world copy of a tile has
    /// the tile's coordinates but another place, and a parent standing in for several view
    /// tiles is one shape however many entries carry it.
    pub fn same_placement(&self, other: &Self) -> bool {
        self.coords == other.coords && self.transform == other.transform
    }

    /// Target sub-tile clip region when drawing a coarse fallback across child tiles.
    #[inline]
    pub fn within_tile(&self) -> Option<WorldTileCoords> {
        self.within
    }

    /// Extracts the compact `Copy` [`ShapeDrawData`] needed by render-phase items.
    #[inline]
    pub fn draw_data(&self) -> ShapeDrawData {
        let (buffer_start, buffer_len, has_buffer_range) = match &self.buffer_range {
            Some(range) => {
                let len = range.end.saturating_sub(range.start);
                match (u32::try_from(range.start), u16::try_from(len)) {
                    (Ok(start), Ok(len)) => (start, len, true),
                    _ => (0, 0, false),
                }
            }
            None => (0, 0, false),
        };
        let (within_x, within_y, within_z) = match self.within {
            Some(tile) => (tile.x, tile.y, u8::from(tile.z)),
            None => (0, 0, u8::MAX),
        };
        ShapeDrawData {
            coords_x: self.coords.x,
            coords_y: self.coords.y,
            within_x,
            within_y,
            buffer_start,
            wrap: self.wrap,
            buffer_len,
            coords_z: u8::from(self.coords.z),
            within_z,
            stencil_reference: self.stencil_reference,
            has_buffer_range,
        }
    }
}

/// Compact `Copy` draw descriptor extracted from [`TileShape`] for [`PhaseItem`](crate::render::render_phase::PhaseItem)s.
///
/// Drops [`TileShape`]'s 128-byte CPU `Matrix4<f64>` transform once its GPU metadata slot has
/// been uploaded, shrinking phase items onto a single cache line with zero `Drop` glue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeDrawData {
    coords_x: i32,
    coords_y: i32,
    within_x: i32,
    within_y: i32,
    buffer_start: u32,
    /// How many worlds from the tile's own this shape is drawn, for a copy of the world.
    pub(crate) wrap: i32,
    buffer_len: u16,
    coords_z: u8,
    within_z: u8,
    stencil_reference: u8,
    has_buffer_range: bool,
}

impl Default for ShapeDrawData {
    fn default() -> Self {
        Self {
            coords_x: 0,
            coords_y: 0,
            within_x: 0,
            within_y: 0,
            buffer_start: 0,
            wrap: 0,
            buffer_len: 0,
            coords_z: 0,
            within_z: u8::MAX,
            stencil_reference: 0,
            has_buffer_range: false,
        }
    }
}

impl ShapeDrawData {
    /// Builds draw metadata directly from a tile coordinate and pre-uploaded buffer range
    /// without constructing a temporary `TileShape` or `Matrix4<f64>`.
    #[inline]
    pub(crate) fn from_buffer_range(
        coords: WorldTileCoords,
        buffer_range: Range<wgpu::BufferAddress>,
    ) -> Self {
        let len = buffer_range.end.saturating_sub(buffer_range.start);
        let (buffer_start, buffer_len, has_buffer_range) =
            match (u32::try_from(buffer_range.start), u16::try_from(len)) {
                (Ok(start), Ok(len)) => (start, len, true),
                _ => (0, 0, false),
            };
        Self {
            coords_x: coords.x,
            coords_y: coords.y,
            within_x: 0,
            within_y: 0,
            buffer_start,
            wrap: 0,
            buffer_len,
            coords_z: u8::from(coords.z),
            within_z: u8::MAX,
            stencil_reference: coords.stencil_reference_value_3d(),
            has_buffer_range,
        }
    }

    /// Tile coordinate represented by this entry.
    #[inline]
    pub fn coords(&self) -> WorldTileCoords {
        WorldTileCoords {
            x: self.coords_x,
            y: self.coords_y,
            z: ZoomLevel::new(self.coords_z),
        }
    }

    /// Target sub-tile clip region when drawing a coarse fallback across child tiles.
    #[inline]
    pub fn within_tile(&self) -> Option<WorldTileCoords> {
        (self.within_z != u8::MAX).then(|| WorldTileCoords {
            x: self.within_x,
            y: self.within_y,
            z: ZoomLevel::new(self.within_z),
        })
    }

    /// Active 7-bit stencil reference (`0..=123`) for clipping this shape's draws.
    #[inline]
    pub fn stencil_reference(&self) -> u8 {
        self.stencil_reference
    }

    /// Whether the shape is drawn within another tile's mask and so needs none of its own.
    #[inline]
    pub fn is_drawn_within_another(&self) -> bool {
        self.within_z != u8::MAX
    }

    /// Byte range populated by the latest upload, or `None` before upload or on overflow.
    #[inline]
    pub fn buffer_range(&self) -> Option<Range<wgpu::BufferAddress>> {
        self.has_buffer_range.then_some(
            u64::from(self.buffer_start)..u64::from(self.buffer_start) + u64::from(self.buffer_len),
        )
    }

    /// Element index inside [`WgpuTileViewPattern::buffer`] for whole-buffer `first_instance` draws.
    #[inline]
    pub fn instance_index(&self) -> Option<u32> {
        if !self.has_buffer_range {
            return None;
        }
        u32::try_from(u64::from(self.buffer_start) / size_of::<ShaderTileMetadata>() as u64).ok()
    }
}

impl From<&TileShape> for ShapeDrawData {
    #[inline]
    fn from(shape: &TileShape) -> Self {
        shape.draw_data()
    }
}

impl From<TileShape> for ShapeDrawData {
    #[inline]
    fn from(shape: TileShape) -> Self {
        shape.draw_data()
    }
}

impl Default for TileShape {
    fn default() -> Self {
        Self::new(
            crate::coords::WorldTileCoords::default(),
            crate::coords::Zoom::default(),
        )
    }
}

#[cfg(test)]
mod tests;
