//! Uploads 3D landmark mesh buckets to [`MeshBufferPool`] and re-grounds `Ground` meshes on DEM updates.

mod pool_sync;
#[cfg(test)]
mod tests;

use std::{fmt::Debug, sync::Arc};

use pool_sync::{
    current_style_and_view_keys, mesh_layer_metadata, sync_pool_style_layers,
    update_pool_layer_metadata, GenericMeshPool, MeshStyleKey, MeshUploadState, MeshViewKey,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    context::MapContext,
    coords::WorldTileCoords,
    io::{tile_sources::TileKind, vector_tile::MeshHeightMode},
    mesh::{
        style_has_mesh_layers, AvailableMeshLayerBucket, MeshBufferPool, MeshLayerBucketComponent,
    },
    render::{
        eventually::{Eventually, Eventually::Initialized},
        resource::{AllocationError, LayerGeometryUpload, OverAlignedVertexBuffer, Queue},
        shaders::MeshVertex,
        tile_view_pattern::WgpuTileViewPattern,
    },
    schedule::system::SystemResult,
    style::{layer::StyleLayer, Style},
    terrain::{dem_lookup::DemLookup, source::dem_source},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GroundOffsetSlot {
    Committed(WorldTileCoords, usize),
    Pending(WorldTileCoords, usize),
}

type GroundOffsetMap = FxHashMap<GroundOffsetSlot, Vec<f32>>;

struct TileUploadContext<'a> {
    style_layers: &'a FxHashMap<String, Arc<StyleLayer>>,
    view_key: MeshViewKey,
    target_stamp: (u64, u64),
    dem_epoch: u64,
    protected: &'a FxHashSet<WorldTileCoords>,
    ground_offsets: &'a GroundOffsetMap,
}

pub(crate) fn upload_system(
    MapContext {
        world,
        style,
        view_state,
        renderer,
        ..
    }: &mut MapContext,
) -> SystemResult {
    if renderer.settings.buffer_pools.is_empty() {
        return Ok(());
    }
    let has_mesh_layers = style_has_mesh_layers(style);
    let mut upload_state = world
        .resources
        .remove::<MeshUploadState>()
        .unwrap_or_default();
    let Some(mut pool_res) = world.resources.remove::<Eventually<MeshBufferPool>>() else {
        world.resources.insert(upload_state);
        return Ok(());
    };

    if let Initialized(pool) = &mut pool_res {
        let pool_non_empty = pool.as_ref().iter().next().is_some();
        if has_mesh_layers || pool_non_empty {
            let (style_key, view_key) = current_style_and_view_keys(style, view_state);
            let dem_epoch = crate::terrain::dem_arrival_epoch(world);
            let mesh_epoch = crate::tcs::tile_epochs::mesh_arrival_epoch(world);
            let dem_cfg = dem_source(style);
            let protected = collect_protected_tiles(world);
            sync_pool_and_upload_tiles(
                &mut world.tiles,
                pool,
                &renderer.queue,
                style,
                (style_key, view_key, mesh_epoch, dem_epoch, dem_cfg.as_ref()),
                (&protected, &mut upload_state),
            );
        }
    }

    world.resources.insert(pool_res);
    world.resources.insert(upload_state);
    Ok(())
}

fn sync_pool_and_upload_tiles<Q: Queue<B>, B: Debug>(
    tiles: &mut crate::tcs::tiles::Tiles,
    pool: &mut GenericMeshPool<Q, B>,
    queue: &Q,
    style: &Style,
    (style_key, view_key, mesh_epoch, dem_epoch, dem_cfg): (
        MeshStyleKey,
        MeshViewKey,
        u64,
        u64,
        Option<&crate::terrain::source::DemSource>,
    ),
    (protected, upload_state): (&FxHashSet<WorldTileCoords>, &mut MeshUploadState),
) {
    let style_changed = upload_state.last_style_key != Some(style_key);
    let view_changed = upload_state.last_view_key != Some(view_key);
    if style_changed {
        let layers = upload_state.style_layers(style);
        sync_pool_style_layers(pool, layers);
        update_pool_layer_metadata(pool, queue, layers, view_key);
        upload_state.last_style_key = Some(style_key);
        upload_state.last_view_key = Some(view_key);
    } else if view_changed {
        let layers = upload_state.style_layers(style);
        update_pool_layer_metadata(pool, queue, layers, view_key);
        upload_state.last_view_key = Some(view_key);
    }

    let work_key = (
        style_key.style_rev,
        mesh_epoch,
        dem_epoch,
        pool.eviction_generation(),
    );
    if upload_state.last_work_key == Some(work_key) {
        return;
    }
    let _ = upload_state.style_layers(style);
    let all_done = run_mesh_uploads(
        tiles,
        pool,
        queue,
        (style_key, view_key, dem_epoch, dem_cfg),
        (protected, upload_state),
    );
    upload_state.last_work_key = all_done.then_some(work_key);
}

fn collect_protected_tiles(world: &crate::tcs::world::World) -> FxHashSet<WorldTileCoords> {
    let mut protected = FxHashSet::default();
    if let Some(Initialized(tvp)) = world.resources.get::<Eventually<WgpuTileViewPattern>>() {
        for view_tile in tvp.iter() {
            view_tile.render_kind(TileKind::Vector, |shape| {
                protected.insert(shape.coords());
            });
        }
    }
    protected
}

fn run_mesh_uploads<Q: Queue<B>, B: Debug>(
    tiles: &mut crate::tcs::tiles::Tiles,
    pool: &mut GenericMeshPool<Q, B>,
    queue: &Q,
    (style_key, view_key, dem_epoch, dem_cfg): (
        MeshStyleKey,
        MeshViewKey,
        u64,
        Option<&crate::terrain::source::DemSource>,
    ),
    (protected, upload_state): (&FxHashSet<WorldTileCoords>, &mut MeshUploadState),
) -> bool {
    let target_stamp = (style_key.style_rev, pool.eviction_generation());
    let (work_tiles, any_ground) = collect_work_tiles(tiles, target_stamp, dem_epoch);
    if work_tiles.is_empty() {
        return true;
    }

    let tile_ground_offsets = if any_ground {
        sample_ground_offsets_for_work(tiles, dem_cfg, &work_tiles)
    } else {
        FxHashMap::default()
    };

    let mut elevated_scratch = std::mem::take(&mut upload_state.elevated_scratch);
    let ctx = TileUploadContext {
        style_layers: upload_state.cached_style_layers(),
        view_key,
        target_stamp,
        dem_epoch,
        protected,
        ground_offsets: &tile_ground_offsets,
    };
    let mut all_done = true;
    for (coords, _) in work_tiles {
        all_done &=
            process_tile_mesh_buckets(tiles, coords, pool, queue, &ctx, &mut elevated_scratch);
    }
    upload_state.elevated_scratch = elevated_scratch;
    all_done
}

fn collect_work_tiles(
    tiles: &crate::tcs::tiles::Tiles,
    target_stamp: (u64, u64),
    dem_epoch: u64,
) -> (Vec<(WorldTileCoords, bool)>, bool) {
    let coords_list: Vec<WorldTileCoords> = tiles
        .pyramid_of::<MeshLayerBucketComponent>()
        .coords_coarse_to_fine()
        .collect();
    let mut work_tiles = Vec::new();
    let mut any_ground = false;
    for coords in coords_list {
        let Some(comp) = tiles.query::<&MeshLayerBucketComponent>(coords) else {
            continue;
        };
        let has_ground = comp
            .layers
            .iter()
            .chain(comp.pending_replacements.iter())
            .any(|b| b.height_mode == MeshHeightMode::Ground);
        let needs_upload = comp.uploaded_stamp != Some(target_stamp)
            || !comp.pending_replacements.is_empty()
            || (has_ground && comp.dem_epoch != dem_epoch);
        if needs_upload {
            any_ground |= has_ground;
            work_tiles.push((coords, has_ground));
        }
    }
    (work_tiles, any_ground)
}

fn sample_bucket_ground_offsets(bucket: &AvailableMeshLayerBucket, lookup: &DemLookup) -> Vec<f32> {
    bucket
        .features
        .iter()
        .map(|span| {
            crate::mesh::elevation::sample_tile_ground_meters(
                bucket.coords,
                span.bbox_center,
                Some(lookup),
            )
        })
        .collect()
}

fn sample_ground_offsets_for_work(
    tiles: &crate::tcs::tiles::Tiles,
    dem_cfg: Option<&crate::terrain::source::DemSource>,
    work_tiles: &[(WorldTileCoords, bool)],
) -> GroundOffsetMap {
    let mut tile_ground_offsets = FxHashMap::default();
    let Some(cfg) = dem_cfg else {
        return tile_ground_offsets;
    };
    let lookup = DemLookup::build(tiles, cfg);
    for &(coords, has_ground) in work_tiles {
        if !has_ground {
            continue;
        }
        let Some(comp) = tiles.query::<&MeshLayerBucketComponent>(coords) else {
            continue;
        };
        for (idx, bucket) in comp.layers.iter().enumerate() {
            if bucket.height_mode == MeshHeightMode::Ground {
                tile_ground_offsets.insert(
                    GroundOffsetSlot::Committed(coords, idx),
                    sample_bucket_ground_offsets(bucket, &lookup),
                );
            }
        }
        for (idx, bucket) in comp.pending_replacements.iter().enumerate() {
            if bucket.height_mode == MeshHeightMode::Ground {
                tile_ground_offsets.insert(
                    GroundOffsetSlot::Pending(coords, idx),
                    sample_bucket_ground_offsets(bucket, &lookup),
                );
            }
        }
    }
    tile_ground_offsets
}

fn process_tile_mesh_buckets<Q: Queue<B>, B: Debug>(
    tiles: &mut crate::tcs::tiles::Tiles,
    coords: WorldTileCoords,
    pool: &mut GenericMeshPool<Q, B>,
    queue: &Q,
    ctx: &TileUploadContext<'_>,
    elevated_scratch: &mut Vec<MeshVertex>,
) -> bool {
    let Some(component) = tiles.query_mut::<&mut MeshLayerBucketComponent>(coords) else {
        return true;
    };
    // Run committed layers before pending replacements so `Committed` ground-offset indices stay
    // aligned with `component.layers`, skipping layers that have a staged replacement waiting.
    let mut all_ok =
        process_committed_layers(component, coords, (pool, queue), ctx, elevated_scratch);
    all_ok &= process_pending_replacements(component, coords, (pool, queue), ctx, elevated_scratch);
    if all_ok && component.pending_replacements.is_empty() {
        component.uploaded_stamp = Some(ctx.target_stamp);
        component.dem_epoch = ctx.dem_epoch;
    }
    all_ok
}

fn process_pending_replacements<Q: Queue<B>, B: Debug>(
    component: &mut MeshLayerBucketComponent,
    coords: WorldTileCoords,
    (pool, queue): (&mut GenericMeshPool<Q, B>, &Q),
    ctx: &TileUploadContext<'_>,
    elevated_scratch: &mut Vec<MeshVertex>,
) -> bool {
    if component.pending_replacements.is_empty() {
        return true;
    }
    let pending = std::mem::take(&mut component.pending_replacements);
    let mut remaining = Vec::new();
    let mut all_ok = true;
    for (pending_idx, mut bucket) in pending.into_iter().enumerate() {
        if !bucket.buffer.has_drawable_geometry() {
            pool.remove_layer(coords, &bucket.style_layer_id);
            component.commit_replacement(bucket);
            continue;
        }
        let Some(style_layer) = ctx.style_layers.get(&bucket.style_layer_id) else {
            pool.remove_layer(coords, &bucket.style_layer_id);
            component
                .layers
                .retain(|layer| layer.style_layer_id != bucket.style_layer_id);
            continue;
        };
        let offsets = ctx
            .ground_offsets
            .get(&GroundOffsetSlot::Pending(coords, pending_idx))
            .map(Vec::as_slice);
        if upload_or_replace_bucket(
            (pool, queue),
            &bucket,
            style_layer,
            ctx,
            offsets,
            true,
            elevated_scratch,
        ) {
            bucket.release_cpu_geometry_if_absolute();
            component.commit_replacement(bucket);
        } else {
            remaining.push(bucket);
            all_ok = false;
        }
    }
    component.pending_replacements = remaining;
    all_ok
}

fn process_committed_layers<Q: Queue<B>, B: Debug>(
    component: &mut MeshLayerBucketComponent,
    coords: WorldTileCoords,
    (pool, queue): (&mut GenericMeshPool<Q, B>, &Q),
    ctx: &TileUploadContext<'_>,
    elevated_scratch: &mut Vec<MeshVertex>,
) -> bool {
    let mut all_ok = true;
    let mut any_empty = false;
    let pending = &component.pending_replacements;
    for (layer_idx, bucket) in component.layers.iter_mut().enumerate() {
        if pending
            .iter()
            .any(|rep| rep.style_layer_id == bucket.style_layer_id)
        {
            continue;
        }
        if !bucket.buffer.has_drawable_geometry() {
            pool.remove_layer(coords, &bucket.style_layer_id);
            any_empty = true;
            continue;
        }
        let Some(style_layer) = ctx.style_layers.get(&bucket.style_layer_id) else {
            continue;
        };
        let offsets = ctx
            .ground_offsets
            .get(&GroundOffsetSlot::Committed(coords, layer_idx))
            .map(Vec::as_slice);
        if pool.has_layer(coords, &bucket.style_layer_id) {
            if bucket.height_mode == MeshHeightMode::Ground && component.dem_epoch != ctx.dem_epoch
            {
                crate::mesh::elevation::apply_ground_offsets_into(
                    bucket,
                    offsets,
                    elevated_scratch,
                );
                if let Some(entry) = pool.as_ref().get_layers(coords).and_then(|es| {
                    es.iter()
                        .find(|e| e.style_layer.id == bucket.style_layer_id)
                }) {
                    pool.update_vertices(queue, entry, elevated_scratch);
                }
            }
            continue;
        }
        if bucket.cpu_released {
            // Waiting for a worker refetch; leave out of `all_ok` so this tile does not trigger
            // a full tile rescan every frame until the replacement arrives.
            component.evicted_after_release = true;
            continue;
        }
        if upload_or_replace_bucket(
            (pool, queue),
            bucket,
            style_layer,
            ctx,
            offsets,
            false,
            elevated_scratch,
        ) {
            bucket.release_cpu_geometry_if_absolute();
        } else {
            all_ok = false;
        }
    }
    if any_empty {
        component
            .layers
            .retain(|bucket| bucket.buffer.has_drawable_geometry());
    }
    all_ok
}

fn upload_or_replace_bucket<Q: Queue<B>, B: Debug>(
    (pool, queue): (&mut GenericMeshPool<Q, B>, &Q),
    bucket: &AvailableMeshLayerBucket,
    style_layer: &Arc<StyleLayer>,
    ctx: &TileUploadContext<'_>,
    offsets: Option<&[f32]>,
    replace_existing: bool,
    elevated_scratch: &mut Vec<MeshVertex>,
) -> bool {
    let layer_metadata = mesh_layer_metadata(style_layer, bucket.coords.z, ctx.view_key);
    let elevated_buf;
    let geometry = if bucket.height_mode == MeshHeightMode::Ground && offsets.is_some() {
        crate::mesh::elevation::apply_ground_offsets_into(bucket, offsets, elevated_scratch);
        elevated_buf = OverAlignedVertexBuffer::from_vecs(
            elevated_scratch.clone(),
            bucket.buffer.indices.clone(),
            bucket.buffer.usable_indices,
        );
        &elevated_buf
    } else {
        &bucket.buffer
    };
    let make_upload = || LayerGeometryUpload {
        style_layer: Arc::clone(style_layer),
        geometry,
        layer_metadata,
        feature_metadata: &bucket.vertex_colors,
    };
    let result = if replace_existing {
        let first = pool.replace_layer_geometry_unless(queue, bucket.coords, make_upload(), |c| {
            ctx.protected.contains(&c)
        });
        match first {
            Err(AllocationError::Capacity { .. })
                if pool.has_layer(bucket.coords, &bucket.style_layer_id) =>
            {
                pool.remove_layer(bucket.coords, &bucket.style_layer_id);
                pool.allocate_layer_geometry_unless(queue, bucket.coords, make_upload(), |c| {
                    ctx.protected.contains(&c)
                })
            }
            other => other,
        }
    } else {
        pool.allocate_layer_geometry_unless(queue, bucket.coords, make_upload(), |c| {
            ctx.protected.contains(&c)
        })
    };
    if let Err(err) = result {
        tracing::debug!(
            coords = %bucket.coords,
            layer = %bucket.style_layer_id,
            ?err,
            "mesh GPU upload deferred"
        );
        return false;
    }
    true
}
