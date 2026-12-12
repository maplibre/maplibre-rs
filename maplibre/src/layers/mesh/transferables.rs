//! Worker message contracts for MLT v2 3D landmark mesh payloads.

#![deny(missing_docs)]

use std::fmt::{Debug, Formatter};

use crate::{
    coords::WorldTileCoords,
    io::{
        apc::{IntoMessage, Message, MessageTag},
        vector_tile::MeshHeightMode,
    },
    mesh::{AvailableMeshLayerBucket, MeshFeatureSpan},
    render::{
        resource::{IndexDataType, OverAlignedVertexBuffer},
        shaders::{FillShaderFeatureMetadata, MeshVertex},
    },
};

/// Tag identifying [`DefaultMeshLayerTessellated`] messages across worker boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct MeshMessageTag;

impl MessageTag for MeshMessageTag {
    fn dyn_clone(&self) -> Box<dyn MessageTag> {
        Box::new(*self)
    }
}

/// Owned 3D landmark mesh geometry, vertex colors, and per-feature spans built by a tile worker.
pub struct MeshLayerPayload {
    /// Tile-grid coordinates owning the local 4096 coordinate space.
    pub coords: WorldTileCoords,
    /// Source layer name inside the MLT v2 tile.
    pub source_layer: String,
    /// Style layer identifier whose filter and paint produced this payload.
    pub style_layer_id: String,
    /// Vertical datum of the stored vertex elevations.
    pub height_mode: MeshHeightMode,
    /// Interleaved 16-byte [`MeshVertex`] vertices and triangle indices.
    pub buffer: OverAlignedVertexBuffer<MeshVertex, IndexDataType>,
    /// Per-vertex encoded sRGB surface colors matching `buffer.vertices`.
    pub vertex_colors: Vec<FillShaderFeatureMetadata>,
    /// Per-feature spans used for `Ground` DEM offsets and ancestor quadrant filtering.
    pub features: Vec<MeshFeatureSpan>,
}

impl MeshLayerPayload {
    /// Builds an empty mesh payload (`usable_indices == 0`) that clears any resident GPU geometry.
    pub fn empty(
        coords: WorldTileCoords,
        source_layer: impl Into<String>,
        style_layer_id: impl Into<String>,
    ) -> Self {
        Self {
            coords,
            source_layer: source_layer.into(),
            style_layer_id: style_layer_id.into(),
            height_mode: MeshHeightMode::Absolute,
            buffer: OverAlignedVertexBuffer::empty(),
            vertex_colors: Vec::new(),
            features: Vec::new(),
        }
    }
}

/// Worker-to-renderer transfer contract for one 3D landmark mesh style layer.
pub trait MeshLayerTessellated: IntoMessage + Debug + Send {
    /// Identifies this backend's mesh payload for message dispatch.
    fn message_tag() -> &'static dyn MessageTag;

    /// Packs a worker-built [`MeshLayerPayload`] into this backend's transfer representation.
    fn build_from(payload: MeshLayerPayload) -> Self
    where
        Self: Sized;

    /// Tile-grid coordinates whose local space contains the mesh geometry.
    fn coords(&self) -> WorldTileCoords;

    /// Whether there are no usable draw indices, excluding alignment padding.
    fn is_empty(&self) -> bool;

    /// Style entry identifier whose paint and filter produced this bucket.
    fn style_layer_id(&self) -> &str;

    /// Consumes the message into a renderer-owned [`AvailableMeshLayerBucket`].
    fn to_bucket(self) -> AvailableMeshLayerBucket;
}

/// Selects the 3D landmark mesh message type used by [`MeshPlugin`](crate::mesh::MeshPlugin).
pub trait MeshTransferables: Copy + Clone + 'static {
    /// Tessellated 3D landmark mesh payload.
    type MeshLayerTessellated: MeshLayerTessellated;
}

/// Owned Rust 3D landmark mesh message passed without serialization between threads.
pub struct DefaultMeshLayerTessellated {
    /// Tile-grid coordinates whose local space contains the mesh geometry.
    pub coords: WorldTileCoords,
    /// Source layer name inside the MLT v2 tile.
    pub source_layer: String,
    /// Style layer identifier whose filter and paint produced this payload.
    pub style_layer_id: String,
    /// Vertical datum of the stored vertex elevations.
    pub height_mode: MeshHeightMode,
    /// Interleaved 16-byte [`MeshVertex`] vertices and triangle indices.
    pub buffer: OverAlignedVertexBuffer<MeshVertex, IndexDataType>,
    /// Per-vertex encoded sRGB surface colors matching `buffer.vertices`.
    pub vertex_colors: Vec<FillShaderFeatureMetadata>,
    /// Per-feature spans used for `Ground` DEM offsets and ancestor quadrant filtering.
    pub features: Vec<MeshFeatureSpan>,
}

impl Debug for DefaultMeshLayerTessellated {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DefaultMeshLayerTessellated({}, {})",
            self.coords, self.style_layer_id
        )
    }
}

impl IntoMessage for DefaultMeshLayerTessellated {
    fn into(self) -> Message {
        Message::new(Self::message_tag(), Box::new(self)).with_intermediate(true)
    }
}

impl MeshLayerTessellated for DefaultMeshLayerTessellated {
    fn message_tag() -> &'static dyn MessageTag {
        &MeshMessageTag
    }

    fn build_from(payload: MeshLayerPayload) -> Self {
        Self {
            coords: payload.coords,
            source_layer: payload.source_layer,
            style_layer_id: payload.style_layer_id,
            height_mode: payload.height_mode,
            buffer: payload.buffer,
            vertex_colors: payload.vertex_colors,
            features: payload.features,
        }
    }

    fn coords(&self) -> WorldTileCoords {
        self.coords
    }

    fn is_empty(&self) -> bool {
        self.buffer.usable_indices == 0
    }

    fn style_layer_id(&self) -> &str {
        &self.style_layer_id
    }

    fn to_bucket(self) -> AvailableMeshLayerBucket {
        AvailableMeshLayerBucket {
            coords: self.coords,
            source_layer: self.source_layer,
            style_layer_id: self.style_layer_id,
            height_mode: self.height_mode,
            buffer: self.buffer,
            vertex_colors: self.vertex_colors,
            features: self.features,
            cpu_released: false,
        }
    }
}
