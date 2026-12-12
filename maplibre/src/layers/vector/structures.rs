//! Opt-in terrain-relative road profiles for sources without a surveyed vertical alignment.
//!
//! A style opts in through `metadata["maplibre-rs:terrain-structure"]` (`bridge` or
//! `tunnel`). This is renderer metadata, not a MapLibre line paint property. The profile
//! joins sampled endpoints; the configured clearance is an inference, never an OSM `layer`
//! converted to metres. A supplied absolute deck elevation overrides that inference.
//!
//! `overlay` instead keeps a line on the terrain surface at its style width in screen pixels,
//! where a draped line has the ground width of that many pixels at the center of the view.
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

mod cache;
pub(crate) use cache::for_frame;

use super::{
    tessellation::{
        unpack_datum_pair, IndexDataType, LineElevationOptions, OverAlignedVertexBuffer,
    },
    AvailableVectorLayerBucket, VectorBufferPool,
};
use crate::{
    coords::WorldTileCoords,
    render::ShaderVertex,
    style::layer::{ElevationDatum, LayerPaint, StyleLayer},
    tcs::tiles::Tiles,
    terrain::coverage::TerrainCoverageIndex,
};

pub(crate) type SpatialBuffer = (
    WorldTileCoords,
    String,
    Arc<OverAlignedVertexBuffer<ShaderVertex, IndexDataType>>,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StructureKind {
    Bridge,
    Tunnel,
    /// Stands on the terrain surface, as a heatmap's points do.
    Surface,
    /// Stands on the ground the terrain draws under its centre, as a GL JS circle samples the
    /// DEM of the terrain tile beneath it.
    Marker,
    /// Rises from the terrain or sea level according to its base and height datums.
    Extrusion,
    /// Lies on the terrain surface at the width its style gives in screen pixels, wherever on
    /// the screen it is; the shader finds the surface under each vertex.
    Overlay,
    /// Lifts stroked line geometry to an altitude (`line-elevation`) in metres while keeping its
    /// screen-pixel width.
    ElevatedLine,
}

pub(crate) fn kind(layer: &StyleLayer) -> Option<StructureKind> {
    if layer.type_ == "heatmap" {
        return Some(StructureKind::Surface);
    }
    if layer.type_ == "circle" {
        return Some(StructureKind::Marker);
    }
    if layer.type_ == "fill-extrusion" {
        return Some(StructureKind::Extrusion);
    }
    if layer.type_ != "line" {
        return None;
    }
    if matches!(&layer.paint, Some(LayerPaint::Line(paint)) if paint.line_elevation.is_some()) {
        return Some(StructureKind::ElevatedLine);
    }
    match layer
        .metadata
        .as_ref()?
        .get("maplibre-rs:terrain-structure")?
        .as_str()?
    {
        "bridge" => Some(StructureKind::Bridge),
        "tunnel" => Some(StructureKind::Tunnel),
        "overlay" => Some(StructureKind::Overlay),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn structure_pacing_reached(
    count: usize,
    (moving, paced): (bool, bool),
    started: &std::time::Instant,
) -> bool {
    if !paced || (cfg!(test) && !moving) {
        return false;
    }
    let (max_count, max_elapsed) = if moving {
        (2_usize, std::time::Duration::from_micros(800))
    } else {
        (4_usize, std::time::Duration::from_micros(1_500))
    };
    count >= 1 && (count >= max_count || (!cfg!(test) && started.elapsed() >= max_elapsed))
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn structure_pacing_reached(
    _count: usize,
    _pacing: (bool, bool),
    _started: &(),
) -> bool {
    false
}

/// Whether a layer is drawn over the terrain surface rather than draped into its textures.
#[cfg(test)]
pub(crate) use super::tessellation::is_overlay;

fn is_pure_msl_bucket(kind: StructureKind, vertices: &[ShaderVertex]) -> bool {
    match kind {
        StructureKind::Extrusion => vertices.iter().all(|v| {
            unpack_datum_pair(v.corner_code) == (ElevationDatum::Msl, ElevationDatum::Msl)
        }),
        StructureKind::ElevatedLine => vertices
            .iter()
            .all(|v| LineElevationOptions::unpack_datum(v.corner_code) == ElevationDatum::Msl),
        _ => false,
    }
}

struct DemSampleContext<'tiles, 'lookup> {
    tiles: &'tiles Tiles,
    lookup: &'lookup crate::terrain::dem_lookup::DemLookup<'tiles>,
    drawn: Option<&'tiles TerrainCoverageIndex>,
}

fn prepare_layer(
    coords: WorldTileCoords,
    bucket: &AvailableVectorLayerBucket,
    layer: &StyleLayer,
    kind: StructureKind,
    ctx: DemSampleContext<'_, '_>,
) -> OverAlignedVertexBuffer<ShaderVertex, IndexDataType> {
    let mut buffer = OverAlignedVertexBuffer::from_iters(
        bucket.buffer.vertices.iter().copied(),
        bucket.buffer.indices.iter().copied(),
        bucket.buffer.usable_indices,
    );
    let clearance = number(layer, "maplibre-rs:structure-clearance-meters")
        .unwrap_or(6.0)
        .clamp(0.0, 100.0);
    let absolute = number(layer, "maplibre-rs:structure-elevation-meters");
    let inv_scale = 0.5_f64.powi(i32::from(u8::from(coords.z)));
    let tile_x = f64::from(coords.x);
    let tile_y = f64::from(coords.y);
    let inv_extent = 1.0 / 4096.0;
    elevate(
        &mut buffer.vertices,
        bucket,
        kind,
        clearance,
        absolute,
        |position| {
            let x = (tile_x + f64::from(position[0]) * inv_extent) * inv_scale;
            let y = (tile_y + f64::from(position[1]) * inv_extent) * inv_scale;
            match kind {
                StructureKind::Marker => ctx
                    .drawn
                    .and_then(|drawn| drawn.elevation_at(ctx.tiles, x, y))
                    .or_else(|| ctx.lookup.finest(x, y)),
                _ => ctx.lookup.finest(x, y),
            }
        },
    );
    buffer
}

fn number(layer: &StyleLayer, key: &str) -> Option<f64> {
    let value = layer.metadata.as_ref()?.get(key)?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn elevate(
    vertices: &mut [ShaderVertex],
    bucket: &AvailableVectorLayerBucket,
    kind: StructureKind,
    clearance: f64,
    absolute: Option<f64>,
    sample: impl Fn([f32; 2]) -> Option<f64>,
) {
    let mut start = 0;
    for count in &bucket.feature_indices {
        let end = (start + *count as usize).min(vertices.len());
        if let Some(feature) = vertices.get_mut(start..end) {
            elevate_span(feature, kind, clearance, absolute, &sample);
        }
        start = end;
    }
}

fn centroid_ground(
    vertices: &[ShaderVertex],
    sample: &impl Fn([f32; 2]) -> Option<f64>,
) -> Option<f32> {
    let count = vertices.len().max(1) as f32;
    let middle = vertices.iter().fold([0.0_f32; 2], |sum, vertex| {
        [sum[0] + vertex.position[0], sum[1] + vertex.position[1]]
    });
    sample([middle[0] / count, middle[1] / count]).map(|ground| ground as f32)
}

fn elevate_span(
    vertices: &mut [ShaderVertex],
    kind: StructureKind,
    clearance: f64,
    absolute: Option<f64>,
    sample: &impl Fn([f32; 2]) -> Option<f64>,
) {
    let Some(first_vertex) = vertices.first() else {
        return;
    };
    if matches!(kind, StructureKind::Extrusion) {
        let (base_datum, height_datum) = unpack_datum_pair(first_vertex.corner_code);
        if (base_datum, height_datum) == (ElevationDatum::Msl, ElevationDatum::Msl) {
            return;
        }
        let middle_ground = if matches!(base_datum, ElevationDatum::CentroidAgl)
            || matches!(height_datum, ElevationDatum::CentroidAgl)
        {
            centroid_ground(vertices, sample).unwrap_or(0.0)
        } else {
            0.0
        };
        let needs_vertex = matches!(base_datum, ElevationDatum::VertexAgl)
            || matches!(height_datum, ElevationDatum::VertexAgl);
        for vertex in vertices {
            let vertex_ground = if needs_vertex {
                sample(vertex.position).unwrap_or(0.0) as f32
            } else {
                0.0
            };
            let offset = |datum| match datum {
                ElevationDatum::Msl => 0.0,
                ElevationDatum::CentroidAgl => middle_ground,
                ElevationDatum::VertexAgl => vertex_ground,
            };
            vertex.distance += offset(base_datum);
            vertex.elevation += offset(height_datum);
            if base_datum != height_datum {
                vertex.elevation = vertex.elevation.max(vertex.distance);
            }
        }
        return;
    }
    if matches!(kind, StructureKind::ElevatedLine) {
        match LineElevationOptions::unpack_datum(first_vertex.corner_code) {
            ElevationDatum::Msl => {}
            ElevationDatum::CentroidAgl => {
                if let Some(ground) = centroid_ground(vertices, sample) {
                    for vertex in vertices {
                        vertex.elevation += ground;
                    }
                }
            }
            ElevationDatum::VertexAgl => {
                for vertex in vertices {
                    if let Some(ground) = sample(vertex.position) {
                        vertex.elevation += ground as f32;
                    }
                }
            }
        }
        return;
    }
    if matches!(kind, StructureKind::Surface | StructureKind::Marker) {
        for vertex in vertices {
            if let Some(ground) = sample(vertex.position) {
                vertex.elevation = ground as f32;
            }
        }
        return;
    }
    let Some(first) = vertices
        .iter()
        .min_by(|a, b| a.distance.total_cmp(&b.distance))
        .copied()
    else {
        return;
    };
    let Some(last) = vertices
        .iter()
        .max_by(|a, b| a.distance.total_cmp(&b.distance))
        .copied()
    else {
        return;
    };
    let length = f64::from(last.distance - first.distance);
    if !length.is_finite() || length <= 1e-6 {
        return;
    }
    let (Some(a), Some(b)) = (sample(first.position), sample(last.position)) else {
        return;
    };
    for vertex in vertices {
        let t = (f64::from(vertex.distance - first.distance) / length).clamp(0.0, 1.0);
        let ground = sample(vertex.position).unwrap_or(a + (b - a) * t);
        vertex.elevation =
            absolute.unwrap_or_else(|| profile(kind, a, b, ground, t, clearance)) as f32;
    }
}

fn profile(kind: StructureKind, start: f64, end: f64, ground: f64, t: f64, clearance: f64) -> f64 {
    let chord = start + (end - start) * t;
    let transition = (t * 8.0).min((1.0 - t) * 8.0).clamp(0.0, 1.0);
    let separation = clearance * transition * transition * (3.0 - 2.0 * transition);
    match kind {
        StructureKind::Bridge => chord.max(ground + separation) + 0.5,
        StructureKind::Tunnel => chord.min(ground - separation) + 0.1,
        StructureKind::Surface
        | StructureKind::Marker
        | StructureKind::Extrusion
        | StructureKind::Overlay
        | StructureKind::ElevatedLine => ground,
    }
}

pub(crate) fn refresh_gpu(
    pool: &VectorBufferPool,
    queue: &crate::render::upload_queue::UploadQueue,
    buffers: &[SpatialBuffer],
    tiles: &Tiles,
) {
    for (coords, id, buffer) in buffers {
        // Pending geometry must not overwrite an allocation whose indices and paint are retained.
        if tiles
            .query::<&super::content::LayerReplacements>(*coords)
            .is_some_and(|pending| {
                pending
                    .vector
                    .iter()
                    .any(|layer| layer.style_layer_id == *id)
            })
        {
            continue;
        }
        if let Some(entry) = pool
            .as_ref()
            .get_layers(*coords)
            .and_then(|layers| layers.iter().find(|entry| entry.style_layer.id == *id))
        {
            pool.update_vertices(queue, entry, &buffer.vertices);
        }
    }
}

pub(super) struct StyleMeta {
    pub(super) rev: u64,
    pub(super) digest: u64,
    pub(super) has_markers: bool,
    pub(super) has_non_overlay: bool,
    pub(super) layers_by_id: HashMap<String, (StyleLayer, StructureKind)>,
}

pub(super) fn digest_style_structures(style: &crate::style::Style, style_rev: u64) -> StyleMeta {
    let mut hash = rustc_hash::FxHasher::default();
    style
        .terrain
        .as_ref()
        .map(|terrain| terrain.exaggeration.to_bits())
        .hash(&mut hash);
    let mut has_markers = false;
    let mut has_non_overlay = false;
    let mut layers_by_id = HashMap::new();
    for layer in &style.layers {
        let layer_kind = kind(layer);
        if matches!(layer_kind, Some(StructureKind::Marker)) {
            has_markers = true;
        }
        if let Some(k) = layer_kind.filter(|k| !matches!(k, StructureKind::Overlay)) {
            has_non_overlay = true;
            layers_by_id.insert(layer.id.clone(), (layer.clone(), k));
        }
        layer.id.hash(&mut hash);
        layer_kind.hash(&mut hash);
        if let Some(metadata) = &layer.metadata {
            let mut entries: Vec<_> = metadata.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            entries.hash(&mut hash);
        }
    }
    StyleMeta {
        rev: style_rev,
        digest: hash.finish(),
        has_markers,
        has_non_overlay,
        layers_by_id,
    }
}

pub(super) fn bucket_signature(bucket: &AvailableVectorLayerBucket, replacement_rev: u64) -> u64 {
    let mut hash = rustc_hash::FxHasher::default();
    bucket.style_layer_id.hash(&mut hash);
    bucket.buffer.vertices.len().hash(&mut hash);
    bucket.buffer.indices.len().hash(&mut hash);
    bucket.buffer.usable_indices.hash(&mut hash);
    replacement_rev.hash(&mut hash);
    let hash_v = |v: &ShaderVertex, hash: &mut rustc_hash::FxHasher| {
        (
            v.position[0].to_bits(),
            v.position[1].to_bits(),
            v.corner_code.to_bits(),
            v.elevation.to_bits(),
            v.distance.to_bits(),
        )
            .hash(hash);
    };
    if let Some(first) = bucket.buffer.vertices.first() {
        hash_v(first, &mut hash);
    }
    if let Some(mid) = bucket.buffer.vertices.get(bucket.buffer.vertices.len() / 2) {
        hash_v(mid, &mut hash);
    }
    if let Some(last) = bucket.buffer.vertices.last() {
        hash_v(last, &mut hash);
    }
    hash.finish()
}

#[cfg(test)]
mod tests;
