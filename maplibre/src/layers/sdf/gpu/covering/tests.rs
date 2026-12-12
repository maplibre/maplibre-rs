use super::*;

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
impl SymbolCovering {
    pub(in crate::layers::sdf) fn for_test(
        device: &wgpu::Device,
        tiles: Vec<WorldTileCoords>,
        held_tiles: Vec<WorldTileCoords>,
        visible_ids: Vec<crate::style::StyleLayerId>,
    ) -> Self {
        let slot_stride = uniform_slot_stride(device);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test covering"),
            size: u64::from(slot_stride),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = SymbolPipeline::tile_uniform_layout(device);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("test covering bind group"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: std::num::NonZeroU64::new(size_of::<SymbolTileUniform>() as u64),
                }),
            }],
        });
        Self {
            tiles,
            held_tiles,
            buffer,
            bind_group,
            slot_stride,
            selection_key: None,
            last_upload_view: None,
            uniform_bytes_scratch: Vec::new(),
            last_uploaded_bytes: Vec::new(),
            tiles_version: 1,
            phase_key: None,
            queue_scratch: Vec::new(),
            visible_key: None,
            visible_hash: 0,
            visible_ids,
        }
    }
}

#[test]
fn parent_labels_remain_until_every_visible_replacement_is_ready() {
    let parent = WorldTileCoords::default();
    let children = parent.get_children();
    for count in 0..children.len() {
        let ready: HashSet<_> = std::iter::once(parent)
            .chain(children.iter().take(count).copied())
            .collect();
        let result = select(&children, |tile| ready.contains(&tile));
        assert!(result.contains(&parent));
        assert_eq!(result.len(), count + 1);
        assert!(children
            .iter()
            .take(count)
            .all(|child| result.contains(child)));
    }
    let mut expected = children.to_vec();
    expected.sort_by_key(|tile| (tile.z, tile.y, tile.x));
    assert_eq!(select(&children, |_| true), expected);
    for _ in 0..100 {
        assert_eq!(select(&children, |_| true), expected);
    }
}

#[test]
fn missing_assets_do_not_clear_an_available_ancestor() {
    let parent = WorldTileCoords::default();
    let child = parent.get_children()[0];
    let grandchild = child.get_children()[0];
    assert_eq!(select(&[grandchild], |tile| tile == parent), vec![parent]);
    assert_eq!(
        select(&[grandchild], |tile| tile == child || tile == parent),
        vec![child]
    );
    assert_eq!(
        select(&[grandchild], |tile| tile == grandchild),
        vec![grandchild]
    );
}

#[test]
fn zoom_out_keeps_complete_ready_children_without_falling_back_to_coarse_ancestor() {
    let root = WorldTileCoords::default();
    let child_z1 = root.get_children()[0];
    let target_z2 = child_z1.get_children()[0];
    let ready_children = target_z2.get_children();
    let result = select(&[target_z2], |tile| {
        tile == root || ready_children.contains(&tile)
    });
    let mut expected = ready_children.to_vec();
    expected.sort_by_key(|tile| (tile.z, tile.y, tile.x));
    assert_eq!(result, expected);
    assert!(!result.contains(&root));
}

#[test]
fn zoom_out_combines_partial_ready_children_with_ready_ancestor() {
    let root = WorldTileCoords::default();
    let child_z1 = root.get_children()[0];
    let target_z2 = child_z1.get_children()[0];
    let ready_children = target_z2.get_children();
    let result = select(&[target_z2], |tile| {
        tile == root || tile == ready_children[0] || tile == ready_children[1]
    });
    let mut expected = vec![root, ready_children[0], ready_children[1]];
    expected.sort_by_key(|tile| (tile.z, tile.y, tile.x));
    assert_eq!(result, expected);
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
#[tokio::test]
async fn ready_rejects_in_flight_vector_tiles_and_staged_replacements() {
    use crate::{
        coords::ZoomLevel, io::tile_sources::TileKind, render::tile_view_pattern::ViewTileSources,
        sdf::SymbolLayerReplacements, tcs::world::World, vector::VectorLayerBucketComponent,
    };

    let coords = WorldTileCoords::from((1051, 673, ZoomLevel::new(11)));
    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add::<crate::vector::VectorTilesDone>(TileKind::Vector);
    world.resources.insert(sources);
    let (_, renderer) = crate::headless::create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let pool = SymbolBufferPool::from_device_with_sizes(
        &renderer.device,
        crate::render::settings::BufferPoolSizes::default_symbols(),
    );
    world.resources.insert(Eventually::Initialized(pool));

    world
        .tiles
        .spawn_mut(coords)
        .expect("coords")
        .insert(SymbolLayersDataComponent {
            layers: Vec::new(),
            pending_assets: false,
            uploaded_stamp: None,
            atlas_zoom_q32: None,
        })
        .insert(VectorLayerBucketComponent {
            failed: false,
            done: false,
            layers: Vec::new(),
            overscaled_zoom: 0,
            uploaded_stamp: None,
        });
    assert!(
        !ready(&world, &[], coords),
        "tile with in-flight vector build must not claim symbol readiness yet"
    );

    if let Some(v) = world
        .tiles
        .query_mut::<&mut VectorLayerBucketComponent>(coords)
    {
        v.done = true;
    }
    assert!(ready(&world, &[], coords));

    world
        .tiles
        .spawn_mut(coords)
        .expect("coords")
        .insert(SymbolLayerReplacements {
            symbols: vec![crate::sdf::SymbolLayerData {
                atlas: None,
                coords,
                source_layer: "place".into(),
                style_layer_id: "label_city".into(),
                buffer: crate::render::resource::OverAlignedVertexBuffer::empty(),
                features: Vec::new(),
            }],
            keep_symbols: false,
            revision: 1,
            ..SymbolLayerReplacements::default()
        });
    assert!(
        !ready(&world, &[], coords),
        "staged non-keep replacements must defer readiness until uploaded"
    );

    if let Some(rep) = world
        .tiles
        .query_mut::<&mut SymbolLayerReplacements>(coords)
    {
        rep.symbols.clear();
    }
    if let Some(sym) = world
        .tiles
        .query_mut::<&mut SymbolLayersDataComponent>(coords)
    {
        sym.uploaded_stamp = Some((1, 0));
    }
    if let Some(v) = world
        .tiles
        .query_mut::<&mut VectorLayerBucketComponent>(coords)
    {
        v.done = false;
    }
    assert!(
        ready(&world, &[], coords),
        "already-uploaded symbol tile must remain ready during an in-flight GeoJSON refresh"
    );
}

#[cfg(all(feature = "headless", feature = "thread-safe-futures"))]
#[tokio::test]
async fn select_held_tiles_bridges_multi_zoom_transitions_until_primary_commits() {
    use bytemuck::Zeroable;
    use rustc_hash::FxHashMap;

    use crate::{
        coords::ZoomLevel,
        render::{resource::OverAlignedVertexBuffer, shaders::SDFShaderFeatureMetadata},
        style::StyleLayerId,
    };

    let (_, renderer) = crate::headless::create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut pool = SymbolBufferPool::from_device_with_sizes(
        &renderer.device,
        crate::render::settings::BufferPoolSizes::default_symbols(),
    );
    let z12 = WorldTileCoords::from((2103, 1346, ZoomLevel::new(12)));
    let z11 = WorldTileCoords::from((1051, 673, ZoomLevel::new(11)));
    let z10 = WorldTileCoords::from((525, 336, ZoomLevel::new(10)));
    let city: crate::style::layer::StyleLayer = serde_json::from_value(serde_json::json!({
        "id": "label_city",
        "type": "symbol",
        "source": "openmaptiles",
        "source-layer": "place"
    }))
    .expect("style layer");
    let city_id = StyleLayerId::intern("label_city");
    let geometry = OverAlignedVertexBuffer::from_vecs(
        vec![crate::render::shaders::GpuSymbolQuad::zeroed(); 1],
        Vec::new(),
        1,
    );
    let meta = [SDFShaderFeatureMetadata::zeroed(); 1];
    for tile in [z12, z11, z10] {
        pool.allocate_layer_geometry(
            &renderer.queue,
            tile,
            city.clone(),
            &geometry,
            Zeroable::zeroed(),
            &meta,
        )
        .expect("alloc symbol tile");
    }

    let z12_alloc = pool.as_ref().get_layers(z12).expect("z12")[0].allocation_id();
    let mut uploaded: FxHashMap<(WorldTileCoords, StyleLayerId), u64> = FxHashMap::default();
    uploaded.insert((z12, city_id), z12_alloc);
    let mut placed = PlacedSymbolTiles::default();
    placed.sync_from_uploaded(&pool, &uploaded, |&id| id);

    let held_1 = held::select_held_tiles(Some(&pool), &[city_id], Some(&placed), &[z11], &[z12]);
    assert_eq!(held_1, vec![z12]);

    let held_2 =
        held::select_held_tiles(Some(&pool), &[city_id], Some(&placed), &[z10], &[z11, z12]);
    assert_eq!(held_2, vec![z12]);

    let z10_alloc = pool.as_ref().get_layers(z10).expect("z10")[0].allocation_id();
    uploaded.insert((z10, city_id), z10_alloc);
    placed.sync_from_uploaded(&pool, &uploaded, |&id| id);
    let held_3 =
        held::select_held_tiles(Some(&pool), &[city_id], Some(&placed), &[z10], &[z10, z12]);
    assert!(held_3.is_empty());
}

#[test]
fn pure_globe_covering_key_elides_flat_mvp_matrix_changes_across_pan() {
    let style = crate::style::Style::from_document(crate::style::StyleDocument {
        projection: Some(
            crate::style::expression::projection::ProjectionSpecification {
                projection_type: crate::projection::ProjectionType::Globe,
            },
        ),
        ..Default::default()
    });
    let zoom = crate::coords::Zoom::new(2.0);
    let size = crate::window::PhysicalSize::new(800, 600).expect("size");
    let v1 = ViewState::new(
        size,
        crate::coords::WorldCoords::from_lat_lon(crate::coords::LatLon::new(10.0, 10.0), zoom),
        zoom,
        cgmath::Deg(0.0),
        cgmath::Rad(0.6435),
    );
    let v2 = ViewState::new(
        size,
        crate::coords::WorldCoords::from_lat_lon(crate::coords::LatLon::new(12.0, 15.0), zoom),
        zoom,
        cgmath::Deg(0.0),
        cgmath::Rad(0.6435),
    );
    assert!(is_pure_globe(&style, &v1));
    assert_eq!(
        CoveringViewKey::of(&v1, None),
        CoveringViewKey::of(&v2, None)
    );
}
