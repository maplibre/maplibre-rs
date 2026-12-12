#![allow(clippy::expect_used)]

use super::*;
use crate::{coords::WorldTileCoords, terrain::drape_targets::ShapeSpec};

fn style() -> Style {
    serde_json::from_value(serde_json::json!({"version":8,"sources":{},"layers":[
        {"id":"imagery","type":"raster","source":"imagery"},
        {"id":"relief","type":"color-relief","source":"dem","maxzoom":15},
        {"id":"hidden","type":"hillshade","source":"dem","minzoom":15}
    ]}))
    .expect("style")
}

fn shape(source: WorldTileCoords, layer: &str) -> ShapeSpec {
    ShapeSpec {
        view_complete: false,
        source,
        is_vector: false,
        vector_layers: Vec::new(),
        raster_layers: vec![(layer.into(), 0, layer != "imagery")],
        empty_raster_source: None,
    }
}

fn empty_shape(source: WorldTileCoords, raster_source: &str) -> ShapeSpec {
    ShapeSpec {
        view_complete: false,
        source,
        is_vector: false,
        vector_layers: Vec::new(),
        raster_layers: Vec::new(),
        empty_raster_source: Some(crate::io::tile_sources::RasterSourceId::new(Some(
            raster_source.to_string(),
        ))),
    }
}

#[test]
fn each_visible_raster_layer_needs_its_own_complete_coverage() {
    let coords = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = coords.get_children();
    let world = World::default();
    let mut spec = TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: vec![shape(coords, "imagery")],
    };
    for child in &children[..3] {
        spec.shapes.push(shape(*child, "relief"));
        assert!(
            !ready(&spec, &style(), 12.15, &world, false),
            "imagery cannot fill relief gaps"
        );
    }
    spec.shapes.push(shape(children[3], "relief"));
    assert!(ready(&spec, &style(), 12.15, &world, false));
    assert!(
        !ready(&spec, &style(), 15.0, &world, false),
        "newly visible hillshade is missing"
    );
    spec.shapes.push(shape(coords, "hidden"));
    assert!(ready(&spec, &style(), 15.0, &world, false));
}

#[test]
fn a_finished_vector_shape_cannot_hide_missing_raster_uploads() {
    let coords = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let spec = TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: vec![ShapeSpec {
            view_complete: false,
            source: coords,
            is_vector: true,
            vector_layers: Vec::new(),
            raster_layers: Vec::new(),
            empty_raster_source: None,
        }],
    };
    assert!(!ready(&spec, &style(), 12.15, &World::default(), false));
}

#[tokio::test]
async fn empty_raster_tiles_satisfy_drape_readiness_without_blocking_partial_coverage() {
    let instance = wgpu::Instance::default();
    let Ok(adapter) = instance
        .request_adapter(&wgpu::RequestAdapterOptions::default())
        .await
    else {
        return;
    };
    let Ok((device, _queue)) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
    else {
        return;
    };
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
                .into(),
        ),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        multiview_mask: None,
        cache: None,
    });

    let coords = WorldTileCoords::from((2423, 1389, 12_u8.into()));
    let children = coords.get_children();
    let multi_source_style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "relief": {"type": "raster", "tiles": ["offline://{z}/{x}/{y}.png"]},
            "chart_near": {"type": "raster", "tiles": ["offline://{z}/{x}/{y}.png"]},
            "chart_far": {"type": "raster", "tiles": ["offline://{z}/{x}/{y}.png"]}
        },
        "layers": [
            {"id": "relief", "type": "raster", "source": "relief"},
            {"id": "chart_near", "type": "raster", "source": "chart_near"},
            {"id": "chart_far", "type": "raster", "source": "chart_far"}
        ]
    }))
    .expect("style");

    let mut world = World::default();
    let mut raster_resources = RasterResources::new(
        crate::render::settings::Msaa { samples: 1 },
        &device,
        pipeline,
    );
    raster_resources.update_layer_sources(&multi_source_style);
    world
        .resources
        .insert(Eventually::Initialized(raster_resources));

    // All-empty for chart_far, mixed Available + Empty for chart_near: must be ready.
    let mixed_spec = TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: vec![
            shape(coords, "relief"),
            shape(children[0], "chart_near"),
            shape(children[1], "chart_near"),
            empty_shape(children[2], "chart_near"),
            empty_shape(children[3], "chart_near"),
            empty_shape(coords, "chart_far"),
        ],
    };
    assert!(ready(&mixed_spec, &multi_source_style, 12.0, &world, false));

    // Missing one quadrant (not available and not empty): must remain unready.
    let incomplete_spec = TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: vec![
            shape(coords, "relief"),
            shape(children[0], "chart_near"),
            shape(children[1], "chart_near"),
            empty_shape(children[2], "chart_near"),
            empty_shape(coords, "chart_far"),
        ],
    };
    assert!(!ready(
        &incomplete_spec,
        &multi_source_style,
        12.0,
        &world,
        false
    ));
}

#[tokio::test]
async fn unsettled_high_minzoom_overlay_does_not_block_covered_base_sectional_drape() {
    let instance = wgpu::Instance::default();
    let Ok(adapter) = instance
        .request_adapter(&wgpu::RequestAdapterOptions::default())
        .await
    else {
        return;
    };
    let Ok((device, _queue)) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
    else {
        return;
    };
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }
             @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
                .into(),
        ),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        multiview_mask: None,
        cache: None,
    });

    let chart_style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "vfr_sectional": {
                "type": "raster",
                "tiles": ["offline://sec/{z}/{x}/{y}.png"],
                "tileSize": 128,
                "minzoom": 0,
                "maxzoom": 12
            },
            "vfr_terminal": {
                "type": "raster",
                "tiles": ["offline://tac/{z}/{x}/{y}.png"],
                "tileSize": 128,
                "minzoom": 10,
                "maxzoom": 12
            }
        },
        "layers": [
            {"id": "vfr-sectional-drape", "type": "raster", "source": "vfr_sectional", "minzoom": 0},
            {"id": "vfr-terminal-drape", "type": "raster", "source": "vfr_terminal", "minzoom": 9.6}
        ]
    }))
    .expect("style");

    let mut world = World::default();
    let mut raster_resources = RasterResources::new(
        crate::render::settings::Msaa { samples: 1 },
        &device,
        pipeline,
    );
    raster_resources.update_layer_sources(&chart_style);
    world
        .resources
        .insert(Eventually::Initialized(raster_resources));

    // Coarse terrain tile z=7 (21, 48) over Carson/Fallon MOA at style zoom 12.5:
    // vfr_sectional (minzoom=0) already covers z=7, while vfr_terminal (minzoom=10 > 7)
    // still has no shapes in flight. Base sectional drape must be ready immediately.
    let target_z7 = WorldTileCoords::from((21, 48, 7_u8.into()));
    let covered_spec = TargetSpec {
        absent_sources: Vec::new(),
        coords: target_z7,
        shapes: vec![shape(target_z7, "vfr-sectional-drape")],
    };
    assert!(
        ready(&covered_spec, &chart_style, 12.5, &world, false),
        "covered base vfr_sectional drape must not wait for minzoom=10 overlay on z=7 tile"
    );

    // If base vfr_sectional has not covered z=7 yet (still pending, not absent), readiness
    // must remain false even when high-minzoom vfr_terminal has 0 shapes.
    let loading_base_spec = TargetSpec {
        absent_sources: Vec::new(),
        coords: target_z7,
        shapes: vec![empty_shape(target_z7, "vfr_terminal")],
    };
    assert!(
        !ready(&loading_base_spec, &chart_style, 12.5, &world, false),
        "must not mark ready while base sectional is still loading"
    );
    let no_cover_spec = TargetSpec {
        absent_sources: vec![crate::io::tile_sources::RasterSourceId::from(
            "vfr_sectional",
        )],
        coords: target_z7,
        shapes: Vec::new(),
    };
    let z9 = WorldTileCoords::from((146, 195, 9_u8.into()));
    let z9_spec = TargetSpec {
        absent_sources: Vec::new(),
        coords: z9,
        shapes: vec![shape(z9, "vfr-sectional-drape")],
    };
    assert!(
        ready_with_existing_drape(&z9_spec, &chart_style, 9.8, &world, false, false),
        "missing existing drape may draw base sectional while high-minzoom overlay is empty"
    );
    assert!(
        !ready_with_existing_drape(&z9_spec, &chart_style, 9.8, &world, false, true),
        "existing drape must not be overwritten with sectional-only while high-minzoom overlay has 0 shapes"
    );
    assert!(!ready(&no_cover_spec, &chart_style, 12.5, &world, false));
}

#[test]
fn zero_opacity_preloading_raster_overlay_does_not_block_or_dirty_base_drape() {
    let coords = WorldTileCoords::from((300, 384, 10_u8.into()));
    let ramp_style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "vfr_sectional": {"type": "raster", "tiles": ["sec/{z}/{x}/{y}"], "tileSize": 96},
            "vfr_terminal": {"type": "raster", "tiles": ["tac/{z}/{x}/{y}"], "tileSize": 96, "minzoom": 10}
        },
        "layers": [
            {"id": "vfr-sectional-drape", "type": "raster", "source": "vfr_sectional", "minzoom": 0},
            {
                "id": "vfr-terminal-drape",
                "type": "raster",
                "source": "vfr_terminal",
                "minzoom": 8.9,
                "paint": {
                    "raster-opacity": ["interpolate", ["linear"], ["zoom"], 9.25, 0.0, 9.95, 1.0]
                }
            }
        ]
    }))
    .expect("style");

    let mut world = World::default();
    let spec = TargetSpec {
        absent_sources: Vec::new(),
        coords,
        shapes: vec![shape(coords, "vfr-sectional-drape")],
    };
    assert!(
        ready(&spec, &ramp_style, 9.0, &world, false),
        "0-opacity preloading overlay at z=9.0 must not block base drape readiness"
    );
    assert!(
        !ready(&spec, &ramp_style, 9.5, &world, false),
        "positive-opacity overlay at z=9.5 requires its own coverage when not absent"
    );
    let _ = &mut world;
}
