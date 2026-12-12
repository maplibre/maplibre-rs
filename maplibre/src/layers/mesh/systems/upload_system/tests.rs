//! Unit tests for mesh GPU pool replacement, empty-bucket removal, capacity fallback, and eviction.
#![allow(clippy::expect_used, clippy::panic)]

use std::mem::size_of;

use rustc_hash::FxHashSet;

use super::{
    pool_sync::{GenericMeshPool, MeshStyleKey, MeshUploadState, MeshViewKey},
    run_mesh_uploads, sync_pool_and_upload_tiles,
};
use crate::{
    coords::{WorldTileCoords, ZoomLevel},
    io::vector_tile::MeshHeightMode,
    mesh::{AvailableMeshLayerBucket, MeshFeatureSpan, MeshLayerBucketComponent, MeshLayerPayload},
    render::{
        resource::{BackingBufferDescriptor, BufferPool, OverAlignedVertexBuffer, Queue},
        shaders::{FillShaderFeatureMetadata, MeshVertex},
    },
    style::{light::ExtrusionLight, Style},
    tcs::tiles::Tiles,
};

#[derive(Debug)]
struct TestBuffer {
    size: wgpu::BufferAddress,
}

struct TestQueue;

impl Queue<TestBuffer> for TestQueue {
    fn write_buffer(&self, buffer: &TestBuffer, offset: wgpu::BufferAddress, data: &[u8]) {
        if offset + data.len() as wgpu::BufferAddress > buffer.size {
            panic!("write out of bounds");
        }
    }
}

fn make_pool(vertex_cap_bytes: u64) -> GenericMeshPool<TestQueue, TestBuffer> {
    BufferPool::new(
        BackingBufferDescriptor::new(
            TestBuffer {
                size: vertex_cap_bytes,
            },
            vertex_cap_bytes,
        ),
        BackingBufferDescriptor::new(TestBuffer { size: 4096 }, 4096),
        BackingBufferDescriptor::new(TestBuffer { size: 4096 }, 4096),
        BackingBufferDescriptor::new(TestBuffer { size: 4096 }, 4096),
    )
}

fn mesh_style() -> Style {
    serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "v": {"type": "vector", "tiles": ["https://tiles.example/{z}/{x}/{y}.mlt"]}
        },
        "layers": [
            {
                "id": "landmarks-3d",
                "type": "mesh",
                "source": "v",
                "source-layer": "landmarks",
                "paint": {"mesh-color": "#ff0000"}
            }
        ]
    }))
    .expect("style")
}

fn make_bucket(
    coords: WorldTileCoords,
    tri_count: usize,
    height_mode: MeshHeightMode,
) -> AvailableMeshLayerBucket {
    let vert_count = tri_count * 3;
    let vertices: Vec<MeshVertex> = (0..vert_count)
        .map(|i| MeshVertex::new([i as f32 * 10.0, 100.0], 20.0, [0.0, 0.0, 1.0]))
        .collect();
    let indices: Vec<u32> = (0..vert_count as u32).collect();
    let vertex_colors =
        vec![FillShaderFeatureMetadata::from_rgba([1.0, 0.0, 0.0, 1.0]); vert_count];
    AvailableMeshLayerBucket {
        coords,
        source_layer: "landmarks".to_owned(),
        style_layer_id: "landmarks-3d".to_owned(),
        height_mode,
        buffer: OverAlignedVertexBuffer::from_vecs(vertices, indices, vert_count as u32),
        vertex_colors,
        features: vec![MeshFeatureSpan {
            bbox_center: [100.0, 100.0],
            vertex_range: 0..(vert_count as u32),
            index_range: 0..(vert_count as u32),
        }],
        cpu_released: false,
    }
}

fn resident_vertex_count(
    pool: &GenericMeshPool<TestQueue, TestBuffer>,
    coords: WorldTileCoords,
    style_layer_id: &str,
) -> Option<usize> {
    pool.as_ref()
        .get_layers(coords)?
        .iter()
        .find(|entry| entry.style_layer.id == style_layer_id)
        .map(|entry| {
            let range = entry.vertices_buffer_range();
            ((range.end - range.start) as usize) / size_of::<MeshVertex>()
        })
}

fn test_keys(style: &Style) -> (MeshStyleKey, MeshViewKey) {
    (
        MeshStyleKey {
            style_rev: style.revision(),
        },
        MeshViewKey {
            zoom: 15.0,
            bearing: 0.0,
            light: ExtrusionLight::default(),
        },
    )
}

#[test]
fn resident_bucket_replaced_updates_vertex_count_and_empty_removes_layer() {
    let coords = WorldTileCoords::from((16384, 16384, ZoomLevel::new(15)));
    let style = mesh_style();
    let mut tiles = Tiles::default();
    let mut pool = make_pool(4096);
    let queue = TestQueue;
    let protected = FxHashSet::default();
    let mut state = MeshUploadState::default();

    tiles
        .spawn_mut(coords)
        .expect("spawn")
        .insert(MeshLayerBucketComponent {
            layers: vec![make_bucket(coords, 1, MeshHeightMode::Absolute)],
            pending_replacements: Vec::new(),
            uploaded_stamp: None,
            dem_epoch: 0,
            evicted_after_release: false,
        });

    let (style_key, view_key) = test_keys(&style);
    sync_pool_and_upload_tiles(
        &mut tiles,
        &mut pool,
        &queue,
        &style,
        (style_key, view_key, 1, 0, None),
        (&protected, &mut state),
    );
    assert!(pool.has_layer(coords, "landmarks-3d"));
    assert_eq!(
        resident_vertex_count(&pool, coords, "landmarks-3d"),
        Some(3)
    );

    // Stage a replacement with 2 triangles (6 vertices) and verify the pool entry updates.
    tiles
        .query_mut::<&mut MeshLayerBucketComponent>(coords)
        .expect("component")
        .ingest_bucket(make_bucket(coords, 2, MeshHeightMode::Absolute));
    sync_pool_and_upload_tiles(
        &mut tiles,
        &mut pool,
        &queue,
        &style,
        (style_key, view_key, 2, 0, None),
        (&protected, &mut state),
    );
    assert!(pool.has_layer(coords, "landmarks-3d"));
    assert_eq!(
        resident_vertex_count(&pool, coords, "landmarks-3d"),
        Some(6)
    );
    assert!(tiles
        .query::<&MeshLayerBucketComponent>(coords)
        .expect("component")
        .pending_replacements
        .is_empty());

    // Stage an empty replacement and verify the resident pool entry is removed.
    let empty = MeshLayerPayload::empty(coords, "landmarks", "landmarks-3d");
    tiles
        .query_mut::<&mut MeshLayerBucketComponent>(coords)
        .expect("component")
        .ingest_bucket(AvailableMeshLayerBucket {
            coords: empty.coords,
            source_layer: empty.source_layer,
            style_layer_id: empty.style_layer_id,
            height_mode: empty.height_mode,
            buffer: empty.buffer,
            vertex_colors: empty.vertex_colors,
            features: empty.features,
            cpu_released: false,
        });
    sync_pool_and_upload_tiles(
        &mut tiles,
        &mut pool,
        &queue,
        &style,
        (style_key, view_key, 3, 0, None),
        (&protected, &mut state),
    );
    assert!(
        !pool.has_layer(coords, "landmarks-3d"),
        "empty replacement bucket must remove resident pool layer"
    );
}

#[test]
fn replacement_removes_and_reallocates_same_frame_when_pool_cannot_hold_both() {
    let coords = WorldTileCoords::from((16384, 16384, ZoomLevel::new(15)));
    let style = mesh_style();
    let mut tiles = Tiles::default();
    // Fits one 6-vertex bucket (96 bytes), but cannot hold 6 + 6 = 12 vertices simultaneously.
    let mut pool = make_pool((6 * size_of::<MeshVertex>()) as u64);
    let queue = TestQueue;
    let protected = FxHashSet::from_iter([coords]);
    let mut state = MeshUploadState::default();

    tiles
        .spawn_mut(coords)
        .expect("spawn")
        .insert(MeshLayerBucketComponent {
            layers: vec![make_bucket(coords, 2, MeshHeightMode::Absolute)],
            pending_replacements: Vec::new(),
            uploaded_stamp: None,
            dem_epoch: 0,
            evicted_after_release: false,
        });

    let (style_key, view_key) = test_keys(&style);
    sync_pool_and_upload_tiles(
        &mut tiles,
        &mut pool,
        &queue,
        &style,
        (style_key, view_key, 1, 0, None),
        (&protected, &mut state),
    );
    assert_eq!(
        resident_vertex_count(&pool, coords, "landmarks-3d"),
        Some(6)
    );

    tiles
        .query_mut::<&mut MeshLayerBucketComponent>(coords)
        .expect("component")
        .ingest_bucket(make_bucket(coords, 1, MeshHeightMode::Absolute));
    sync_pool_and_upload_tiles(
        &mut tiles,
        &mut pool,
        &queue,
        &style,
        (style_key, view_key, 2, 0, None),
        (&protected, &mut state),
    );
    assert_eq!(
        resident_vertex_count(&pool, coords, "landmarks-3d"),
        Some(3)
    );
    assert!(tiles
        .query::<&MeshLayerBucketComponent>(coords)
        .expect("component")
        .pending_replacements
        .is_empty());
}

#[test]
fn evicted_after_release_tile_does_not_force_per_frame_rescan() {
    let coords = WorldTileCoords::from((16384, 16384, ZoomLevel::new(15)));
    let style = mesh_style();
    let mut tiles = Tiles::default();
    let mut pool = make_pool(4096);
    let queue = TestQueue;
    let protected = FxHashSet::default();
    let mut state = MeshUploadState::default();
    let _ = state.style_layers(&style);

    tiles
        .spawn_mut(coords)
        .expect("spawn")
        .insert(MeshLayerBucketComponent {
            layers: vec![make_bucket(coords, 1, MeshHeightMode::Absolute)],
            pending_replacements: Vec::new(),
            uploaded_stamp: None,
            dem_epoch: 0,
            evicted_after_release: false,
        });

    let (style_key, view_key) = test_keys(&style);
    assert!(run_mesh_uploads(
        &mut tiles,
        &mut pool,
        &queue,
        (style_key, view_key, 0, None),
        (&protected, &mut state),
    ));
    // Simulate GPU eviction after CPU geometry release and force a stamp mismatch.
    pool.remove_layer(coords, "landmarks-3d");
    tiles
        .query_mut::<&mut MeshLayerBucketComponent>(coords)
        .expect("component")
        .uploaded_stamp = None;

    let all_done = run_mesh_uploads(
        &mut tiles,
        &mut pool,
        &queue,
        (style_key, view_key, 0, None),
        (&protected, &mut state),
    );
    let comp = tiles
        .query::<&MeshLayerBucketComponent>(coords)
        .expect("component");
    assert!(
        comp.evicted_after_release,
        "evicted released layer must flag refetch"
    );
    assert!(
        all_done,
        "tiles awaiting refetch must not keep all_done false every frame"
    );
    assert!(
        comp.uploaded_stamp.is_some(),
        "tile must stamp itself so upload_system skips rescanning until refetch arrives"
    );
}
