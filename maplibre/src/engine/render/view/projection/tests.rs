use std::mem::{align_of, size_of};

use cgmath::{Matrix4, Vector4};

use super::ShaderProjectionData;
use crate::{
    projection::renderer_data::RendererProjectionData, render::shaders::ShaderTileMetadata,
};

#[test]
fn shader_projection_data_has_uniform_safe_layout() {
    assert_eq!(size_of::<ShaderProjectionData>(), 160);
    assert_eq!(align_of::<ShaderProjectionData>(), 4);
    assert_eq!(size_of::<ShaderTileMetadata>(), 128);
}

#[test]
fn renderer_projection_data_preserves_shader_values() {
    let data = RendererProjectionData {
        main_matrix: Matrix4::from_scale(2.0),
        tile_mercator_coords: Vector4::new(0.25, 0.5, 0.125, 0.125),
        clipping_plane: Vector4::new(1.0, 2.0, 3.0, 4.0),
        projection_transition: 0.75,
        fallback_matrix: Matrix4::from_scale(3.0),
        clip_antimeridian: true,
    };

    let shader = ShaderProjectionData::from_renderer_data(data);
    let expected_matrix: [[f32; 4]; 4] = data.main_matrix.into();
    let expected_plane: [f32; 4] = data.clipping_plane.into();

    assert_eq!(shader.main_matrix, expected_matrix);
    assert_eq!(shader.clipping_plane, expected_plane);
    assert_eq!(shader.transition, 0.75);
}
#[test]
fn mercator_projection_uses_inert_shader_state() {
    let style = crate::style::Style::default();
    let view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(512, 512).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((256.0, 256.0)),
        crate::coords::Zoom::default(),
        cgmath::Deg(0.0),
        cgmath::Deg(45.0),
    );

    let shader = super::projection_data_for_view(&style, &view)
        .expect("Mercator projection state should be valid");

    assert_eq!(shader.transition, 0.0);
    assert_eq!(shader.clipping_plane, [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn globe_projection_builds_active_shader_state() {
    let style = crate::style::Style::from_document(crate::style::StyleDocument {
        projection: Some(crate::projection::ProjectionSpecification {
            projection_type: crate::projection::ProjectionType::Globe,
        }),
        ..Default::default()
    });
    let view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(800, 600).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((256.0, 256.0)),
        crate::coords::Zoom::default(),
        cgmath::Deg(0.0),
        cgmath::Deg(45.0),
    );

    let shader = super::projection_data_for_view(&style, &view)
        .expect("globe projection state should be valid");

    assert_eq!(shader.transition, 1.0);
    assert!(shader.main_matrix.into_iter().flatten().all(f32::is_finite));
    assert!(shader.clipping_plane.into_iter().all(f32::is_finite));
}

#[test]
fn globe_shorthand_transitions_to_mercator_at_high_zoom() {
    let style = crate::style::Style::from_document(crate::style::StyleDocument {
        projection: Some(crate::projection::ProjectionSpecification {
            projection_type: crate::projection::ProjectionType::Globe,
        }),
        ..Default::default()
    });
    let transition_view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(800, 600).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((
            crate::coords::TILE_SIZE * 2.0_f64.powf(11.5) * 0.5,
            crate::coords::TILE_SIZE * 2.0_f64.powf(11.5) * 0.5,
        )),
        crate::coords::Zoom::new(11.5),
        cgmath::Deg(0.0),
        cgmath::Deg(45.0),
    );
    let mercator_view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(800, 600).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((2_097_152.0, 2_097_152.0)),
        crate::coords::Zoom::new(12.0),
        cgmath::Deg(0.0),
        cgmath::Deg(45.0),
    );

    let transition = super::projection_data_for_view(&style, &transition_view)
        .expect("transition projection should be valid");
    let mercator = super::projection_data_for_view(&style, &mercator_view)
        .expect("high-zoom projection should be valid");
    let identity: [[f32; 4]; 4] = cgmath::Matrix4::from_scale(1.0).into();

    assert_eq!(transition.transition, 0.5);
    assert_eq!(mercator.transition, 0.0);
    assert_eq!(mercator.main_matrix, identity);
}
#[test]
fn globe_view_region_uses_reference_covering_tiles() {
    let style = crate::style::Style::from_document(crate::style::StyleDocument {
        projection: Some(crate::projection::ProjectionSpecification {
            projection_type: crate::projection::ProjectionType::Globe,
        }),
        ..Default::default()
    });
    let zoom_level = crate::coords::ZoomLevel::new(3);
    let world_size = crate::coords::TILE_SIZE * 8.0;
    let longitude = -0.02_f64;
    let latitude = 0.01_f64.to_radians();
    let view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(128, 128).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((
            (longitude / 360.0 + 0.5) * world_size,
            (1.0 - latitude.tan().asinh() / std::f64::consts::PI) * 0.5 * world_size,
        )),
        crate::coords::Zoom::from(zoom_level),
        cgmath::Deg(0.0),
        cgmath::Deg(36.869_897_645_844_02),
    );

    let region = super::view_region_for_projection(
        &style,
        &view,
        &crate::tcs::world::World::default(),
        zoom_level,
        crate::render::view_state::ViewStatePadding::Tight,
    )
    .expect("globe covering should succeed")
    .expect("globe covering always produces an explicit region");
    let expected = vec![
        (3, 3, zoom_level).into(),
        (3, 4, zoom_level).into(),
        (4, 3, zoom_level).into(),
        (4, 4, zoom_level).into(),
    ];

    assert_eq!(region.iter().collect::<Vec<_>>(), expected);
}
#[cfg(all(feature = "raster", not(target_arch = "wasm32")))]
#[tokio::test]
async fn projection_aware_tile_pipelines_compile() {
    use crate::render::{
        resource::{RenderPipeline, TilePipeline},
        settings::RendererSettings,
        shaders::{
            AtmosphereShader, FillShader, GlobeBackgroundShader, LineShader, RasterShader, Shader,
            SymbolShader, TileMaskShader,
        },
    };

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = wgpu::util::initialize_adapter_from_env_or_default(&instance, None)
        .await
        .expect("GPU adapter should be available");
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .expect("GPU device should be available");
    let queue = crate::render::upload_queue::UploadQueue::new(queue);
    let projection = super::ProjectionGpuResources::new(&device, &queue);
    let dashes = crate::vector::line_dash::LineDashResources::new(&device, &queue);
    let globe_bg = crate::background::buffers::globe_layer_bind_group_layout(&device);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mask = TileMaskShader {
        format,
        draw_colors: false,
        debug_lines: false,
    };
    let shaders: [(&str, Box<dyn Shader>, bool, bool); 7] = [
        ("test fill", Box::new(FillShader { format }), false, false),
        ("test line", Box::new(LineShader::new(format)), false, false),
        ("test mask", Box::new(mask), false, false),
        (
            "test raster",
            Box::new(RasterShader { format }),
            true,
            false,
        ),
        (
            "test symbol",
            Box::new(SymbolShader { format }),
            false,
            true,
        ),
        (
            "test globe background",
            Box::new(GlobeBackgroundShader { format }),
            false,
            false,
        ),
        (
            "test atmosphere",
            Box::new(AtmosphereShader { format }),
            false,
            false,
        ),
    ];

    for (name, shader, raster, glyph) in shaders {
        let mut descriptor = TilePipeline::new(
            name.into(),
            RendererSettings::default(),
            shader.describe_vertex(),
            shader.describe_fragment(),
            crate::render::resource::TilePipelineOptions {
                depth_stencil_enabled: true,
                update_stencil: false,
                debug_stencil: false,
                wireframe: false,
                multisampling: false,
                textured: (raster) || (glyph),
            },
        )
        .describe_render_pipeline();
        if glyph {
            if let Some(layout) = descriptor
                .layout
                .as_mut()
                .and_then(|groups| groups.first_mut())
            {
                layout.push(wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                });
            }
        }
        if raster {
            descriptor
                .layout
                .get_or_insert_with(Vec::new)
                .push(crate::raster::paint::layout());
        }
        if glyph {
            let groups = descriptor.layout.get_or_insert_with(Vec::new);
            groups.push(crate::sdf::depth::SymbolDepth::layout());
            groups.push(crate::sdf::SymbolPipeline::tile_uniform_layout_entries());
        }
        let layouts = match name {
            "test line" => vec![projection.as_ref(), &dashes.layout],
            "test globe background" => vec![projection.as_ref(), &globe_bg],
            _ => vec![projection.as_ref()],
        };
        descriptor.initialize_with_prefix_layouts(&device, &layouts);
    }
}

#[test]
fn the_projection_uniform_carries_the_body_radius() {
    let style = crate::style::Style::default();
    let mut view = crate::render::view_state::ViewState::new(
        crate::window::PhysicalSize::new(512, 512).expect("test viewport should be valid"),
        crate::coords::WorldCoords::from((256.0, 256.0)),
        crate::coords::Zoom::default(),
        cgmath::Deg(0.0),
        cgmath::Deg(45.0),
    );
    let earth = super::projection_data_for_view(&style, &view).expect("valid state");
    view.set_body(crate::projection::body::Body {
        radius_meters: 1_737_400.0,
        highest_ground_meters: 10_786.0,
        lowest_ground_meters: -9_129.0,
    });
    let moon = super::projection_data_for_view(&style, &view).expect("valid state");

    assert_eq!(earth.radius_meters, 6_371_008.8_f32);
    assert_eq!(moon.radius_meters, 1_737_400.0);
}

/// Whether `tile`, at its own level, contains `point_tile` at a finer or equal level.
fn tile_covers(
    tile: crate::coords::WorldTileCoords,
    point_tile: crate::coords::WorldTileCoords,
) -> bool {
    let (z, point_z) = (u8::from(tile.z), u8::from(point_tile.z));
    if z > point_z {
        return false;
    }
    let shift = point_z - z;
    tile.x == point_tile.x >> shift && tile.y == point_tile.y >> shift
}

#[test]
fn an_eyes_requests_cover_the_ground_behind_it() {
    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        render::view_state::{CameraPose, ViewState, ViewStatePadding},
    };

    let style: crate::style::Style = serde_json::from_str(
        r#"{"version":8,"sources":{"dem":{"type":"raster-dem","tiles":["https://dem.example/{z}/{x}/{y}.png"],"tileSize":256,"maxzoom":12,"encoding":"terrarium"}},"layers":[],"terrain":{"source":"dem","exaggeration":1}}"#,
    )
    .expect("a terrain style parses");
    let zoom = Zoom::new(13.0);
    let eye_at = LatLon::new(47.26, 11.39);
    let mut own = ViewState::new(
        crate::window::PhysicalSize::new(800, 600).expect("a viewport"),
        WorldCoords::from_lat_lon(eye_at, zoom),
        zoom,
        cgmath::Deg(0.0),
        cgmath::Rad(0.6435011087932844),
    );
    own.set_max_pitch(cgmath::Deg(180.0));
    // Looking north, sixty degrees down from level, two kilometres up.
    own.set_camera_pose(CameraPose {
        position: eye_at,
        altitude_meters: 2000.0,
        bearing: cgmath::Deg(0.0),
        pitch: cgmath::Deg(60.0),
        roll: cgmath::Deg(0.0),
    });
    let mut eyed = ViewState::new(
        crate::window::PhysicalSize::new(800, 600).expect("a viewport"),
        WorldCoords::from_lat_lon(eye_at, zoom),
        zoom,
        cgmath::Deg(0.0),
        cgmath::Rad(0.6435011087932844),
    );
    eyed.set_external_view(
        own.external_view(),
        &crate::projection::ProjectionType::Mercator,
    )
    .expect("the eye is accepted");
    let level = eyed.zoom().zoom_level(crate::coords::TILE_SIZE);
    let world = crate::tcs::world::World::default();
    let region = |padding| {
        super::view_region_for_projection(&style, &eyed, &world, level, padding)
            .expect("the covering succeeds")
            .expect("a frustum covering is explicit")
            .iter()
            .collect::<Vec<_>>()
    };

    // Three kilometres south of the eye, behind its back.
    let behind = LatLon::new(eye_at.latitude - 0.027, eye_at.longitude);
    let behind_tile = WorldCoords::from_lat_lon(behind, zoom).into_world_tile(level, zoom);
    let drawn = region(ViewStatePadding::Tight);
    let requested = region(ViewStatePadding::Loose);
    assert!(
        !drawn.iter().any(|tile| tile_covers(*tile, behind_tile)),
        "the frame does not show what is behind the eye"
    );
    assert!(
        requested.iter().any(|tile| tile_covers(*tile, behind_tile)),
        "the requests reach behind the eye: {} tiles, none covers {behind_tile}",
        requested.len()
    );
    assert!(
        requested.len() <= 1024,
        "the surround stays within the request cap: {}",
        requested.len()
    );
    // The requests hold everything the frame draws.
    for tile in &drawn {
        assert!(
            requested
                .iter()
                .any(|candidate| tile_covers(*candidate, *tile)),
            "{tile} is drawn but not requested"
        );
    }
}

mod orbit_target {
    use cgmath::{Deg, InnerSpace, Matrix4, Rad, SquareMatrix, Vector3};

    use crate::{
        coords::{LatLon, WorldCoords, Zoom},
        projection::ProjectionType,
        render::{
            camera::EyeFrustum,
            projection::globe_camera_for_view,
            view_state::{ExternalAnchor, ExternalView, ViewState},
        },
        window::PhysicalSize,
    };

    fn view() -> ViewState {
        ViewState::new(
            PhysicalSize::new(2330, 1800).expect("viewport"),
            WorldCoords::from((300.0 * 4096.0, 200.0 * 4096.0)),
            Zoom::new(11.67),
            Deg(70.0),
            Deg(36.87),
        )
    }

    #[test]
    fn the_globe_camera_orbits_the_center_elevation_only_when_told_to() {
        let mut state = view();
        state.set_center_elevation(4000.0);
        let sea_level = globe_camera_for_view(&state).expect("camera");
        assert_eq!(
            sea_level.target().magnitude(),
            1.0,
            "the preset orbits sea level"
        );
        state.set_globe_orbits_center(true);
        let raised = globe_camera_for_view(&state).expect("camera");
        let expected = 1.0 + 4000.0 / state.body().radius_meters;
        assert!(
            (raised.target().magnitude() - expected).abs() < 1e-12,
            "the elevation is applied once: {} radii",
            raised.target().magnitude()
        );
    }

    #[test]
    fn a_hosts_eye_stays_where_it_is_placed_whatever_the_center_elevation() {
        let mut state = view();
        state.set_globe_orbits_center(true);
        let external = ExternalView {
            anchor: ExternalAnchor {
                position: LatLon::new(27.765, 88.054),
                altitude_meters: 5000.0,
            },
            view: (Matrix4::from_translation(Vector3::new(0.0, 0.0, 9000.0))
                * Matrix4::from_angle_x(Deg(70.0)))
            .invert()
            .expect("eye"),
            frustum: EyeFrustum::symmetric(Rad(1.2), 2330.0 / 1800.0, 0.1, 1.0e8),
        };
        state
            .set_external_view(external, &ProjectionType::VerticalPerspective)
            .expect("eye");
        state.set_center_elevation(0.0);
        let low = globe_camera_for_view(&state).expect("camera");
        state.set_center_elevation(4000.0);
        let high = globe_camera_for_view(&state).expect("camera");
        assert!(high.is_external_eye());
        assert_eq!(low.camera_position(), high.camera_position());
        assert_eq!(low.view_projection(), high.view_projection());
        assert_eq!(low.clipping_plane(), high.clipping_plane());
        assert_eq!(low.target(), high.target());
        // Nor does the elevation reach the projection data drawn with the eye.
        let style = vertical_perspective();
        state.set_center_elevation(0.0);
        let low = super::super::projection_data_for_view(&style, &state).expect("data");
        state.set_center_elevation(4000.0);
        let high = super::super::projection_data_for_view(&style, &state).expect("data");
        assert_eq!(low.center_clip_w, high.center_clip_w);
        assert_eq!(low.main_matrix, high.main_matrix);
    }

    fn vertical_perspective() -> crate::style::Style {
        serde_json::from_str(
            r#"{"version":8,"sources":{},"layers":[],"projection":{"type":"vertical-perspective"}}"#,
        )
        .expect("style")
    }

    #[test]
    fn screen_sizes_scale_with_the_distance_to_the_raised_target() {
        let style = vertical_perspective();
        let mut state = view();
        state.set_globe_orbits_center(true);
        state.set_center_elevation(4000.0);
        let data = super::super::projection_data_for_view(&style, &state).expect("data");
        let camera = globe_camera_for_view(&state).expect("camera");
        let target_w = (camera.wgpu_view_projection() * camera.target().extend(1.0)).w;
        let sea_level = camera.wgpu_view_projection()
            * crate::projection::globe::lat_lon_to_unit_sphere(camera.center()).extend(1.0);
        assert!(
            (f64::from(data.center_clip_w) / target_w - 1.0).abs() < 1e-6,
            "center w {} is not the raised target's {target_w}",
            data.center_clip_w
        );
        assert!(
            (target_w - sea_level.w).abs() > 1.0,
            "the raised target and the sea-level center lie apart: {target_w} and {}",
            sea_level.w
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod pure_globe;
