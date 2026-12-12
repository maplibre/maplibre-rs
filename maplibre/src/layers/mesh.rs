//! MLT v2 3D landmark mesh tessellation, DEM grounding, GPU upload, and rendering.

#![deny(missing_docs)]

use std::{marker::PhantomData, ops::Range, rc::Rc};

use crate::{
    coords::WorldTileCoords,
    environment::Environment,
    kernel::Kernel,
    plugin::Plugin,
    render::{
        eventually::Eventually,
        resource::{BufferPool, IndexDataType, OverAlignedVertexBuffer},
        shaders::{FillShaderFeatureMetadata, MeshVertex, ShaderLayerMetadata},
    },
    schedule::{system::SystemContainer, RenderStageLabel, Schedule},
    tcs::{tiles::TileComponent, world::World},
};

#[cfg(feature = "mlt")]
pub mod build;
mod elevation;
mod systems;
pub mod transferables;

pub use transferables::{
    DefaultMeshLayerTessellated, MeshLayerPayload, MeshLayerTessellated, MeshTransferables,
};

pub use crate::io::vector_tile::MeshHeightMode;

/// GPU geometry and paint pool for MLT v2 3D landmark meshes.
pub type MeshBufferPool = BufferPool<
    crate::render::upload_queue::UploadQueue,
    wgpu::Buffer,
    MeshVertex,
    IndexDataType,
    ShaderLayerMetadata,
    FillShaderFeatureMetadata,
>;

const _: fn(MeshBufferPool) -> crate::render::pass_refs::MeshPoolRef = |pool| pool;

#[derive(Default)]
pub(crate) struct MeshModePipelines {
    pub(crate) opaque: Option<wgpu::RenderPipeline>,
    pub(crate) depth: Option<wgpu::RenderPipeline>,
    pub(crate) color: Option<wgpu::RenderPipeline>,
}

#[derive(Default)]
pub(crate) struct MeshPipeline {
    pub(crate) flat: Option<MeshModePipelines>,
    pub(crate) globe: Option<MeshModePipelines>,
    pub(crate) clear_mark: Option<wgpu::RenderPipeline>,
}

impl MeshPipeline {
    #[inline]
    pub(crate) fn for_globe(&self, globe: bool) -> Option<&MeshModePipelines> {
        if globe {
            self.globe.as_ref()
        } else {
            self.flat.as_ref()
        }
    }

    #[inline]
    pub(crate) fn slot_mut(&mut self, globe: bool) -> &mut Option<MeshModePipelines> {
        if globe {
            &mut self.globe
        } else {
            &mut self.flat
        }
    }
}

/// Per-feature geometry spans retained for rigid-body DEM grounding and ancestor quadrant filtering.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshFeatureSpan {
    /// Exact `(x, y)` bounding-box midpoint on the canonical 4096 tile grid.
    pub bbox_center: [f32; 2],
    /// Vertex slice `[start, end)` owned by this feature inside the bucket's vertex buffer.
    pub vertex_range: Range<u32>,
    /// Index slice `[start, end)` owned by this feature inside the bucket's index buffer.
    pub index_range: Range<u32>,
}

/// Worker-produced 3D landmark mesh bucket for one tile and style layer.
#[derive(Clone)]
pub struct AvailableMeshLayerBucket {
    /// Tile-grid coordinates owning the local 4096 coordinate space.
    pub coords: WorldTileCoords,
    /// Source layer name inside the MLT v2 tile.
    pub source_layer: String,
    /// Style layer identifier whose filter and paint built this bucket.
    pub style_layer_id: String,
    /// Vertical datum of the stored vertex elevations (`Absolute` MSL or `Ground` DEM midpoint).
    pub height_mode: MeshHeightMode,
    /// Interleaved 16-byte [`MeshVertex`] vertices and triangle indices.
    pub buffer: OverAlignedVertexBuffer<MeshVertex, IndexDataType>,
    /// Per-vertex encoded sRGB surface colors matching `buffer.vertices`.
    pub vertex_colors: Vec<FillShaderFeatureMetadata>,
    /// Per-feature spans used for `Ground` DEM offsets and unclipped ancestor quadrant culling.
    pub features: Vec<MeshFeatureSpan>,
    /// Whether CPU geometry has already been released after an `Absolute` GPU upload.
    pub cpu_released: bool,
}

impl AvailableMeshLayerBucket {
    /// Releases CPU vertex, index, and color vectors once resident in [`MeshBufferPool`].
    /// `Ground` buckets retain CPU vertices so streaming DEM arrivals can re-offset in place.
    pub fn release_cpu_geometry_if_absolute(&mut self) {
        if self.height_mode != MeshHeightMode::Absolute || self.cpu_released {
            return;
        }
        self.buffer.release_cpu_geometry();
        self.vertex_colors = Vec::new();
        self.cpu_released = true;
    }

    /// Estimated heap bytes held on the CPU by this bucket.
    pub fn cpu_bytes(&self) -> usize {
        use std::mem::size_of;
        self.buffer
            .vertices
            .capacity()
            .saturating_mul(size_of::<MeshVertex>())
            .saturating_add(
                self.buffer
                    .indices
                    .capacity()
                    .saturating_mul(size_of::<IndexDataType>()),
            )
            .saturating_add(
                self.vertex_colors
                    .capacity()
                    .saturating_mul(size_of::<FillShaderFeatureMetadata>()),
            )
            .saturating_add(
                self.features
                    .capacity()
                    .saturating_mul(size_of::<MeshFeatureSpan>()),
            )
            .saturating_add(self.source_layer.capacity())
            .saturating_add(self.style_layer_id.capacity())
    }
}

/// 3D landmark mesh buckets attached to a tile entity.
#[derive(Default)]
pub struct MeshLayerBucketComponent {
    /// Committed mesh buckets owned by this tile.
    pub layers: Vec<AvailableMeshLayerBucket>,
    /// Newly arrived replacement buckets staged until their GPU pool update commits.
    pub pending_replacements: Vec<AvailableMeshLayerBucket>,
    /// Cached `(style.revision(), pool.eviction_generation())` when every layer uploaded cleanly.
    pub uploaded_stamp: Option<(u64, u64)>,
    /// Last DEM arrival epoch applied to `MeshHeightMode::Ground` buckets on this tile.
    pub dem_epoch: u64,
    /// Whether this tile has had GPU-resident `Absolute` geometry evicted after CPU release.
    pub evicted_after_release: bool,
}

impl MeshLayerBucketComponent {
    /// Stages an incoming worker bucket, keeping any already-committed bucket intact until upload.
    pub fn ingest_bucket(&mut self, bucket: AvailableMeshLayerBucket) {
        let already_present = self
            .layers
            .iter()
            .any(|layer| layer.style_layer_id == bucket.style_layer_id)
            || self
                .pending_replacements
                .iter()
                .any(|layer| layer.style_layer_id == bucket.style_layer_id);
        if already_present {
            if let Some(slot) = self
                .pending_replacements
                .iter_mut()
                .find(|layer| layer.style_layer_id == bucket.style_layer_id)
            {
                *slot = bucket;
            } else {
                self.pending_replacements.push(bucket);
            }
        } else {
            self.layers.push(bucket);
        }
        self.uploaded_stamp = None;
        self.evicted_after_release = false;
    }

    /// Commits a staged replacement bucket into [`Self::layers`] after its GPU update succeeds.
    pub(crate) fn commit_replacement(&mut self, bucket: AvailableMeshLayerBucket) {
        if !bucket.buffer.has_drawable_geometry() {
            self.layers
                .retain(|layer| layer.style_layer_id != bucket.style_layer_id);
            return;
        }
        if let Some(slot) = self
            .layers
            .iter_mut()
            .find(|layer| layer.style_layer_id == bucket.style_layer_id)
        {
            *slot = bucket;
        } else {
            self.layers.push(bucket);
        }
    }
}

impl TileComponent for MeshLayerBucketComponent {}

/// Checks whether `style` declares any non-hidden `"mesh"` layer.
pub(crate) fn style_has_mesh_layers(style: &crate::style::Style) -> bool {
    style
        .layers
        .iter()
        .any(|layer| layer.type_ == "mesh" && !layer.is_hidden())
}

/// Checks whether a tile's released `Absolute` mesh geometry was evicted from [`MeshBufferPool`].
pub(crate) fn has_evicted_released_mesh_layers(coords: WorldTileCoords, world: &World) -> bool {
    let Some(component) = world.tiles.query::<&MeshLayerBucketComponent>(coords) else {
        return false;
    };
    if component.evicted_after_release {
        return true;
    }
    let Some(Eventually::Initialized(pool)) = world.resources.get::<Eventually<MeshBufferPool>>()
    else {
        return false;
    };
    component.layers.iter().any(|bucket| {
        bucket.cpu_released
            && bucket.buffer.has_drawable_geometry()
            && !pool.has_layer(coords, &bucket.style_layer_id)
    })
}

fn populate_mesh_pass_refs<'w>(
    world: &'w World,
    refs: &mut crate::render::pass_refs::PassFrameRefs<'w>,
) {
    use crate::render::pass_refs::{initialized, DomainPassSlot};
    refs.set_slot(
        DomainPassSlot::MeshPipeline,
        initialized::<MeshPipeline>(world),
    );
}

/// Registers 3D landmark mesh ingestion, GPU pipelines, DEM grounding upload, and drawing.
pub struct MeshPlugin<T>(PhantomData<T>);

impl<T: MeshTransferables> Default for MeshPlugin<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<E: Environment, T: MeshTransferables> Plugin<E> for MeshPlugin<T> {
    fn build(
        &self,
        schedule: &mut Schedule,
        kernel: Rc<Kernel<E>>,
        world: &mut World,
        _renderer: &mut crate::render::Renderer,
    ) -> Result<(), crate::plugin::PluginError> {
        crate::render::pass_refs::PassRefPopulators::register(
            world,
            crate::render::pass_refs::PassFrameRefs::DOMAIN_MESH,
            populate_mesh_pass_refs,
        );
        world
            .resources
            .get_or_init_mut::<crate::render::graph::LayerPassHooks>()
            .try_draw_mesh_group = Some(systems::render_commands::try_draw_mesh_group);

        let resources = &mut world.resources;
        resources.insert(Eventually::<MeshPipeline>::Uninitialized);
        resources.insert(Eventually::<MeshBufferPool>::Uninitialized);

        schedule.add_early_system_to_stage(
            RenderStageLabel::Request,
            SystemContainer::new(
                systems::populate_world_system::PopulateWorldSystem::<E, T>::new(&kernel),
            ),
        )?;
        schedule.add_system_to_stage(
            RenderStageLabel::Prepare,
            systems::resource_system::resource_system,
        )?;
        schedule.add_system_to_stage(
            RenderStageLabel::Queue,
            systems::upload_system::upload_system,
        )?;
        schedule
            .add_system_to_stage(RenderStageLabel::Queue, systems::queue_system::queue_system)?;
        Ok(())
    }
}
