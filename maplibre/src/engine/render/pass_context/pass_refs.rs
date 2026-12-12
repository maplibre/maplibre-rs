//! Collision-free lightweight handle identifiers and pass-scoped resource snapshots so
//! `Stage::Render` avoids per-draw `wgpu` handle clones and `World::resources` hash lookups.

use std::any::Any;

use wgpu::{Adapter, Device, DownlevelFlags, Features, Limits};

mod binding;
pub(in crate::engine::render) use binding::{
    update_bound_bind_group, update_bound_slice, update_extra_bind_group,
    update_extra_vertex_buffer, BoundBindGroup, BoundSlice, HandleId,
};

use crate::{
    render::{
        eventually::{Eventually, Eventually::Initialized},
        projection::ProjectionGpuResources,
        tile_mesh::GlobeTileMeshCache,
        tile_view_pattern::WgpuTileViewPattern,
        MaskPipeline,
    },
    tcs::world::World,
};

/// Direct typed pool reference matching `VectorBufferPool` without erasing through `dyn Any`.
pub(crate) type VectorPoolRef = crate::render::resource::BufferPool<
    crate::render::upload_queue::UploadQueue,
    wgpu::Buffer,
    crate::render::ShaderVertex,
    crate::render::resource::IndexDataType,
    crate::render::shaders::ShaderLayerMetadata,
    crate::render::shaders::FillShaderFeatureMetadata,
>;

/// Direct typed pool reference matching `SymbolBufferPool` without erasing through `dyn Any`.
pub(crate) type SymbolPoolRef = crate::render::resource::BufferPool<
    crate::render::upload_queue::UploadQueue,
    wgpu::Buffer,
    crate::render::shaders::GpuSymbolQuad,
    crate::render::resource::IndexDataType,
    crate::render::shaders::EmptyLayerMetadata,
    crate::render::shaders::SDFShaderFeatureMetadata,
>;

/// Direct typed pool reference matching `MeshBufferPool` without erasing through `dyn Any`.
pub(crate) type MeshPoolRef = crate::render::resource::BufferPool<
    crate::render::upload_queue::UploadQueue,
    wgpu::Buffer,
    crate::render::shaders::MeshVertex,
    crate::render::resource::IndexDataType,
    crate::render::shaders::ShaderLayerMetadata,
    crate::render::shaders::FillShaderFeatureMetadata,
>;

/// Typed pass-scoped slot indices populated by domain plugins once per render pass.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DomainPassSlot {
    VectorPipeline = 0,
    CirclePipeline = 1,
    LinePipeline = 2,
    ExtrusionPipeline = 3,
    PatternResources = 4,
    LineDashes = 5,
    TerrainResources = 6,
    SymbolPipeline = 7,
    SymbolDepth = 8,
    SymbolCovering = 9,
    SymbolTextures = 10,
    MeshPipeline = 11,
    #[cfg(feature = "raster")]
    RasterResources = 12,
    #[cfg(feature = "raster")]
    RasterCrossFade = 13,
}

#[cfg(feature = "raster")]
const DOMAIN_SLOT_COUNT: usize = 14;
#[cfg(not(feature = "raster"))]
const DOMAIN_SLOT_COUNT: usize = 12;

/// Callback populating one domain's slots into [`PassFrameRefs`] at render-pass start.
pub(crate) type PassRefPopulator = for<'w> fn(&'w World, &mut PassFrameRefs<'w>);

/// Registered domain populators invoked in [`PassFrameRefs::from_world_for`].
#[derive(Default)]
pub(crate) struct PassRefPopulators(Vec<(u8, PassRefPopulator)>);

impl PassRefPopulators {
    /// Registers `populator` idempotently so its domain slots populate relevant render passes.
    pub(crate) fn register(world: &mut World, domain: u8, populator: PassRefPopulator) {
        let populators = &mut world.resources.get_or_init_mut::<Self>().0;
        if let Some(entry) = populators
            .iter_mut()
            .find(|(_, existing)| std::ptr::fn_addr_eq(*existing, populator))
        {
            entry.0 |= domain;
        } else {
            populators.push((domain, populator));
        }
    }
}

/// What the adapter and device's draw calls can do beyond what WebGL2 guarantees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawCapabilities {
    /// Whether an indexed draw may add a base vertex to its indices; WebGL2 cannot, so pooled
    /// geometry is then bound from its own offset instead of drawn from the whole buffer.
    pub base_vertex: bool,
    /// Whether indirect draw commands (`draw_indirect`, `draw_indexed_indirect`) are supported.
    pub indirect_execution: bool,
    /// Whether indirect draw commands may specify a non-zero `first_instance`.
    pub indirect_first_instance: bool,
    /// Whether multi-draw indirect submission (`multi_draw_indirect`, `multi_draw_indexed_indirect`) is enabled.
    pub multi_draw_indirect: bool,
    /// Whether GPU-counted multi-draw indirect (`multi_draw_indirect_count`, `multi_draw_indexed_indirect_count`) is enabled.
    pub multi_draw_indirect_count: bool,
    /// Whether vertex shaders can read storage buffers for per-instance pulling.
    pub vertex_storage_buffers: bool,
}

impl DrawCapabilities {
    /// The capabilities `adapter` reports before device feature/limit negotiation.
    pub fn of(adapter: &Adapter) -> Self {
        let downlevel = adapter.get_downlevel_capabilities().flags;
        let features = adapter.features();
        let limits = adapter.limits();
        Self::from_raw(downlevel, features, &limits)
    }

    /// The capabilities negotiated between `adapter`'s downlevel flags and `device`'s enabled
    /// features and limits.
    pub fn from_adapter_and_device(adapter: &Adapter, device: &Device) -> Self {
        let downlevel = adapter.get_downlevel_capabilities().flags;
        let features = device.features();
        let limits = device.limits();
        Self::from_raw(downlevel, features, &limits)
    }

    fn from_raw(downlevel: DownlevelFlags, features: Features, limits: &Limits) -> Self {
        let indirect_execution = downlevel.contains(DownlevelFlags::INDIRECT_EXECUTION);
        Self {
            base_vertex: downlevel.contains(DownlevelFlags::BASE_VERTEX),
            indirect_execution,
            indirect_first_instance: features.contains(Features::INDIRECT_FIRST_INSTANCE),
            multi_draw_indirect: indirect_execution,
            multi_draw_indirect_count: indirect_execution
                && features.contains(Features::MULTI_DRAW_INDIRECT_COUNT),
            vertex_storage_buffers: downlevel.contains(DownlevelFlags::VERTEX_STORAGE)
                && limits.max_storage_buffers_per_shader_stage > 0,
        }
    }

    /// Whether single-batch indirect draw arguments with non-zero `first_instance` (and
    /// `base_vertex` when `indexed` is `true`) are valid on this device.
    #[inline]
    pub const fn supports_indirect_batching(&self, indexed: bool) -> bool {
        self.indirect_execution && self.indirect_first_instance && (!indexed || self.base_vertex)
    }

    /// Whether cross-bin multi-draw indirect aggregation is valid for `indexed` draws.
    #[inline]
    pub const fn supports_multidraw_indirect(&self, indexed: bool) -> bool {
        self.multi_draw_indirect && self.supports_indirect_batching(indexed)
    }
}

#[inline]
pub(crate) fn initialized<T: 'static>(world: &World) -> Option<&T> {
    match world.resources.get::<Eventually<T>>() {
        Some(Initialized(value)) => Some(value),
        _ => None,
    }
}

/// Immutable render pipelines, pools, and frame uniforms resolved once per render pass.
#[derive(Clone, Copy, Default)]
pub(crate) struct PassFrameRefs<'w> {
    pub capabilities: Option<&'w DrawCapabilities>,
    pub projection: Option<&'w ProjectionGpuResources>,
    pub tile_view_pattern: Option<&'w WgpuTileViewPattern>,
    pub tile_mesh_cache: Option<&'w GlobeTileMeshCache>,
    pub mask_pipeline: Option<&'w MaskPipeline>,
    pub vector_pool: Option<&'w VectorPoolRef>,
    pub symbol_pool: Option<&'w SymbolPoolRef>,
    pub mesh_pool: Option<&'w MeshPoolRef>,
    pub terrain_active: bool,
    is_drape_pass: bool,
    domain_slots: [Option<&'w dyn Any>; DOMAIN_SLOT_COUNT],
}

impl<'w> PassFrameRefs<'w> {
    pub(crate) const DOMAIN_EMPTY: u8 = 0;
    pub(crate) const DOMAIN_VECTOR: u8 = 1 << 0;
    pub(crate) const DOMAIN_SDF: u8 = 1 << 1;
    pub(crate) const DOMAIN_TERRAIN: u8 = 1 << 2;
    pub(crate) const DOMAIN_RASTER: u8 = 1 << 3;
    pub(crate) const DOMAIN_DRAPE: u8 = Self::DOMAIN_VECTOR | Self::DOMAIN_RASTER;
    pub(crate) const DOMAIN_DRAPE_PASS: u8 = 1 << 4;
    pub(crate) const DOMAIN_MESH: u8 = 1 << 5;

    /// Snapshots only the resource domains listed in `domains` at render-pass start.
    pub(crate) fn from_world_for(world: &'w World, domains: u8) -> Self {
        let needs_drape = (domains & Self::DOMAIN_DRAPE) != 0;
        let needs_pattern = needs_drape || (domains & Self::DOMAIN_MESH) != 0;
        let mut refs = Self {
            capabilities: world.resources.get::<DrawCapabilities>(),
            projection: initialized::<ProjectionGpuResources>(world),
            tile_view_pattern: needs_pattern
                .then(|| initialized::<WgpuTileViewPattern>(world))
                .flatten(),
            tile_mesh_cache: world.resources.get::<GlobeTileMeshCache>(),
            mask_pipeline: needs_drape
                .then(|| initialized::<MaskPipeline>(world))
                .flatten(),
            vector_pool: ((domains & Self::DOMAIN_VECTOR) != 0)
                .then(|| initialized::<VectorPoolRef>(world))
                .flatten(),
            symbol_pool: ((domains & Self::DOMAIN_SDF) != 0)
                .then(|| initialized::<SymbolPoolRef>(world))
                .flatten(),
            mesh_pool: ((domains & Self::DOMAIN_MESH) != 0)
                .then(|| initialized::<MeshPoolRef>(world))
                .flatten(),
            terrain_active: false,
            is_drape_pass: (domains & Self::DOMAIN_DRAPE_PASS) != 0,
            domain_slots: [None; DOMAIN_SLOT_COUNT],
        };
        if domains != 0
            && let Some(populators) = world.resources.get::<PassRefPopulators>()
        {
            for &(domain, populate) in &populators.0 {
                if (domain & domains) != 0 {
                    populate(world, &mut refs);
                }
            }
        }
        refs
    }

    #[inline(always)]
    pub(crate) const fn is_drape(&self) -> bool {
        self.is_drape_pass
    }

    #[inline]
    pub(crate) fn set_terrain<T: 'static>(&mut self, active: bool, resources: Option<&'w T>) {
        self.terrain_active = active;
        self.set_slot(DomainPassSlot::TerrainResources, resources);
    }

    #[inline(always)]
    pub(crate) fn set_slot<T: 'static>(&mut self, slot: DomainPassSlot, value: Option<&'w T>) {
        if let Some(entry) = self.domain_slots.get_mut(slot as usize) {
            *entry = value.map(|v| v as &'w dyn Any);
        }
    }

    #[inline(always)]
    pub(crate) fn resolve_slot<T: 'static>(
        refs: Option<&Self>,
        slot: DomainPassSlot,
        fallback: impl FnOnce() -> Option<&'w T>,
    ) -> Option<&'w T> {
        match refs {
            Some(refs) => refs
                .domain_slots
                .get(slot as usize)
                .and_then(|entry| *entry)?
                .downcast_ref::<T>(),
            None => fallback(),
        }
    }

    #[inline(always)]
    pub(crate) fn resolve_vector_pool(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w VectorPoolRef> {
        refs.map_or_else(|| initialized(world), |r| r.vector_pool)
    }

    #[inline(always)]
    pub(crate) fn resolve_symbol_pool(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w SymbolPoolRef> {
        refs.map_or_else(|| initialized(world), |r| r.symbol_pool)
    }

    #[inline(always)]
    pub(crate) fn resolve_mesh_pool(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w MeshPoolRef> {
        refs.map_or_else(|| initialized(world), |r| r.mesh_pool)
    }

    #[inline]
    pub(crate) fn resolve_projection(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w ProjectionGpuResources> {
        refs.map_or_else(|| initialized(world), |r| r.projection)
    }

    #[inline]
    pub(crate) fn resolve_tile_view_pattern(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w WgpuTileViewPattern> {
        refs.map_or_else(|| initialized(world), |r| r.tile_view_pattern)
    }

    #[inline]
    pub(crate) fn resolve_tile_mesh_cache(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w GlobeTileMeshCache> {
        refs.map_or_else(
            || world.resources.get::<GlobeTileMeshCache>(),
            |r| r.tile_mesh_cache,
        )
    }

    #[inline]
    pub(crate) fn resolve_mask_pipeline(
        refs: Option<&Self>,
        world: &'w World,
    ) -> Option<&'w MaskPipeline> {
        refs.map_or_else(|| initialized(world), |r| r.mask_pipeline)
    }
}
