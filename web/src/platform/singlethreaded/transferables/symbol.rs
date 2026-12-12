//! Symbol geometry, collision ranges and assets crossing the worker boundary.

use bytemuck::Zeroable;

use super::*;

mod atlas_wire;
#[cfg(any(test, feature = "renderer"))]
pub(crate) use atlas_wire::clear_atlas_cache;
#[cfg(any(test, feature = "renderer"))]
use atlas_wire::decode_symbol_atlas_slice;
use atlas_wire::{append_symbol_atlas_wire, decode_symbol_atlas_owned, prepare_symbol_atlas_wire};
#[cfg(any(test, feature = "renderer"))]
pub(super) mod js_wire;
#[cfg(test)]
mod tests;

const SYMBOL_HEADER_BYTES: usize = 40;

#[derive(Clone, Copy)]
pub(super) struct SymbolHeader {
    coords: WorldTileCoords,
    has_atlas: bool,
    usable_indices: u32,
    vert_count: usize,
    idx_count: usize,
    layer_name_len: usize,
    style_id_len: usize,
    feat_len: usize,
    atlas_len: usize,
}

pub(super) fn parse_symbol_header(bytes: &[u8], total_len: usize) -> Option<SymbolHeader> {
    if bytes.len() < SYMBOL_HEADER_BYTES || total_len < SYMBOL_HEADER_BYTES {
        return None;
    }
    let coords = read_coords_at(bytes, 0)?;
    let has_atlas = *bytes.get(9)? != 0;
    let usable_indices = read_u32_le(bytes, 12)?;
    let vert_count = read_u32_le(bytes, 16)? as usize;
    let idx_count = read_u32_le(bytes, 20)? as usize;
    let layer_name_len = read_u32_le(bytes, 24)? as usize;
    let style_id_len = read_u32_le(bytes, 28)? as usize;
    let feat_len = read_u32_le(bytes, 32)? as usize;
    let atlas_len = read_u32_le(bytes, 36)? as usize;
    let body = vert_count
        .checked_mul(std::mem::size_of::<ShaderSymbolVertex>())?
        .checked_add(idx_count.checked_mul(4)?)?
        .checked_add(layer_name_len)?
        .checked_add(style_id_len)?
        .checked_add(feat_len)?
        .checked_add(atlas_len)?;
    if SYMBOL_HEADER_BYTES.checked_add(body)? > total_len {
        return None;
    }
    Some(SymbolHeader {
        coords,
        has_atlas,
        usable_indices,
        vert_count,
        idx_count,
        layer_name_len,
        style_id_len,
        feat_len,
        atlas_len,
    })
}

impl SymbolLayerTessellated for FlatBufferTransferable {
    fn message_tag() -> &'static dyn MessageTag {
        &WebMessageTag::SymbolLayerTessellated
    }

    fn build_from(
        coords: WorldTileCoords,
        buffer: OverAlignedVertexBuffer<ShaderSymbolVertex, IndexDataType>,
        features: Vec<Feature>,
        atlas: Option<std::sync::Arc<maplibre::sdf::assets::SymbolAtlas>>,
        layer_data: Layer,
        style_layer_id: String,
    ) -> Self {
        let parts = buffer.into_raw_parts();
        let usable_indices = parts.usable_indices;
        let raw_vertices = parts.vertices;
        let raw_indices =
            if maplibre::render::resource::vertex_buffer::is_canonical_symbol_quad_indices(
                &parts.indices,
                usable_indices as usize,
            ) {
                Vec::new()
            } else {
                parts.indices
            };
        let vert_bytes = raw_vertices.len() * std::mem::size_of::<ShaderSymbolVertex>();
        let idx_bytes = raw_indices.len() * 4;
        let layer_bytes = layer_data.name.as_bytes();
        let style_bytes = style_layer_id.as_bytes();
        let feature_bytes = maplibre::sdf::assets::wire::encode_symbol_features(&features);
        drop(features);
        let atlas_plan = atlas.as_ref().map(|a| prepare_symbol_atlas_wire(coords, a));
        let atlas_len = atlas_plan.map_or(0, |(_, _, _, len)| len);

        let total = SYMBOL_HEADER_BYTES
            + vert_bytes
            + idx_bytes
            + layer_bytes.len()
            + style_bytes.len()
            + feature_bytes.len()
            + atlas_len;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&coords.x.to_le_bytes());
        out.extend_from_slice(&coords.y.to_le_bytes());
        out.push(u8::from(coords.z));
        out.push(u8::from(atlas_plan.is_some()));
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&usable_indices.to_le_bytes());
        out.extend_from_slice(&(raw_vertices.len() as u32).to_le_bytes());
        out.extend_from_slice(&(raw_indices.len() as u32).to_le_bytes());
        out.extend_from_slice(&(layer_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(style_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(feature_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(atlas_len as u32).to_le_bytes());

        out.extend_from_slice(bytemuck::cast_slice(&raw_vertices));
        drop(raw_vertices);
        out.extend_from_slice(bytemuck::cast_slice(&raw_indices));
        drop(raw_indices);
        out.extend_from_slice(layer_bytes);
        out.extend_from_slice(style_bytes);
        out.extend_from_slice(&feature_bytes);
        drop(feature_bytes);
        if let (Some(atlas), Some((already_sent, ptr_id, dims, _))) = (atlas.as_ref(), atlas_plan) {
            append_symbol_atlas_wire(&mut out, atlas, already_sent, ptr_id, dims);
        }
        FlatBufferTransferable::from_vec(WebMessageTag::SymbolLayerTessellated, out, 0)
    }

    fn coords(&self) -> WorldTileCoords {
        if let Some(sym) = &self.unpacked_symbol {
            return sym.coords;
        }
        self.data()
            .get(..SYMBOL_HEADER_BYTES)
            .and_then(|bytes| read_coords_at(bytes, 0))
            .unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        if let Some(sym) = &self.unpacked_symbol {
            return sym.buffer.usable_indices == 0;
        }
        self.data()
            .get(..SYMBOL_HEADER_BYTES)
            .and_then(|bytes| read_u32_le(bytes, 12))
            .is_none_or(|usable| usable == 0)
    }

    fn to_bucket(mut self) -> SymbolLayerData {
        if let Some(sym) = self.unpacked_symbol.take() {
            return *sym;
        }
        let coords = SymbolLayerTessellated::coords(&self);
        decode_symbol_bucket(self.data, self.start).unwrap_or_else(|| SymbolLayerData {
            coords,
            source_layer: String::new(),
            style_layer_id: String::new(),
            buffer: OverAlignedVertexBuffer::empty(),
            features: Vec::new(),
            atlas: None,
        })
    }
}

type SymbolBody = (
    SymbolHeader,
    OverAlignedVertexBuffer<ShaderSymbolVertex, u32>,
    String,
    String,
    Vec<Feature>,
    usize,
);

fn parse_symbol_body(bytes: &[u8]) -> Option<SymbolBody> {
    let hdr = parse_symbol_header(bytes, bytes.len())?;
    let mut cursor = SYMBOL_HEADER_BYTES;
    let take = |cur: &mut usize, len: usize| -> Option<&[u8]> {
        let end = cur.checked_add(len)?;
        let slice = bytes.get(*cur..end)?;
        *cur = end;
        Some(slice)
    };

    let vert_bytes_len = hdr.vert_count * std::mem::size_of::<ShaderSymbolVertex>();
    let mut vertices = vec![ShaderSymbolVertex::zeroed(); hdr.vert_count];
    bytemuck::cast_slice_mut(&mut vertices).copy_from_slice(take(&mut cursor, vert_bytes_len)?);

    let idx_bytes_len = hdr.idx_count * 4;
    let mut indices = vec![0_u32; hdr.idx_count];
    bytemuck::cast_slice_mut(&mut indices).copy_from_slice(take(&mut cursor, idx_bytes_len)?);

    let source_layer = std::str::from_utf8(take(&mut cursor, hdr.layer_name_len)?)
        .unwrap_or_default()
        .to_owned();
    let style_layer_id = if hdr.style_id_len == 0 {
        source_layer.clone()
    } else {
        std::str::from_utf8(take(&mut cursor, hdr.style_id_len)?)
            .unwrap_or_default()
            .to_owned()
    };
    let features =
        maplibre::sdf::assets::wire::decode_symbol_features(take(&mut cursor, hdr.feat_len)?)
            .unwrap_or_else(|| {
                tracing::error!("invalid symbol features");
                Vec::new()
            });
    Some((
        hdr,
        OverAlignedVertexBuffer::from_vecs(vertices, indices, hdr.usable_indices),
        source_layer,
        style_layer_id,
        features,
        cursor,
    ))
}

fn decode_symbol_bucket(owned_data: Vec<u8>, start: usize) -> Option<SymbolLayerData> {
    let bytes = owned_data.get(start..)?;
    let (hdr, buffer, source_layer, style_layer_id, features, cursor) = parse_symbol_body(bytes)?;
    let atlas = hdr
        .has_atlas
        .then(|| decode_symbol_atlas_owned(hdr.coords, owned_data, start + cursor, hdr.atlas_len))
        .flatten();

    Some(SymbolLayerData {
        coords: hdr.coords,
        source_layer,
        style_layer_id,
        buffer,
        features,
        atlas,
    })
}

#[cfg(any(test, feature = "renderer"))]
pub(super) fn decode_symbol_bucket_from_bytes(bytes: &[u8]) -> Option<SymbolLayerData> {
    let (hdr, buffer, source_layer, style_layer_id, features, cursor) = parse_symbol_body(bytes)?;
    let atlas = hdr
        .has_atlas
        .then(|| {
            let end = cursor.checked_add(hdr.atlas_len)?;
            decode_symbol_atlas_slice(hdr.coords, bytes.get(cursor..end)?)
        })
        .flatten();

    Some(SymbolLayerData {
        coords: hdr.coords,
        source_layer,
        style_layer_id,
        buffer,
        features,
        atlas,
    })
}
