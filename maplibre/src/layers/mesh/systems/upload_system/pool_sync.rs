//! Style/view key separation, cached style-layer lookup, and metadata syncing for `MeshBufferPool`.

use std::{fmt::Debug, sync::Arc};

use rustc_hash::FxHashMap;

use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    render::{
        resource::{BufferPool, IndexDataType, Queue},
        shaders::{FillShaderFeatureMetadata, MeshVertex, ShaderLayerMetadata},
    },
    style::{
        layer::{layer_translate_pixels, LayerPaint, StyleLayer},
        light::{ExtrusionLight, LightSpecification},
        Style,
    },
};

pub(super) type GenericMeshPool<Q, B> =
    BufferPool<Q, B, MeshVertex, IndexDataType, ShaderLayerMetadata, FillShaderFeatureMetadata>;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct MeshStyleKey {
    pub(super) style_rev: u64,
}

/// Camera-dependent inputs, including the extrusion light, which can vary with zoom and bearing.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct MeshViewKey {
    pub(super) zoom: f32,
    pub(super) bearing: f32,
    pub(super) light: ExtrusionLight,
}

#[derive(Default)]
pub(super) struct MeshUploadState {
    cached_style_rev: Option<u64>,
    cached_style_layers: FxHashMap<String, Arc<StyleLayer>>,
    pub(super) last_style_key: Option<MeshStyleKey>,
    pub(super) last_view_key: Option<MeshViewKey>,
    pub(super) last_work_key: Option<(u64, u64, u64, u64)>,
    pub(super) elevated_scratch: Vec<MeshVertex>,
}

impl MeshUploadState {
    /// Returns the cached `"mesh"` [`StyleLayer`] map, rebuilding only when `style.revision()` changes.
    pub(super) fn style_layers(&mut self, style: &Style) -> &FxHashMap<String, Arc<StyleLayer>> {
        let rev = style.revision();
        if self.cached_style_rev != Some(rev) {
            self.cached_style_layers = collect_mesh_style_layers(style);
            self.cached_style_rev = Some(rev);
        }
        &self.cached_style_layers
    }

    pub(super) fn cached_style_layers(&self) -> &FxHashMap<String, Arc<StyleLayer>> {
        &self.cached_style_layers
    }
}

pub(super) fn current_style_and_view_keys(
    style: &Style,
    view_state: &crate::render::view_state::ViewState,
) -> (MeshStyleKey, MeshViewKey) {
    let zoom = (view_state.style_zoom().level() * 256.0).round() / 256.0;
    let bearing = ((view_state.camera().get_bearing().0.to_degrees() * 4.0).round() * 0.25)
        .to_radians() as f32;
    let light = style
        .light
        .as_ref()
        .map_or_else(
            || {
                LightSpecification::default()
                    .extrusion_light(view_state.style_zoom().value(), f64::from(bearing))
            },
            |light| light.extrusion_light(view_state.style_zoom().value(), f64::from(bearing)),
        )
        .unwrap_or_default();
    (
        MeshStyleKey {
            style_rev: style.revision(),
        },
        MeshViewKey {
            zoom,
            bearing,
            light,
        },
    )
}

pub(super) fn collect_mesh_style_layers(style: &Style) -> FxHashMap<String, Arc<StyleLayer>> {
    style
        .layers
        .iter()
        .filter(|layer| layer.type_ == "mesh")
        .map(|layer| (layer.id.clone(), Arc::new(layer.clone())))
        .collect()
}

pub(super) fn mesh_layer_metadata(
    style_layer: &StyleLayer,
    tile_zoom: ZoomLevel,
    view_key: MeshViewKey,
) -> ShaderLayerMetadata {
    let translate_px = layer_translate_pixels(
        style_layer.paint.as_ref(),
        f64::from(view_key.zoom),
        f64::from(view_key.bearing),
    );
    let px_to_tile = 8.0 * 2.0_f32.powf(f32::from(u8::from(tile_zoom)) - view_key.zoom);
    let translate = [
        (translate_px[0] as f32) * px_to_tile,
        (translate_px[1] as f32) * px_to_tile,
    ];
    let mut meta = ShaderLayerMetadata::new(style_layer.index as f32, 1.0, translate);
    let (opacity, per_feature_opacity) = match style_layer.paint.as_ref() {
        Some(LayerPaint::Mesh(mesh_paint)) => {
            let per_feat = mesh_paint.has_per_feature_opacity();
            let op = if per_feat {
                1.0
            } else {
                mesh_paint.layer_opacity_at(f64::from(view_key.zoom))
            };
            (op, per_feat)
        }
        _ => (1.0, false),
    };
    let light_a = if per_feature_opacity { 0.0 } else { 1.0 };
    meta.stroke_color = [
        view_key.light.color[0],
        view_key.light.color[1],
        view_key.light.color[2],
        light_a,
    ];
    meta.circle_params = [opacity, 0.0, view_key.light.intensity, 0.0];
    meta.circle_flags = [
        view_key.light.position[0],
        view_key.light.position[1],
        view_key.light.position[2],
        0.0,
    ];
    meta
}

/// Synchronizes resident [`StyleLayer`] definitions and prunes removed layers from `pool`.
pub(super) fn sync_pool_style_layers<Q: Queue<B>, B: Debug>(
    pool: &mut GenericMeshPool<Q, B>,
    style_layers: &FxHashMap<String, Arc<StyleLayer>>,
) {
    for style_layer in style_layers.values() {
        drop(pool.sync_style_layer(style_layer));
    }
    let stale: Vec<(WorldTileCoords, String)> = pool
        .as_ref()
        .iter()
        .flatten()
        .filter(|entry| !style_layers.contains_key(&entry.style_layer.id))
        .map(|entry| (entry.coords, entry.style_layer.id.clone()))
        .collect();
    for (coords, layer_id) in stale {
        pool.remove_layer(coords, &layer_id);
    }
}

/// Updates only per-layer shader metadata uniforms (translate, opacity, light) across `pool`.
pub(super) fn update_pool_layer_metadata<Q: Queue<B>, B: Debug>(
    pool: &GenericMeshPool<Q, B>,
    queue: &Q,
    style_layers: &FxHashMap<String, Arc<StyleLayer>>,
    view_key: MeshViewKey,
) {
    for entries in pool.as_ref().iter() {
        for entry in entries {
            if let Some(layer) = style_layers.get(&entry.style_layer.id) {
                let meta = mesh_layer_metadata(layer, entry.coords.z, view_key);
                pool.update_layer_metadata(queue, entry, meta);
            }
        }
    }
}
