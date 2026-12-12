//! Lazily creates 3D landmark mesh render pipelines and the [`MeshBufferPool`].

use crate::{
    context::MapContext,
    mesh::{style_has_mesh_layers, MeshBufferPool, MeshModePipelines, MeshPipeline},
    render::{
        eventually::{Eventually, Eventually::Initialized},
        projection::ProjectionGpuResources,
        resource::{BufferPool, RenderPipeline, TilePipeline, TilePipelineOptions},
        shaders::{MeshPass, MeshShader, Shader, StencilClearShader},
        STENCIL_MARK,
    },
    schedule::system::{SystemError, SystemResult},
};

pub(crate) fn resource_system(
    MapContext {
        world,
        style,
        view_state,
        renderer,
        ..
    }: &mut MapContext,
) -> SystemResult {
    let has_mesh_layers = style_has_mesh_layers(style);
    if !has_mesh_layers {
        if let Some(pool) = world.resources.get_mut::<Eventually<MeshBufferPool>>() {
            pool.initialize(|| create_mesh_buffer_pool(renderer));
        }
        return Ok(());
    }

    let style_zoom = view_state.style_zoom().value();
    let globe = style.uses_globe_at(style_zoom);
    let needs_translucent = style.layers.iter().any(|layer| {
        !layer.is_hidden()
            && layer.type_ == "mesh"
            && match layer.paint.as_ref() {
                Some(crate::style::layer::LayerPaint::Mesh(paint)) => {
                    paint.has_per_feature_opacity() || paint.layer_opacity_at(style_zoom) < 0.999
                }
                _ => false,
            }
    });

    let Some((mesh_pool, mesh_pipeline, Initialized(projection))) = world.resources.query_mut::<(
        &mut Eventually<MeshBufferPool>,
        &mut Eventually<MeshPipeline>,
        &Eventually<ProjectionGpuResources>,
    )>() else {
        return Err(SystemError::Dependencies);
    };

    mesh_pool.initialize(|| create_mesh_buffer_pool(renderer));
    let pipeline = mesh_pipeline.initialize(MeshPipeline::default);
    let surface = &renderer.resources.surface;
    let format = surface.surface_format();
    let multisampling = surface.is_multisampling_supported(renderer.settings.msaa);

    if needs_translucent && pipeline.clear_mark.is_none() {
        pipeline.clear_mark = Some(create_clear_mark_pipeline(renderer, format, multisampling));
    }
    let mode = pipeline
        .slot_mut(globe)
        .get_or_insert_with(MeshModePipelines::default);
    mode.opaque.get_or_insert_with(|| {
        create_mesh_pass_pipeline(
            renderer,
            projection,
            format,
            multisampling,
            MeshPass::Opaque,
            globe,
        )
    });
    if needs_translucent {
        mode.depth.get_or_insert_with(|| {
            create_mesh_pass_pipeline(
                renderer,
                projection,
                format,
                multisampling,
                MeshPass::Depth,
                globe,
            )
        });
        mode.color.get_or_insert_with(|| {
            create_mesh_pass_pipeline(
                renderer,
                projection,
                format,
                multisampling,
                MeshPass::Color,
                globe,
            )
        });
    }
    Ok(())
}

fn create_mesh_buffer_pool(renderer: &crate::render::Renderer) -> MeshBufferPool {
    let pool = BufferPool::from_device_with_sizes(&renderer.device, renderer.settings.buffer_pools);
    if cfg!(target_arch = "wasm32") {
        pool.with_page_limits(16 * 1024, 48 * 1024)
    } else {
        pool
    }
}

fn create_mesh_pass_pipeline(
    renderer: &crate::render::Renderer,
    projection: &ProjectionGpuResources,
    format: wgpu::TextureFormat,
    multisampling: bool,
    pass: MeshPass,
    globe: bool,
) -> wgpu::RenderPipeline {
    let shader = MeshShader { format, pass };
    let label = match (pass, globe) {
        (MeshPass::Opaque, true) => "mesh_opaque_globe_pipeline",
        (MeshPass::Opaque, false) => "mesh_opaque_flat_pipeline",
        (MeshPass::Depth, true) => "mesh_depth_globe_pipeline",
        (MeshPass::Depth, false) => "mesh_depth_flat_pipeline",
        (MeshPass::Color, true) => "mesh_color_globe_pipeline",
        (MeshPass::Color, false) => "mesh_color_flat_pipeline",
    };
    let mut descriptor = TilePipeline::new(
        label.into(),
        renderer.settings,
        shader.describe_vertex_for_globe(globe),
        shader.describe_fragment_for_globe(globe),
        TilePipelineOptions {
            depth_stencil_enabled: true,
            update_stencil: false,
            debug_stencil: true,
            wireframe: false,
            multisampling,
            textured: false,
        },
    )
    .with_depth_write()
    .describe_render_pipeline();
    descriptor.primitive.cull_mode = None;
    if let Some(state) = &mut descriptor.depth_stencil {
        state.depth_write_enabled = Some(matches!(pass, MeshPass::Opaque | MeshPass::Depth));
        state.depth_compare = Some(wgpu::CompareFunction::GreaterEqual);
        match pass {
            MeshPass::Opaque | MeshPass::Depth => {
                state.stencil.read_mask = 0;
                state.stencil.write_mask = 0;
            }
            MeshPass::Color => {
                let marked = wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Invert,
                };
                state.stencil.front = marked;
                state.stencil.back = marked;
                state.stencil.read_mask = STENCIL_MARK;
                state.stencil.write_mask = STENCIL_MARK;
            }
        }
    }
    descriptor.initialize_with_prefix_layouts(&renderer.device, &[projection.as_ref()])
}

fn create_clear_mark_pipeline(
    renderer: &crate::render::Renderer,
    format: wgpu::TextureFormat,
    multisampling: bool,
) -> wgpu::RenderPipeline {
    let shader = StencilClearShader { format };
    let mut descriptor = TilePipeline::new(
        "mesh_clear_mark_pipeline".into(),
        renderer.settings,
        shader.describe_vertex(),
        shader.describe_fragment(),
        TilePipelineOptions {
            depth_stencil_enabled: true,
            update_stencil: false,
            debug_stencil: true,
            wireframe: false,
            multisampling,
            textured: false,
        },
    )
    .with_depth_write()
    .describe_render_pipeline();
    descriptor.primitive.cull_mode = None;
    if let Some(state) = &mut descriptor.depth_stencil {
        state.depth_write_enabled = Some(false);
        state.depth_compare = Some(wgpu::CompareFunction::Always);
        let unmark = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Zero,
        };
        state.stencil.front = unmark;
        state.stencil.back = unmark;
        state.stencil.read_mask = STENCIL_MARK;
        state.stencil.write_mask = STENCIL_MARK;
    }
    descriptor.initialize_with_prefix_layouts(&renderer.device, &[])
}
