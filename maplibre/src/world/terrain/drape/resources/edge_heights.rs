//! Per-tile stitched edge height texture for WebGL2-compatible vertex-stage lookup.

use super::{TerrainResources, UNIFORM_CAPACITY};

/// One row of the edge height texture: a tile's [`EdgeHeights`](crate::terrain::coverage::EdgeHeights).
pub(super) const EDGE_BYTES_PER_TILE: u32 =
    std::mem::size_of::<crate::terrain::coverage::EdgeHeights>() as u32;
/// Edge height texels per tile, four edges to the texel.
pub(super) const EDGE_TEXELS_PER_TILE: u32 =
    EDGE_BYTES_PER_TILE / std::mem::size_of::<[f32; 4]>() as u32;

/// Clamps the per-frame edge texture row capacity to the device's 2D texture dimension limit.
pub(super) fn edge_row_capacity(max_texture_dimension_2d: u32) -> u32 {
    (UNIFORM_CAPACITY as u32)
        .min(max_texture_dimension_2d)
        .max(1)
}

/// The edge height texture's extent for `tiles` tiles, one row each.
pub(super) fn edge_texture_size(tiles: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: EDGE_TEXELS_PER_TILE,
        height: tiles,
        depth_or_array_layers: 1,
    }
}

pub(crate) struct EdgeHeightTexture {
    texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    capacity: usize,
    uploaded_key: Option<(u64, u64)>,
}

impl EdgeHeightTexture {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let rows = edge_row_capacity(device.limits().max_texture_dimension_2d);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terrain edge heights"),
            size: edge_texture_size(rows),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            capacity: rows as usize,
            uploaded_key: None,
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }
}

impl Drop for EdgeHeightTexture {
    fn drop(&mut self) {
        self.texture.destroy();
    }
}

fn sorted_dirty_rows(dirty_rows: &[u32], max_len: usize) -> Vec<usize> {
    let mut rows: Vec<usize> = dirty_rows
        .iter()
        .copied()
        .map(|r| r as usize)
        .filter(|&r| r < max_len)
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

impl TerrainResources {
    /// Maximum tile rows supported by the edge height texture.
    pub(crate) fn edge_capacity(&self) -> usize {
        self.edge_heights.capacity()
    }

    /// Writes the edge height blocks only when `generation == 0` (fallback) or `(cache_id, generation)`
    /// differs from the last uploaded key, uploading only changed contiguous row runs when the
    /// same cache was already resident.
    pub(crate) fn write_edges_if_stale(
        &mut self,
        queue: &crate::render::upload_queue::UploadQueue,
        cache_id: u64,
        generation: u64,
        edges: &[crate::terrain::coverage::EdgeHeights],
        dirty_rows: &[u32],
    ) {
        if generation != 0 && self.edge_heights.uploaded_key == Some((cache_id, generation)) {
            return;
        }
        let count = edges.len().min(self.edge_heights.capacity());
        if count == 0 {
            return;
        }
        let same_cache = self
            .edge_heights
            .uploaded_key
            .is_some_and(|(id, _)| id == cache_id);
        if generation != 0 && same_cache && !dirty_rows.is_empty() && dirty_rows.len() * 2 < count {
            if let Some(bounded) = edges.get(..count) {
                self.write_dirty_edge_runs(queue, bounded, dirty_rows);
            }
            self.edge_heights.uploaded_key = Some((cache_id, generation));
            return;
        }
        self.write_edges(queue, edges);
        self.edge_heights.uploaded_key = (generation != 0).then_some((cache_id, generation));
    }

    fn write_edge_row_slice(
        &self,
        queue: &crate::render::upload_queue::UploadQueue,
        start_row: u32,
        slice: &[crate::terrain::coverage::EdgeHeights],
    ) {
        let copy = wgpu::TexelCopyTextureInfo {
            texture: &self.edge_heights.texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: start_row,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        };
        queue.write_texture(
            copy,
            bytemuck::cast_slice(slice),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(EDGE_BYTES_PER_TILE),
                rows_per_image: None,
            },
            edge_texture_size(slice.len() as u32),
        );
    }

    fn write_dirty_edge_runs(
        &self,
        queue: &crate::render::upload_queue::UploadQueue,
        edges: &[crate::terrain::coverage::EdgeHeights],
        dirty_rows: &[u32],
    ) {
        let rows = sorted_dirty_rows(dirty_rows, edges.len());
        if rows.is_empty() {
            return;
        }
        let mut idx = 0;
        while let Some(&start) = rows.get(idx) {
            let mut end = start + 1;
            while rows.get(idx + 1).is_some_and(|&next| next == end) {
                idx += 1;
                end += 1;
            }
            if let Some(slice) = edges.get(start..end) {
                self.write_edge_row_slice(queue, start as u32, slice);
            }
            idx += 1;
        }
    }

    /// Writes the per-tile edge height blocks.
    fn write_edges(
        &self,
        queue: &crate::render::upload_queue::UploadQueue,
        edges: &[crate::terrain::coverage::EdgeHeights],
    ) {
        let count = edges.len().min(self.edge_heights.capacity());
        if count == 0 {
            return;
        }
        let Some(slice) = edges.get(..count) else {
            return;
        };
        self.write_edge_row_slice(queue, 0, slice);
    }
}
