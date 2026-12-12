#![allow(clippy::expect_used)]

#[test]
fn terrain_tiles_draw_in_gl_js_covering_order() {
    use cgmath::Deg;

    use crate::{
        coords::{WorldCoords, WorldTileCoords, Zoom},
        render::view_state::ViewState,
        window::PhysicalSize,
    };
    let world_size = 512.0 * 2_f64.powf(9.64);
    let view = ViewState::new(
        PhysicalSize::new(512, 512).expect("size"),
        WorldCoords::from((0.185_461 * world_size, 0.392_890 * world_size)),
        Zoom::new(9.64),
        Deg(0.0),
        Deg(36.0),
    );
    let key = super::targets::draw_order_key(&crate::style::Style::default(), &view, 256.0);
    let mut tiles: Vec<WorldTileCoords> = [
        (10, 188, 402),
        (4, 2, 5),
        (8, 48, 100),
        (9, 95, 201),
        (7, 24, 49),
    ]
    .into_iter()
    .map(|(z, x, y)| WorldTileCoords::from((x, y, crate::coords::ZoomLevel::new(z))))
    .collect();
    tiles.sort_by(|left, right| key(left).total_cmp(&key(right)));
    let order: Vec<u8> = tiles.iter().map(|tile| u8::from(tile.z)).collect();
    assert_eq!(order, [9, 8, 7, 4, 10]);
}

#[test]
fn a_level_eyes_drapes_fit_the_texture_budget_its_horizon_would_exceed() {
    use crate::{
        render::memory_budget::MemoryBudget, tcs::world::World,
        terrain::request_system::DrapeRequests,
    };
    let (style, view) = crate::render::projection::sea_eye();
    let mut world = World::default();
    let surfaces = crate::render::projection::terrain_region(
        &style,
        &view,
        &world,
        256,
        crate::render::view_state::ViewStatePadding::Tight,
    )
    .expect("covering")
    .expect("region")
    .iter()
    .count();
    let allowed = MemoryBudget::default().drape_textures_allowed();
    assert!(
        surfaces > allowed,
        "the eye sees {surfaces} surface tiles, too few to test the {allowed}-texture budget"
    );
    super::targets::target_specs(&style, &view, &mut world).expect("targets");
    let drapes = world
        .resources
        .get::<DrapeRequests>()
        .map_or(0, |requests| requests.0.len());
    assert!(
        (1..=allowed).contains(&drapes),
        "{drapes} drapes for {surfaces} surface tiles, {allowed} allowed"
    );
}

#[cfg(feature = "raster")]
#[tokio::test]
async fn steep_tilt_low_altitude_sonora_pass_sectional_drapes_every_visible_terrain_tile() {
    use cgmath::Deg;

    use crate::{
        coords::{LatLon, WorldCoords, WorldTileCoords, Zoom},
        io::tile_sources::{RasterSourceId, TileKind},
        projection::ProjectionType,
        raster::resource::RasterResources,
        render::{
            eventually::Eventually,
            eye_covering::RasterCoverings,
            settings::Msaa,
            tile_view_pattern::{HasTile, ViewTileSources},
            view_state::{CameraOptions, NavigationMode, ViewState},
        },
        style::Style,
        tcs::world::World,
        terrain::drape_targets::{Arrivals, ShapeSpec, TargetSpec},
        window::PhysicalSize,
    };

    #[derive(Default)]
    struct TestRasterReady(std::collections::HashSet<(RasterSourceId, WorldTileCoords)>);

    impl HasTile for TestRasterReady {
        fn has_source_tile(
            &self,
            source: &RasterSourceId,
            coords: WorldTileCoords,
            _world: &World,
        ) -> bool {
            self.0.contains(&(source.clone(), coords))
        }

        fn has_tile(&self, coords: WorldTileCoords, _world: &World) -> bool {
            self.0.iter().any(|(_, c)| *c == coords)
        }
    }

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

    let style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "projection": { "type": "vertical-perspective" },
        "terrain": { "source": "terrainSource", "exaggeration": 1.0 },
        "sources": {
            "terrainSource": {
                "type": "raster-dem",
                "tiles": ["https://dem.invalid/{z}/{x}/{y}.png"],
                "tileSize": 512,
                "minzoom": 0,
                "maxzoom": 12
            },
            "vfr_sectional": {
                "type": "raster",
                "tiles": ["https://sec.invalid/{z}/{x}/{y}.png"],
                "tileSize": 128,
                "minzoom": 0,
                "maxzoom": 12,
                "bounds": [-180.0, 16.63619, -63.28125, 71.96539]
            },
            "vfr_terminal": {
                "type": "raster",
                "tiles": ["https://tac.invalid/{z}/{x}/{y}.png"],
                "tileSize": 128,
                "minzoom": 10,
                "maxzoom": 12,
                "bounds": [-123.75, 31.65338, -68.90625, 49.15297]
            }
        },
        "layers": [
            { "id": "bg", "type": "background", "paint": { "background-color": "#131a24" } },
            { "id": "vfr-sectional-drape", "type": "raster", "source": "vfr_sectional", "minzoom": 0 },
            { "id": "vfr-terminal-drape", "type": "raster", "source": "vfr_terminal", "minzoom": 9.6 }
        ]
    }))
    .expect("style");

    let center = LatLon::new(38.33, -119.63);
    let z = Zoom::new(12.5);
    let mut view = ViewState::new(
        PhysicalSize::new(2420, 1668).expect("size"),
        WorldCoords::from_lat_lon(center, z),
        z,
        Deg(82.0),
        cgmath::Rad(0.6435011087932844),
    );
    view.set_navigation_mode(
        NavigationMode::FreeGlobe,
        &ProjectionType::VerticalPerspective,
    )
    .expect("free globe");
    view.jump_to(CameraOptions {
        center: Some(center),
        zoom: Some(12.5),
        pitch: Some(Deg(82.0)),
        bearing: Some(Deg(35.0)),
        ..CameraOptions::default()
    })
    .expect("jump");

    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add_resource_query::<&TestRasterReady>(TileKind::Raster);
    world.resources.insert(sources);
    let mut raster_resources = RasterResources::new(Msaa { samples: 1 }, &device, pipeline);
    raster_resources.update_layer_sources(&style);
    world
        .resources
        .insert(Eventually::Initialized(raster_resources));

    let vfr_sec = RasterSourceId::from("vfr_sectional");
    let vfr_tac = RasterSourceId::from("vfr_terminal");

    let surface_region = crate::render::projection::terrain_region(
        &style,
        &view,
        &world,
        512,
        crate::render::view_state::ViewStatePadding::Tight,
    )
    .expect("terrain covering")
    .expect("terrain region");
    let surface_tiles: Vec<_> = surface_region.iter().collect();
    assert!(!surface_tiles.is_empty());

    let raster_coverings: RasterCoverings = crate::render::eye_covering::raster_source_regions(
        &style,
        &view,
        &world,
        crate::render::view_state::ViewStatePadding::Tight,
    )
    .expect("raster coverings");
    let sec_tiles = raster_coverings
        .iter()
        .find(|(src, _)| src == &vfr_sec)
        .map(|(_, t)| t.as_slice())
        .expect("vfr_sectional covering");
    let tac_tiles = raster_coverings
        .iter()
        .find(|(src, _)| src == &vfr_tac)
        .map(|(_, t)| t.as_slice())
        .expect("vfr_terminal covering");

    // 1. Mark vfr_sectional stand-ins ready at every surface tile and loaded sectional tiles;
    //    leave vfr_terminal completely unloaded (simulating distant tiles still pending / 404).
    let mut ready_set = TestRasterReady::default();
    for tile in &surface_tiles {
        let clamped = if u8::from(tile.z) > 12 {
            let mut p = *tile;
            while u8::from(p.z) > 12 {
                p = p.get_parent().expect("parent");
            }
            p
        } else {
            *tile
        };
        ready_set.0.insert((vfr_sec.clone(), clamped));
    }
    for tile in sec_tiles {
        ready_set.0.insert((vfr_sec.clone(), *tile));
    }
    world.resources.insert(ready_set);

    let targets = super::layer_specs::select_targets_as(
        surface_tiles.iter().copied(),
        &style,
        &world,
        &raster_coverings,
        Arrivals::OverStandIn,
    );
    let specs: Vec<TargetSpec> = targets
        .into_iter()
        .map(|(coords, shapes)| {
            let absent_sources: Vec<_> = shapes
                .iter()
                .filter(|s| s.absent)
                .filter_map(|s| s.raster_source.clone())
                .collect();
            let shape_specs: Vec<_> = shapes
                .into_iter()
                .filter(|s| !s.absent)
                .map(|s| ShapeSpec {
                    view_complete: s.view_complete,
                    source: s.coords,
                    is_vector: false,
                    vector_layers: Vec::new(),
                    raster_layers: vec![(
                        if s.raster_source.as_ref() == Some(&vfr_sec) {
                            "vfr-sectional-drape".to_string()
                        } else {
                            "vfr-terminal-drape".to_string()
                        },
                        0,
                        false,
                    )],
                    empty_raster_source: None,
                })
                .collect();
            TargetSpec {
                coords,
                shapes: shape_specs,
                absent_sources,
            }
        })
        .collect();

    // Verify no visible terrain tile had vfr_sectional falsely marked absent, and every
    // coarse distant terrain tile (z < 10) is immediately ready to drape with vfr_sectional
    // while vfr_terminal is still loading.
    let mut has_coarse_distant = false;
    for spec in &specs {
        assert!(
            !spec.absent_sources.contains(&vfr_sec),
            "visible terrain tile {} lost vfr_sectional covering",
            spec.coords
        );
        if u8::from(spec.coords.z) < 10 {
            has_coarse_distant = true;
            assert!(
                super::readiness::ready(spec, &style, 12.5, &world, false),
                "distant coarse terrain tile {} blocked from draping vfr_sectional while vfr_terminal pending",
                spec.coords
            );
        }
    }
    assert!(
        has_coarse_distant,
        "steep tilt view should include distant terrain tiles below z=10"
    );

    // 2. Now simulate 404 (Missing) responses on vfr_terminal down to source minzoom=10
    //    (z=9 never fetched, mirroring request_system::missing_tile_fallback(coords, 10)).
    for tile in tac_tiles {
        let mut cur = Some(*tile);
        while let Some(c) = cur {
            if u8::from(c.z) < 10 {
                break;
            }
            let mut comp = crate::raster::RasterLayersDataComponent::default();
            comp.record(crate::raster::RasterLayerData::Missing(
                crate::raster::MissingRasterLayerData {
                    coords: c,
                    source: vfr_tac.clone(),
                },
            ));
            world.tiles.spawn_mut(c).expect("spawn").insert(comp);
            cur = c.get_parent();
        }
    }
    let settled_targets = super::layer_specs::select_targets_as(
        surface_tiles.iter().copied(),
        &style,
        &world,
        &raster_coverings,
        Arrivals::OverStandIn,
    );
    for (coords, shapes) in settled_targets {
        let absent_sources: Vec<_> = shapes
            .iter()
            .filter(|s| s.absent)
            .filter_map(|s| s.raster_source.clone())
            .collect();
        let shape_specs: Vec<_> = shapes
            .into_iter()
            .filter(|s| !s.absent)
            .map(|s| ShapeSpec {
                view_complete: s.view_complete,
                source: s.coords,
                is_vector: false,
                vector_layers: Vec::new(),
                raster_layers: vec![(
                    if s.raster_source.as_ref() == Some(&vfr_sec) {
                        "vfr-sectional-drape".to_string()
                    } else {
                        "vfr-terminal-drape".to_string()
                    },
                    0,
                    false,
                )],
                empty_raster_source: None,
            })
            .collect();
        let spec = TargetSpec {
            coords,
            shapes: shape_specs,
            absent_sources,
        };
        assert!(
            super::readiness::ready(&spec, &style, 12.5, &world, false),
            "settled terrain tile {coords} failed readiness after vfr_terminal 404s"
        );
    }
}

#[test]
fn hi_res_drape_cooldown_holds_1024_across_brief_pan_pauses_and_respects_static_clock() {
    let mut cooldown = crate::terrain::queue_system::steady_cache::DrapeHiResCooldown::default();
    let t0 = std::time::Duration::ZERO;
    assert!(!cooldown.update_at(false, false, t0));
    assert!(cooldown.update_at(true, false, t0));
    // Static clock (now == prev) must not artificially hold 1024px in deterministic tests.
    assert!(!cooldown.update_at(false, false, t0));

    // Advancing clock holds 1024px across brief stationary pauses within 220ms.
    assert!(cooldown.update_at(true, false, t0));
    assert!(cooldown.update_at(false, false, std::time::Duration::from_millis(120)));
    assert!(!cooldown.update_at(false, false, std::time::Duration::from_millis(230)));
    assert!(cooldown.update_at(false, true, std::time::Duration::from_millis(240)));
}
