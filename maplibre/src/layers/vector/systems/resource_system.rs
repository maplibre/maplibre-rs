//! Prepares GPU-owned resources by initializing them if they are uninitialized or out-of-date.
mod extrusion_setup;
mod pipeline_checks;
mod prepared_state;
mod setup;

use self::{
    pipeline_checks::{
        check_pipeline_needs, collect_prepared_flags, resolve_extrusion_needs, PipelineNeedsCheck,
    },
    prepared_state::VectorPreparedState,
    setup::PipelineSetup,
};
use crate::{
    context::MapContext,
    render::{
        eventually::{Eventually, Eventually::Initialized},
        projection::ProjectionGpuResources,
        RenderResources, Renderer,
    },
    schedule::system::{SystemError, SystemResult},
    vector::{
        resource::BufferPool, CirclePipeline, ExtrusionPipeline, LinePipeline, VectorBufferPool,
        VectorPipeline,
    },
};

pub fn resource_system(
    MapContext {
        world,
        style,
        view_state,
        renderer:
            Renderer {
                adapter,
                device,
                queue,
                resources: RenderResources { surface, .. },
                settings,
                ..
            },
        ..
    }: &mut MapContext,
) -> SystemResult {
    let style_zoom = view_state.style_zoom().value();
    let terrain_active = world
        .resources
        .get::<crate::terrain::TerrainFrame>()
        .is_some_and(|frame| frame.active);
    let uses_globe = style.uses_globe_at(style_zoom);
    let terrain_needed = style.terrain.is_some() || terrain_active;
    let flags = collect_prepared_flags(world, style, style_zoom, uses_globe, terrain_active);
    let extrusion_needs = resolve_extrusion_needs(
        world,
        style.revision(),
        style_zoom,
        terrain_needed,
        uses_globe,
        &flags,
    );
    let needs_any_lines =
        flags.needs_flat_lines || flags.needs_terrain_lines || flags.needs_elevated_lines;
    if !world
        .resources
        .exists::<crate::render::render_bundle::RenderBundleGenerationHook>()
    {
        world
            .resources
            .insert(crate::render::render_bundle::RenderBundleGenerationHook(
                sample_vector_bundle_generations,
            ));
    }
    if needs_any_lines
        && world
            .resources
            .get::<crate::vector::line_dash::LineDashResources>()
            .is_none()
    {
        world
            .resources
            .insert(crate::vector::line_dash::LineDashResources::new(
                device, queue,
            ));
    }
    let frame_time = crate::render::frame_input::frame_time(world);
    let now = (!frame_time.is_zero()).then_some(frame_time);
    let dash_fading = if flags.update_dashes && needs_any_lines {
        world
            .resources
            .get_mut::<crate::vector::line_dash::LineDashResources>()
            .is_some_and(|dashes| dashes.update(device, queue, style, style_zoom, now))
    } else {
        false
    };
    if dash_fading {
        crate::render::frame_signals::keep_animating(world);
    }
    if needs_any_lines
        && world
            .resources
            .get::<crate::vector::line_dash::LineDashResources>()
            .is_none()
    {
        return Err(SystemError::Dependencies);
    }
    let checks = check_pipeline_needs(
        world,
        style,
        style_zoom,
        uses_globe,
        terrain_needed,
        &flags,
        extrusion_needs,
    );
    let need_base = checks.need_vector_pipeline || checks.need_line_pipeline;
    let dashes_layout = if need_base || checks.need_circle_pipeline {
        world
            .resources
            .get::<crate::vector::line_dash::LineDashResources>()
            .map(|dashes| dashes.layout.clone())
    } else {
        None
    };
    let supports_base_vertex = world
        .resources
        .get::<crate::render::tracked_pass::DrawCapabilities>()
        .map_or_else(
            || {
                crate::render::tracked_pass::DrawCapabilities::from_adapter_and_device(
                    adapter, device,
                )
                .base_vertex
            },
            |caps| caps.base_vertex,
        );
    apply_pipeline_setup(
        world,
        PipelineSetupContext {
            device,
            surface,
            settings,
            supports_base_vertex,
            need_base,
            checks,
            dashes_layout: dashes_layout.as_ref(),
        },
    )?;
    if flags.needs_extrusion_elevation {
        sync_extrusion_elevation_resources(world, device, queue, style, style_zoom);
    }
    if flags.update_patterns {
        if let Some(patterns) = world
            .resources
            .get_mut::<crate::vector::pattern::PatternResources>()
        {
            patterns.update(device, queue, style, style_zoom);
        }
    }
    Ok(())
}

fn sample_vector_bundle_generations(
    world: &crate::tcs::world::World,
) -> crate::render::render_bundle::RenderBundleGenerations {
    let vector_pipelines = world
        .resources
        .get::<crate::render::render_bundle::RenderBundleGenerations>()
        .map_or(0, |gens| gens.vector_pipelines);
    let line_dashes = world
        .resources
        .get::<crate::vector::line_dash::LineDashResources>()
        .map_or(0, |d| d.bind_group_generation());
    let patterns = world
        .resources
        .get::<crate::vector::pattern::PatternResources>()
        .map_or(0, |p| p.bind_group_generation());
    let extrusion_elevation = world
        .resources
        .get::<crate::vector::extrusion_elevation::ExtrusionElevationResources>()
        .map_or(0, |e| e.bind_group_generation());
    crate::render::render_bundle::RenderBundleGenerations {
        vector_pipelines,
        line_dashes,
        patterns,
        extrusion_elevation,
    }
}

fn sync_extrusion_elevation_resources(
    world: &mut crate::tcs::world::World,
    device: &wgpu::Device,
    queue: &crate::render::upload_queue::UploadQueue,
    style: &crate::style::Style,
    style_zoom: f64,
) {
    if world
        .resources
        .get::<crate::vector::extrusion_elevation::ExtrusionElevationResources>()
        .is_none()
    {
        let layout = crate::render::resource::create_bind_group_layout_cached(
            device,
            Some("fill_extrusion_elevation_layout"),
            &crate::vector::extrusion_elevation::layout_entries(),
        );
        world
            .resources
            .insert(crate::vector::extrusion_elevation::ExtrusionElevationResources::new(layout));
    }
    if let Some(elevation_res) = world
        .resources
        .get_mut::<crate::vector::extrusion_elevation::ExtrusionElevationResources>(
    ) {
        elevation_res.update(device, queue, style, style_zoom);
    }
}

struct PipelineSetupContext<'a> {
    device: &'a wgpu::Device,
    surface: &'a crate::render::resource::Surface,
    settings: &'a crate::render::settings::RendererSettings,
    supports_base_vertex: bool,
    need_base: bool,
    checks: PipelineNeedsCheck,
    dashes_layout: Option<&'a wgpu::BindGroupLayout>,
}

fn apply_pipeline_setup(
    world: &mut crate::tcs::world::World,
    ctx: PipelineSetupContext<'_>,
) -> Result<(), SystemError> {
    let Some((
        buffer_pool,
        vector_pipeline,
        line_pipeline,
        circle_pipeline,
        extrusion_pipeline,
        Initialized(projection_resources),
    )) = world.resources.query_mut::<(
        &mut Eventually<VectorBufferPool>,
        &mut Eventually<VectorPipeline>,
        &mut Eventually<LinePipeline>,
        &mut Eventually<CirclePipeline>,
        &mut Eventually<ExtrusionPipeline>,
        &mut Eventually<ProjectionGpuResources>,
    )>()
    else {
        return Err(SystemError::Dependencies);
    };

    buffer_pool.initialize(|| {
        BufferPool::from_device_with_sizes(ctx.device, ctx.settings.buffer_pools)
            .with_u16_chunks(ctx.supports_base_vertex)
            .with_decoupled_feature_metadata()
            .with_shared_layer_metadata()
    });

    if !(ctx.need_base
        || ctx.checks.need_circle_pipeline
        || ctx.checks.need_extrusion_pipeline
        || ctx.checks.needs_pattern
        || ctx.checks.needs_pattern_resources)
    {
        return Ok(());
    }

    let setup = PipelineSetup {
        device: ctx.device,
        settings: *ctx.settings,
        format: ctx.surface.surface_format(),
        multisampling: ctx.surface.is_multisampling_supported(ctx.settings.msaa),
        projection: projection_resources.as_ref(),
        pattern: crate::render::resource::create_bind_group_layout_cached(
            ctx.device,
            Some("pattern layout"),
            &crate::vector::pattern::layout_entries(),
        ),
        extrusion_elevation: crate::render::resource::create_bind_group_layout_cached(
            ctx.device,
            Some("fill_extrusion_elevation_layout"),
            &crate::vector::extrusion_elevation::layout_entries(),
        ),
    };
    if ctx.need_base || ctx.checks.need_circle_pipeline {
        setup.initialize(
            vector_pipeline,
            line_pipeline,
            circle_pipeline,
            ctx.dashes_layout,
            ctx.checks.setup_needs,
        );
    }
    if ctx.checks.need_extrusion_pipeline {
        setup.initialize_extrusion(extrusion_pipeline, ctx.checks.extrusion_needs);
    }
    let pattern_pipeline = ctx.checks.needs_pattern.then(|| setup.create_pattern());
    let pattern_layout = setup.pattern;
    install_pattern_resources(
        world,
        ctx.device,
        ctx.checks.needs_pattern_resources,
        pattern_layout,
        pattern_pipeline,
    );
    world
        .resources
        .get_or_init_mut::<crate::render::render_bundle::RenderBundleGenerations>()
        .vector_pipelines = crate::render::render_bundle::next_render_bundle_generation();
    Ok(())
}

fn install_pattern_resources(
    world: &mut crate::tcs::world::World,
    device: &wgpu::Device,
    needs_pattern_resources: bool,
    pattern_layout: wgpu::BindGroupLayout,
    pattern_pipeline: Option<crate::render::resource::FeaturePipelinePair>,
) {
    if needs_pattern_resources {
        world
            .resources
            .insert(crate::vector::pattern::PatternResources::new(
                device,
                pattern_layout,
            ));
    }
    if let (Some(pipeline), Some(patterns)) = (
        pattern_pipeline,
        world
            .resources
            .get_mut::<crate::vector::pattern::PatternResources>(),
    ) {
        let _ = patterns.install_pipeline(pipeline);
    }
}

fn detect_extrusion_encodings(
    world: &crate::tcs::world::World,
    prepared: &VectorPreparedState,
    style_zoom: f64,
    terrain_needed: bool,
) -> (bool, bool) {
    let (mut needs_compact, mut needs_standard) = scan_pool_extrusion_encodings(world, style_zoom);
    if (needs_compact && needs_standard)
        || world
            .tiles
            .pyramid_of::<crate::vector::VectorLayerBucketComponent>()
            .is_empty()
    {
        return (needs_compact, needs_standard);
    }
    for coords in world.tiles.coords() {
        if let Some(buckets) = world
            .tiles
            .query::<&crate::vector::VectorLayerBucketComponent>(coords)
        {
            for layer in &buckets.layers {
                if let crate::vector::VectorLayerBucket::AvailableLayer(bucket) = layer {
                    inspect_extrusion_bucket(
                        bucket,
                        prepared,
                        style_zoom,
                        terrain_needed,
                        &mut needs_compact,
                        &mut needs_standard,
                    );
                    if needs_compact && needs_standard {
                        return (true, true);
                    }
                }
            }
        }
        if let Some(pending) = world
            .tiles
            .query::<&crate::vector::content::LayerReplacements>(coords)
        {
            for bucket in &pending.vector {
                inspect_extrusion_bucket(
                    bucket,
                    prepared,
                    style_zoom,
                    terrain_needed,
                    &mut needs_compact,
                    &mut needs_standard,
                );
                if needs_compact && needs_standard {
                    return (true, true);
                }
            }
        }
    }
    (needs_compact, needs_standard)
}

fn scan_pool_extrusion_encodings(
    world: &crate::tcs::world::World,
    style_zoom: f64,
) -> (bool, bool) {
    let mut needs_compact = false;
    let mut needs_standard = false;
    if let Some(Eventually::Initialized(pool)) =
        world.resources.get::<Eventually<VectorBufferPool>>()
    {
        for entry in pool.as_ref().iter().flatten() {
            if entry.style_layer.type_ == "fill-extrusion"
                && entry.style_layer.is_visible_at(style_zoom)
            {
                if entry.is_compact_extrusion() {
                    needs_compact = true;
                } else {
                    needs_standard = true;
                }
                if needs_compact && needs_standard {
                    return (true, true);
                }
            }
        }
    }
    (needs_compact, needs_standard)
}

fn inspect_extrusion_bucket(
    bucket: &crate::vector::AvailableVectorLayerBucket,
    prepared: &VectorPreparedState,
    style_zoom: f64,
    terrain_needed: bool,
    needs_compact: &mut bool,
    needs_standard: &mut bool,
) {
    if !bucket.buffer.has_drawable_geometry()
        || !prepared.is_visible_extrusion_layer(&bucket.style_layer_id, style_zoom)
    {
        return;
    }
    if let Some(pre) = bucket.buffer.prepacked_slices() {
        if pre.compact_format.is_extrusion() {
            *needs_compact = true;
            if terrain_needed
                || prepared.needs_extrusion_elevation
                || !bucket.feature_colors.is_empty()
            {
                *needs_standard = true;
            }
        } else {
            *needs_standard = true;
        }
    } else if !bucket.buffer.vertices.is_empty() {
        if !terrain_needed
            && !prepared.needs_extrusion_pattern
            && !prepared.needs_extrusion_elevation
            && bucket.feature_colors.is_empty()
            && crate::render::shaders::can_encode_compact_extrusion(&bucket.buffer.vertices)
        {
            *needs_compact = true;
        } else {
            *needs_standard = true;
        }
    } else {
        *needs_compact = true;
        *needs_standard = true;
    }
}
