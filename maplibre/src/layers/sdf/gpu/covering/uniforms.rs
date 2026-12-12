use crate::{
    coords::WorldTileCoords,
    projection::renderer_data::tile_mercator_coordinates,
    render::{shaders::SymbolTileUniform, view_state::ViewState},
};

pub(super) fn uniform_slot_stride(device: &wgpu::Device) -> u32 {
    let align = device.limits().min_uniform_buffer_offset_alignment.max(256);
    (size_of::<SymbolTileUniform>() as u32).next_multiple_of(align)
}

pub(super) fn pack_tile_uniforms(
    coords: impl Iterator<Item = WorldTileCoords>,
    view: &ViewState,
    gpu_vp: &crate::render::camera::ViewProjection,
    slot_stride: usize,
    out: &mut Vec<u8>,
) {
    out.clear();
    let zoom = view.zoom();
    let vp_w = view.width() as f32;
    let vp_h = view.height() as f32;
    for coord in coords {
        let zoom_factor = view.style_zoom().scale_to_zoom_level(coord.z) as f32;
        let uniform = SymbolTileUniform {
            transform: gpu_vp
                .to_model_view_projection(coord.transform_for_zoom(zoom))
                .downcast()
                .into(),
            tile_mercator_coords: tile_mercator_coordinates(
                coord.into_tile(crate::style::source::TileAddressingScheme::XYZ),
            )
            .into(),
            viewport_and_zoom: [vp_w, vp_h, zoom_factor, 0.0],
        };
        let start = out.len();
        out.resize(start + slot_stride, 0);
        let bytes = bytemuck::bytes_of(&uniform);
        if let Some(dst) = out.get_mut(start..start + bytes.len()) {
            dst.copy_from_slice(bytes);
        }
    }
}
