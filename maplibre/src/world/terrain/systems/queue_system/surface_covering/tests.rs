use super::*;
use crate::{coords::ZoomLevel, terrain::drape_targets::ShapeSpec};
fn tile(x: i32, y: i32, z: u8) -> WorldTileCoords {
    WorldTileCoords {
        x,
        y,
        z: ZoomLevel::new(z),
    }
}

#[test]
fn reducing_texture_budget_preserves_every_mesh_coordinate_and_dem_zoom() {
    let fine = vec![tile(0, 0, 8), tile(1, 0, 8), tile(0, 1, 8), tile(1, 1, 8)];
    let coarse = tile(0, 0, 7);
    let mut world = World::default();
    world.resources.insert(SurfaceTiles(fine.clone()));
    let drapes = vec![TargetSpec {
        absent_sources: Vec::new(),
        coords: coarse,
        shapes: Vec::new(),
    }];
    let (surfaces, sources) = for_frame(&mut world, &drapes, &[Some(coarse)]);
    assert_eq!(
        surfaces.iter().map(|spec| spec.coords).collect::<Vec<_>>(),
        fine
    );
    assert_eq!(sources, vec![Some(coarse); 4]);
    for spec in surfaces {
        assert_eq!(
            crate::terrain::dem_tile_coords(spec.coords, 0, 14),
            Some(coarse)
        );
    }
}

#[test]
fn metadata_shortage_defers_whole_textures_instead_of_caching_partial_coverage() {
    let source = tile(0, 0, 0);
    let specs: Vec<_> = [2, 3, 1]
        .into_iter()
        .map(|count| TargetSpec {
            absent_sources: Vec::new(),
            coords: source,
            shapes: (0..count)
                .map(|_| ShapeSpec {
                    view_complete: false,
                    source,
                    is_vector: true,
                    vector_layers: Vec::new(),
                    raster_layers: Vec::new(),
                    empty_raster_source: None,
                })
                .collect(),
        })
        .collect();
    let mut ready = vec![true; 3];
    let (needed, clipped) = fit_metadata(&specs, &mut ready, 4);
    assert_eq!(ready, [true, false, true]);
    assert_eq!((needed, clipped), (3, true));
}

#[test]
fn unchanged_cached_drapes_do_not_consume_metadata_capacity() {
    let source = tile(0, 0, 0);
    let specs: Vec<_> = [4, 4, 2]
        .into_iter()
        .map(|count| TargetSpec {
            absent_sources: Vec::new(),
            coords: source,
            shapes: (0..count)
                .map(|_| ShapeSpec {
                    view_complete: false,
                    source,
                    is_vector: true,
                    vector_layers: Vec::new(),
                    raster_layers: Vec::new(),
                    empty_raster_source: None,
                })
                .collect(),
        })
        .collect();
    let mut ready = vec![true; 3];
    let needs_redraw = vec![false, false, true];
    let (needed, clipped) = fit_metadata_with_redraw(&specs, &mut ready, &needs_redraw, 2);
    assert_eq!(ready, [true, true, true]);
    assert_eq!((needed, clipped), (2, false));
}

#[cfg(feature = "headless")]
#[test]
fn zoom_out_subdivides_over_distant_ancestor_and_falls_back_to_it_for_uncovered_quadrants() {
    use crate::{
        headless::create_headless_renderer, render::eventually::Eventually,
        terrain::resources::TerrainResources,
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
        renderer.settings.msaa,
        256,
    );
    let distant_root = tile(0, 0, 2);
    let target = tile(0, 0, 7);
    let fine_child = tile(0, 0, 8);
    let _ = terrain.acquire_drape(&renderer.device, distant_root, 1, true);
    let _ = terrain.acquire_drape(&renderer.device, fine_child, 2, true);

    let mut world = World::default();
    world.resources.insert(Eventually::Initialized(terrain));
    world.resources.insert(SurfaceTiles(vec![target]));
    let drapes = vec![TargetSpec {
        absent_sources: Vec::new(),
        coords: distant_root,
        shapes: Vec::new(),
    }];
    let (surfaces, sources) = for_frame(&mut world, &drapes, &[Some(distant_root)]);
    assert_eq!(surfaces.len(), 4);
    assert!(
        sources.contains(&Some(fine_child)),
        "resident fine child drape must stay visible over distant ancestor {sources:?}"
    );
    assert_eq!(
        sources.iter().filter(|s| **s == Some(distant_root)).count(),
        3,
        "uncovered sibling quadrants must fall back to distant ancestor instead of None"
    );
}
