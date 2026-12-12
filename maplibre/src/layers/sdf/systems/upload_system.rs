//! Uploads data to the GPU which is needed for rendering.

mod layer_upload;
pub(crate) mod replacements;
pub(crate) mod wire;
pub(crate) use layer_upload::upload_symbol_layer;

use crate::{
    context::MapContext,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        memory_budget::FrameUploads,
        resource::{OverAlignedVertexBuffer, UniformLayerUpload},
        shaders::{EmptyLayerMetadata, SDFShaderFeatureMetadata},
        Renderer,
    },
    schedule::system::{SystemError, SystemResult},
    sdf::{
        covering, style_has_symbol_layers, symbol_pool_empty,
        textures::{SymbolTextures, TextureContext},
        SymbolBufferPool, SymbolLayerData, SymbolLayersDataComponent, SymbolPipeline,
    },
    style::{
        layer::{LayerPaint, StyleLayer},
        Style,
    },
};

#[derive(Default)]
pub(crate) struct SymbolStyleIndex {
    style_rev: Option<u64>,
    by_id: rustc_hash::FxHashMap<String, usize>,
    symbol_indices: Vec<usize>,
    pub(super) has_zoom_dependent_uniforms: bool,
}

fn paint_has_zoom_dependent_uniforms(paint: &crate::style::layer::SymbolPaint) -> bool {
    const COLOR_PROPS: [&str; 4] = [
        "text-color",
        "text-halo-color",
        "icon-color",
        "icon-halo-color",
    ];
    const NUMBER_PROPS: [&str; 10] = [
        "text-halo-width",
        "text-halo-blur",
        "text-opacity",
        "icon-halo-width",
        "icon-halo-blur",
        "icon-opacity",
        "icon-size",
        "text-padding",
        "icon-padding",
        "text-letter-spacing",
    ];
    const ENUM_OR_BOOL_PROPS: [&str; 9] = [
        "symbol-placement",
        "text-rotation-alignment",
        "icon-rotation-alignment",
        "text-pitch-alignment",
        "icon-pitch-alignment",
        "text-keep-upright",
        "icon-keep-upright",
        "text-translate-anchor",
        "icon-translate-anchor",
    ];
    if paint
        .text_size
        .as_ref()
        .is_some_and(|prop| !prop.is_zoom_constant())
    {
        return true;
    }
    if COLOR_PROPS.iter().any(|name| {
        paint
            .compiled_property::<csscolorparser::Color>(name)
            .is_some_and(|prop| !prop.is_zoom_constant())
    }) || NUMBER_PROPS.iter().any(|name| {
        paint
            .compiled_property::<f32>(name)
            .is_some_and(|prop| !prop.is_zoom_constant())
    }) {
        return true;
    }
    if ["text-translate", "icon-translate"].iter().any(|name| {
        paint.properties.get(*name).is_some_and(|value| {
            !crate::style::property::StyleProperty::<crate::style::translation::Pair>::parse(value)
                .is_zoom_constant()
        })
    }) {
        return true;
    }
    ENUM_OR_BOOL_PROPS.iter().any(|name| {
        paint
            .properties
            .get(*name)
            .is_some_and(serde_json::Value::is_array)
    })
}

impl SymbolStyleIndex {
    pub(crate) fn sync(&mut self, style: &Style) {
        let rev = style.revision();
        if self.style_rev == Some(rev) {
            return;
        }
        self.style_rev = Some(rev);
        self.by_id.clear();
        self.symbol_indices.clear();
        self.has_zoom_dependent_uniforms = false;
        for (idx, layer) in style.layers.iter().enumerate() {
            if !layer.is_hidden() && layer.type_ == "symbol" {
                self.by_id.insert(layer.id.clone(), idx);
                self.symbol_indices.push(idx);
                if let Some(LayerPaint::Symbol(paint)) = &layer.paint {
                    self.has_zoom_dependent_uniforms |= paint_has_zoom_dependent_uniforms(paint);
                }
            }
        }
    }

    pub(super) fn layer<'a>(&self, style: &'a Style, id: &str) -> Option<&'a StyleLayer> {
        self.by_id.get(id).and_then(|&idx| style.layers.get(idx))
    }
}

pub(crate) use crate::sdf::SdfUploadPending;

#[derive(Clone, PartialEq, Eq)]
struct SdfUploadKey {
    arrival_epoch: (u64, u64),
    style_rev: u64,
    tiles_len: usize,
    topology_gen: u64,
    covering_tiles_version: u64,
    pool_rev: u64,
    pool_evict: u64,
    target_zoom_q32: i32,
    moving: bool,
}

#[derive(Default)]
struct SdfUploadCache {
    last_key: Option<SdfUploadKey>,
    last_deferred: bool,
    last_needs_atlas_settle: bool,
    last_needs_refetch: bool,
    quad_scratch: Vec<crate::render::shaders::GpuSymbolQuad>,
}

impl SdfUploadCache {
    fn build_key(
        world: &crate::tcs::world::World,
        style: &Style,
        zoom: f32,
        zoom_dependent_uniforms: bool,
    ) -> SdfUploadKey {
        let raw_moving = world
            .resources
            .get::<FrameUploads>()
            .is_some_and(FrameUploads::is_moving);
        let moving = zoom_dependent_uniforms && raw_moving;
        let target_zoom_q32 = if zoom_dependent_uniforms {
            atlas_zoom_target(zoom, moving).1
        } else {
            0
        };
        let topology_gen = match world
            .resources
            .get::<Eventually<crate::render::tile_view_pattern::WgpuTileViewPattern>>()
        {
            Some(Initialized(pattern)) => pattern.topology_generation(),
            _ => 0,
        };
        let covering_tiles_version = world
            .resources
            .get::<covering::SymbolCovering>()
            .map_or(0, |covering| covering.tiles_version);
        let (pool_rev, pool_evict) = match world.resources.get::<Eventually<SymbolBufferPool>>() {
            Some(Initialized(pool)) => (pool.revision(), pool.eviction_generation()),
            _ => (0, 0),
        };
        SdfUploadKey {
            arrival_epoch: (
                crate::tcs::tile_epochs::vector_arrival_epoch(world),
                crate::tcs::tile_epochs::symbol_arrival_epoch(world),
            ),
            style_rev: style.revision(),
            tiles_len: world.tiles.pyramid_of::<SymbolLayersDataComponent>().len(),
            topology_gen,
            covering_tiles_version,
            pool_rev,
            pool_evict,
            target_zoom_q32,
            moving,
        }
    }
}

pub(in crate::layers::sdf) fn atlas_zoom_target(zoom: f32, moving: bool) -> (i32, i32, f32) {
    let exact_zoom_q32 = (zoom * 32.0).round() as i32;
    let target_zoom_q32 = if moving {
        ((zoom * 8.0).round() as i32) * 4
    } else {
        exact_zoom_q32
    };
    let atlas_zoom = if moving {
        target_zoom_q32 as f32 / 32.0
    } else {
        zoom
    };
    (exact_zoom_q32, target_zoom_q32, atlas_zoom)
}

pub fn upload_system(
    MapContext {
        world,
        style,
        view_state,
        renderer:
            Renderer {
                device,
                queue,
                settings,
                ..
            },
        ..
    }: &mut MapContext,
) -> SystemResult {
    if crate::render::eye_covering::EyeInFrame::reuses_content(world) {
        return Ok(());
    }
    if settings.symbol_pools.is_empty() {
        world.resources.insert(SdfUploadPending(false));
        return Ok(());
    }
    if !style_has_symbol_layers(style) {
        if let Some(textures) = world.resources.get_mut::<SymbolTextures>() {
            textures.clear();
        }
        if symbol_pool_empty(world) {
            world.resources.insert(SdfUploadPending(false));
            return Ok(());
        }
    }
    let zoom = view_state.style_zoom().level();
    let zoom_dependent_uniforms = {
        let index = world.resources.get_or_init_mut::<SymbolStyleIndex>();
        index.sync(style);
        index.has_zoom_dependent_uniforms
    };
    let pre_key = SdfUploadCache::build_key(world, style, zoom, zoom_dependent_uniforms);
    if world.resources.get::<SdfUploadCache>().is_some_and(|c| {
        !c.last_deferred
            && !c.last_needs_atlas_settle
            && !c.last_needs_refetch
            && c.last_key.as_ref() == Some(&pre_key)
    }) {
        return Ok(());
    }
    let visible = covering::upload_tiles(world);
    let arrival_epoch = (
        crate::tcs::tile_epochs::vector_arrival_epoch(world),
        crate::tcs::tile_epochs::symbol_arrival_epoch(world),
    );
    world.resources.get_or_init_mut::<FrameUploads>();
    let mut quad_scratch = world
        .resources
        .get_mut::<SdfUploadCache>()
        .map(|c| std::mem::take(&mut c.quad_scratch))
        .unwrap_or_default();
    let ((deferred, needs_refetch, needs_atlas_settle), post_pool) = {
        let Some((
            Initialized(symbol_buffer_pool),
            textures,
            Initialized(pipeline),
            budget,
            symbol_style,
        )) = world.resources.query_mut::<(
            &mut Eventually<SymbolBufferPool>,
            &mut SymbolTextures,
            &Eventually<SymbolPipeline>,
            &mut FrameUploads,
            &SymbolStyleIndex,
        )>()
        else {
            return Err(SystemError::Dependencies);
        };

        textures.retain_if_needed(&world.tiles, style, arrival_epoch);

        let result = upload_symbol_layer(
            symbol_buffer_pool,
            textures,
            &TextureContext {
                device,
                queue,
                atlas_layout: &pipeline.atlas_layout,
            },
            &mut world.tiles,
            (style, symbol_style, &visible, zoom),
            budget,
            &mut quad_scratch,
        );
        let post_pool = (
            symbol_buffer_pool.revision(),
            symbol_buffer_pool.eviction_generation(),
        );
        (result, post_pool)
    };
    #[cfg(target_arch = "wasm32")]
    if quad_scratch.capacity() > 1_024 {
        quad_scratch = Vec::new();
    }
    world
        .resources
        .insert(SdfUploadPending(deferred || needs_atlas_settle));
    let mut post_key = pre_key;
    post_key.pool_rev = post_pool.0;
    post_key.pool_evict = post_pool.1;
    world.resources.insert(SdfUploadCache {
        last_key: Some(post_key),
        last_deferred: deferred,
        last_needs_atlas_settle: needs_atlas_settle,
        last_needs_refetch: needs_refetch,
        quad_scratch,
    });
    if deferred || needs_atlas_settle {
        crate::render::frame_signals::keep_animating(world);
    }
    if needs_refetch {
        crate::render::frame_signals::mark_dirty(world);
    }
    SymbolTextures::notify_bound(world);

    Ok(())
}

fn prepare_atlas(
    textures: &mut SymbolTextures,
    gpu: &TextureContext<'_>,
    layer: &SymbolLayerData,
    style: &StyleLayer,
    zoom: f32,
) {
    if let (Some(LayerPaint::Symbol(paint)), Some(atlas)) = (&style.paint, &layer.atlas) {
        textures.prepare(
            gpu,
            (layer.coords, style.layer_id()),
            atlas,
            paint,
            f64::from(zoom),
        );
    }
}

/// The tessellated data of a style layer that is not in the pool yet. Style layers sharing a
/// source layer each have their own data, so the match is on the style layer id: matching on
/// the source layer would upload one layer's geometry under every sibling's name.
fn pending_layer_data<'a>(
    layers: &'a [SymbolLayerData],
    loaded_style_layers: &rustc_hash::FxHashSet<crate::style::StyleLayerId>,
    style_layer: &StyleLayer,
) -> Option<&'a SymbolLayerData> {
    if loaded_style_layers.contains(&style_layer.layer_id()) {
        return None;
    }
    layers
        .iter()
        .find(|layer| layer.style_layer_id == style_layer.id)
}

#[cfg(test)]
mod tests;

fn upload_geometry(
    symbol_buffer_pool: &mut SymbolBufferPool,
    gpu: &TextureContext<'_>,
    coords: crate::coords::WorldTileCoords,
    style_layer: &StyleLayer,
    buffer: &OverAlignedVertexBuffer<crate::render::shaders::ShaderSymbolVertex, u32>,
    visible_set: &rustc_hash::FxHashSet<crate::coords::WorldTileCoords>,
    quad_scratch: &mut Vec<crate::render::shaders::GpuSymbolQuad>,
) -> bool {
    if !buffer.has_symbol_indices() {
        symbol_buffer_pool.remove_layer(coords, &style_layer.id);
        return true;
    }
    crate::render::shaders::GpuSymbolQuad::pack_into(buffer, quad_scratch);
    let quad_count = quad_scratch.len();
    if quad_count == 0 {
        symbol_buffer_pool.remove_layer(coords, &style_layer.id);
        return true;
    }
    let packed = OverAlignedVertexBuffer::from_vecs(
        std::mem::take(quad_scratch),
        Vec::new(),
        u32::try_from(quad_count).unwrap_or(u32::MAX),
    );
    // Collision placement supplies elevation before a new label can become visible.
    tracing::debug!(%coords, "allocating symbol geometry");
    let result = symbol_buffer_pool.replace_layer_geometry_uniform_unless(
        gpu.queue,
        coords,
        UniformLayerUpload {
            style_layer: style_layer.clone().into(),
            geometry: &packed,
            layer_metadata: EmptyLayerMetadata([0; 0]),
            uniform_feature: SDFShaderFeatureMetadata::default(),
            records: quad_count,
        },
        |candidate| visible_set.contains(&candidate),
    );
    *quad_scratch = packed.into_raw_parts().vertices;
    quad_scratch.clear();
    if let Err(error) = result {
        tracing::error!(%coords, %error, "tile geometry upload failed");
        return false;
    }
    true
}
