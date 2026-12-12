use super::{
    edge_heights::{edge_row_capacity, edge_texture_size, EDGE_TEXELS_PER_TILE},
    *,
};
use crate::terrain::mesh::TERRAIN_MESH_SIZE;

#[test]
fn terrain_bindings_need_no_storage_buffers_webgl2_lacks() {
    let storage: Vec<_> = TerrainResources::bind_group_layout_entries()
        .into_iter()
        .filter(|entry| {
            matches!(
                entry.ty,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { .. },
                    ..
                } | wgpu::BindingType::StorageTexture { .. }
            )
        })
        .map(|entry| entry.binding)
        .collect();
    assert_eq!(storage, Vec::<u32>::new());
}

#[test]
fn a_tile_of_edge_heights_fills_one_row_of_the_edge_texture() {
    assert_eq!(EDGE_TEXELS_PER_TILE, TERRAIN_MESH_SIZE + 1);
    assert_eq!(edge_texture_size(3).height, 3);
    assert_eq!(edge_row_capacity(128), 128);
    assert_eq!(edge_row_capacity(4096), UNIFORM_CAPACITY as u32);
}

#[test]
fn tier_drape_size_caps_foreground_tiles_only_at_steep_pitch() {
    use super::drapes::tier_drape_size_for;

    assert_eq!(tier_drape_size_for(2048, 0, (false, false, false)), 2048);
    assert_eq!(tier_drape_size_for(2048, 7, (false, false, false)), 2048);
    assert_eq!(tier_drape_size_for(2048, 8, (false, false, false)), 1024);
    assert_eq!(tier_drape_size_for(2048, 0, (false, false, true)), 1024);
    assert_eq!(tier_drape_size_for(2048, 7, (false, false, true)), 1024);
    assert_eq!(tier_drape_size_for(2048, 18, (false, false, false)), 512);
    assert_eq!(tier_drape_size_for(2048, 36, (false, false, false)), 256);
    assert_eq!(tier_drape_size_for(2048, 0, (true, false, false)), 512);
}

#[cfg(feature = "headless")]
#[test]
fn edge_upload_key_distinguishes_slots_sharing_generation_numbers() {
    use crate::{
        headless::create_headless_renderer, render::settings::Msaa, terrain::coverage::EdgeHeights,
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_, renderer) = runtime
        .block_on(create_headless_renderer(64, 64, None))
        .unwrap();
    let shader = renderer
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(
                "@vertex fn v() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }
                 @fragment fn f() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }"
                    .into(),
            ),
        });
    let layout = renderer
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 0,
        });
    let pipeline = renderer
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("v"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("f"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
    let mut terrain = TerrainResources::new(
        &renderer.device,
        &renderer.queue,
        pipeline,
        wgpu::TextureFormat::Rgba8Unorm,
        renderer.settings.depth_texture_format,
        Msaa::default(),
        256,
    );
    let _ = renderer.queue.take_written_bytes();
    let edges = [EdgeHeights::default(), EdgeHeights::default()];

    terrain.write_edges_if_stale(&renderer.queue, 1, 5, &edges, &[0]);
    let full_bytes = renderer.queue.take_written_bytes();
    assert!(full_bytes > 0);

    // Same cache & generation skips upload.
    terrain.write_edges_if_stale(&renderer.queue, 1, 5, &edges, &[0]);
    assert_eq!(renderer.queue.take_written_bytes(), 0);

    // Different EdgeCache with the same generation and partial dirty_rows must upload all rows, not 1 row.
    terrain.write_edges_if_stale(&renderer.queue, 2, 5, &edges, &[0]);
    assert_eq!(renderer.queue.take_written_bytes(), full_bytes);
}
