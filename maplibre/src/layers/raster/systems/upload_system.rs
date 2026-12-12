//! Uploads raster imagery and shared `raster-dem` elevation textures to the GPU.

use crate::{
    context::MapContext,
    coords::WorldTileCoords,
    raster::{
        resource::RasterResources, AvailableRasterLayerData, RasterLayerData,
        RasterLayersDataComponent,
    },
    render::{
        eventually::{Eventually, Eventually::Initialized},
        memory_budget::{FrameUploads, UploadKind},
        Renderer,
    },
    schedule::system::{SystemError, SystemResult},
    tcs::tiles::Tiles,
    terrain::{DemLayersComponent, GpuDemPool},
};

#[derive(Default)]
struct RasterUploadCache {
    last_key: Option<(u64, u64, u64, u64, usize)>,
    last_deferred: bool,
}

pub fn upload_system(
    MapContext {
        style,
        view_state,
        world,
        renderer: Renderer { device, queue, .. },
        ..
    }: &mut MapContext,
) -> SystemResult {
    let Some(Initialized(raster_resources)) = world.resources.get::<Eventually<RasterResources>>()
    else {
        return Ok(());
    };
    let pre_raster_gen = raster_resources.mutation_generation();
    if crate::render::eye_covering::EyeInFrame::reuses_content(world) {
        return Ok(());
    }
    let has_media_sources = style.cached_has_media_sources();
    let has_raster_or_media = style
        .cached_has_any_raster_type(&crate::io::tile_sources::RASTER_LAYER_TYPES)
        || has_media_sources;
    if !has_raster_or_media
        && world
            .tiles
            .pyramid_of::<RasterLayersDataComponent>()
            .is_empty()
        && world.tiles.pyramid_of::<DemLayersComponent>().is_empty()
    {
        return Ok(());
    }
    let has_active_media = has_media_sources
        && style.sources.values().any(|s| {
            matches!(
                s,
                crate::style::source::Source::Video(v) if v.frame.is_some()
            ) || matches!(
                s,
                crate::style::source::Source::Canvas(c) if c.frame.is_some()
            )
        });
    let pre_key = (
        crate::raster::raster_arrival_epoch(world),
        crate::terrain::dem_arrival_epoch(world),
        pre_raster_gen,
        style.revision(),
        world.tiles.len(),
    );
    if !has_active_media
        && world
            .resources
            .get::<RasterUploadCache>()
            .is_some_and(|c| !c.last_deferred && c.last_key == Some(pre_key))
    {
        return Ok(());
    }
    if has_active_media {
        crate::raster::media_source::sync_media_sources(style, view_state, world);
    }
    world.resources.get_or_init_mut::<FrameUploads>();
    world.resources.get_or_init_mut::<GpuDemPool>();
    let Some((Initialized(raster_resources), budget, gpu_dem_pool)) = world.resources.query_mut::<(
        &mut Eventually<RasterResources>,
        &mut FrameUploads,
        &mut GpuDemPool,
    )>() else {
        return Err(SystemError::Dependencies);
    };

    // Every loaded tile gets its texture, as GL JS uploads a raster tile when it arrives, as
    // far as the frame's image floor reaches; coarser tiles go first so an ancestor stand-in is
    // ready before a burst of finer children exhausts the frame budget.
    let source_tiles: Vec<WorldTileCoords> = world
        .tiles
        .pyramid_of::<RasterLayersDataComponent>()
        .coords_coarse_to_fine()
        .collect();
    let mut deferred = upload_raster_layer(
        raster_resources,
        (device, queue),
        &mut world.tiles,
        source_tiles,
        budget,
    );
    if !deferred {
        let dem_tiles = world
            .tiles
            .pyramid_of::<DemLayersComponent>()
            .coords_coarse_to_fine();
        deferred |= upload_dem_layers(
            style,
            raster_resources,
            gpu_dem_pool,
            (device, queue),
            &world.tiles,
            dem_tiles,
            budget,
        );
    }
    let post_raster_gen = raster_resources.mutation_generation();
    let post_key = (
        crate::raster::raster_arrival_epoch(world),
        crate::terrain::dem_arrival_epoch(world),
        post_raster_gen,
        style.revision(),
        world.tiles.len(),
    );
    world.resources.insert(RasterUploadCache {
        last_key: Some(post_key),
        last_deferred: deferred,
    });
    if deferred {
        crate::render::frame_signals::keep_animating(world);
    }

    Ok(())
}

/// Maximum imagery textures uploaded in a single moving frame on native hosts so a burst of
/// arrivals spreads smoothly across consecutive 120 Hz frames (4 tiles/frame = 480 tiles/s,
/// keeping 5-level mipmap render passes <= 16 per frame; tests keep 16 so synthetic jump suites
/// fill a viewport immediately).
#[cfg(all(not(target_arch = "wasm32"), test))]
const MOVING_NATIVE_RASTER_UPLOADS_PER_FRAME: usize = 16;
#[cfg(all(not(target_arch = "wasm32"), not(test)))]
const MOVING_NATIVE_RASTER_UPLOADS_PER_FRAME: usize = 4;
/// Maximum raw imagery pixel bytes uploaded in a single moving frame on native hosts (`1024x1024`
/// 4.19 MB sectional sheets strictly pace at 1/frame while moving since a 2nd sheet hits 8.39 MB;
/// small `256x256` 262 KB test/drape tiles can fill a viewport jump without single-frame holes).
#[cfg(not(target_arch = "wasm32"))]
const MOVING_NATIVE_RASTER_BYTES_PER_FRAME: usize = 4_200_000;
/// Maximum CPU time spent creating imagery textures and encoding mipmaps while moving on native.
#[cfg(not(target_arch = "wasm32"))]
const MOVING_NATIVE_RASTER_BUDGET: std::time::Duration = std::time::Duration::from_micros(700);
/// Maximum imagery textures uploaded in a single stationary frame on native hosts so cold-boot
/// and post-pan backfill never dump tens of megabytes in one frame.
#[cfg(not(target_arch = "wasm32"))]
const STATIONARY_NATIVE_RASTER_UPLOADS_PER_FRAME: usize = 8;
/// Maximum raw imagery pixel bytes uploaded in a single stationary frame on native hosts.
#[cfg(not(target_arch = "wasm32"))]
const STATIONARY_NATIVE_RASTER_BYTES_PER_FRAME: usize = 4_500_000;
/// Maximum CPU time spent uploading imagery textures in a stationary native frame.
#[cfg(not(target_arch = "wasm32"))]
const STATIONARY_NATIVE_RASTER_BUDGET: std::time::Duration =
    std::time::Duration::from_micros(2_000);
/// Maximum new DEM textures uploaded to the GPU pool in a single moving frame on native hosts.
#[cfg(not(target_arch = "wasm32"))]
const MOVING_NATIVE_DEM_UPLOADS_PER_FRAME: usize = 1;
/// Maximum CPU time spent encoding DEM GPU pool uploads while moving on native hosts.
#[cfg(not(target_arch = "wasm32"))]
const MOVING_NATIVE_DEM_BUDGET: std::time::Duration = std::time::Duration::from_micros(800);
/// Maximum new DEM textures uploaded to the GPU pool in a stationary native frame.
#[cfg(not(target_arch = "wasm32"))]
const STATIONARY_NATIVE_DEM_UPLOADS_PER_FRAME: usize = 2;
/// Maximum CPU time spent encoding DEM GPU pool uploads in a stationary native frame.
#[cfg(not(target_arch = "wasm32"))]
const STATIONARY_NATIVE_DEM_BUDGET: std::time::Duration = std::time::Duration::from_micros(1_500);

#[cfg(not(target_arch = "wasm32"))]
type PacingStart = std::time::Instant;

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
struct PacingStart;

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn pacing_start() -> PacingStart {
    std::time::Instant::now()
}

#[cfg(target_arch = "wasm32")]
#[inline]
const fn pacing_start() -> PacingStart {
    PacingStart
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn native_pacing_reached(
    (moving, paced): (bool, bool),
    count: usize,
    max_count: usize,
    next_total_bytes: usize,
    max_bytes: usize,
    started: PacingStart,
    max_elapsed: std::time::Duration,
) -> bool {
    if !paced || (cfg!(test) && !moving) {
        return false;
    }
    count >= 1
        && (count >= max_count
            || next_total_bytes > max_bytes
            || (!cfg!(test) && started.elapsed() >= max_elapsed))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn native_raster_pacing_reached(
    (moving, paced): (bool, bool),
    count: usize,
    next_total_bytes: usize,
    started: PacingStart,
) -> bool {
    let (max_count, max_bytes, max_elapsed) = if moving {
        (
            MOVING_NATIVE_RASTER_UPLOADS_PER_FRAME,
            MOVING_NATIVE_RASTER_BYTES_PER_FRAME,
            MOVING_NATIVE_RASTER_BUDGET,
        )
    } else {
        (
            STATIONARY_NATIVE_RASTER_UPLOADS_PER_FRAME,
            STATIONARY_NATIVE_RASTER_BYTES_PER_FRAME,
            STATIONARY_NATIVE_RASTER_BUDGET,
        )
    };
    native_pacing_reached(
        (moving, paced),
        count,
        max_count,
        next_total_bytes,
        max_bytes,
        started,
        max_elapsed,
    )
}

#[cfg(target_arch = "wasm32")]
#[inline]
const fn native_raster_pacing_reached(
    _pacing: (bool, bool),
    _count: usize,
    _next_total_bytes: usize,
    _started: PacingStart,
) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn native_dem_pacing_reached(
    (moving, paced): (bool, bool),
    count: usize,
    started: PacingStart,
) -> bool {
    let (max_count, max_elapsed) = if moving {
        (
            MOVING_NATIVE_DEM_UPLOADS_PER_FRAME,
            MOVING_NATIVE_DEM_BUDGET,
        )
    } else {
        (
            STATIONARY_NATIVE_DEM_UPLOADS_PER_FRAME,
            STATIONARY_NATIVE_DEM_BUDGET,
        )
    };
    native_pacing_reached(
        (moving, paced),
        count,
        max_count,
        0,
        usize::MAX,
        started,
        max_elapsed,
    )
}

#[cfg(target_arch = "wasm32")]
#[inline]
const fn native_dem_pacing_reached(
    _pacing: (bool, bool),
    _count: usize,
    _started: PacingStart,
) -> bool {
    false
}

/// Uploads the imagery textures of loaded tiles that the frame's budget admits, immediately
/// releasing uploaded CPU `RgbaImage` pixel buffers; returns `true` when some wait for a later frame.
#[tracing::instrument(skip_all)]
fn upload_raster_layer(
    raster_resources: &mut RasterResources,
    (device, queue): (&wgpu::Device, &crate::render::upload_queue::UploadQueue),
    tiles: &mut Tiles,
    source_tiles: impl IntoIterator<Item = WorldTileCoords>,
    budget: &mut FrameUploads,
) -> bool {
    let mut mipmapped = Vec::new();
    let mut deferred = false;
    let pacing = (budget.is_moving(), budget.is_paced());
    let started = pacing_start();
    let mut uploaded_count = 0_usize;
    let mut uploaded_bytes = 0_usize;
    'tiles: for coords in source_tiles {
        let Some(layers) = tiles.query_mut::<&mut RasterLayersDataComponent>(coords) else {
            continue;
        };
        for data in &mut layers.layers {
            if let RasterLayerData::Available(data) = data {
                if data.image.is_empty() {
                    continue;
                }
                // A result that lands after its source left the style is never drawn.
                if !raster_resources.draws(&data.source) {
                    continue;
                }
                if raster_resources
                    .get_bound_texture(&data.source, &coords)
                    .is_some()
                {
                    data.image = image::RgbaImage::new(0, 0);
                    continue;
                }
                let tile_bytes = data.image.as_raw().len();
                let next_total_bytes = uploaded_bytes.saturating_add(tile_bytes);
                if native_raster_pacing_reached(pacing, uploaded_count, next_total_bytes, started)
                    || !budget.take(UploadKind::Image, tile_bytes)
                {
                    deferred = true;
                    break 'tiles;
                }
                mipmapped.push(upload_imagery(
                    raster_resources,
                    device,
                    queue,
                    coords,
                    data,
                ));
                uploaded_count = uploaded_count.wrapping_add(1);
                uploaded_bytes = next_total_bytes;
                data.image = image::RgbaImage::new(0, 0);
            }
        }
    }
    // One submission fills every new texture's mip chain.
    raster_resources.generate_mipmaps(device, queue, &mipmapped);
    deferred
}

/// Uploads or reuses shared `(dim + 4) x (dim + 4)` DEM textures in [`GpuDemPool`] for every
/// `hillshade` and `color-relief` source drawn by the style.
#[tracing::instrument(skip_all)]
fn upload_dem_layers(
    style: &crate::style::Style,
    raster_resources: &mut RasterResources,
    gpu_dem_pool: &mut GpuDemPool,
    (device, queue): (&wgpu::Device, &crate::render::upload_queue::UploadQueue),
    tiles: &Tiles,
    dem_tiles: impl IntoIterator<Item = WorldTileCoords>,
    budget: &mut FrameUploads,
) -> bool {
    let mut deferred = false;
    let pacing = (budget.is_moving(), budget.is_paced());
    let started = pacing_start();
    let mut uploaded_count = 0_usize;
    'tiles: for coords in dem_tiles {
        let Some(layers) = tiles.query::<&DemLayersComponent>(coords) else {
            continue;
        };
        for (source, dem) in layers.iter() {
            if !raster_resources.draws(source)
                || raster_resources.dem_is_current(source, coords, dem)
            {
                continue;
            }
            let pool_source = crate::terrain::dem_store::canonical_dem_source(style, source);
            let needs_gpu_write = gpu_dem_pool.needs_upload(&pool_source, coords, dem);
            let dem_bytes = dem.pixels().len();
            if needs_gpu_write
                && (budget.heavy_moving_image_uploaded()
                    || native_dem_pacing_reached(pacing, uploaded_count, started)
                    || !budget.take(UploadKind::Image, dem_bytes))
            {
                deferred = true;
                break 'tiles;
            }
            let entry = if needs_gpu_write {
                uploaded_count = uploaded_count.wrapping_add(1);
                gpu_dem_pool.upload(device, queue, &pool_source, coords, dem)
            } else if let Some(existing) = gpu_dem_pool.get(&pool_source, coords) {
                existing
            } else {
                uploaded_count = uploaded_count.wrapping_add(1);
                gpu_dem_pool.upload(device, queue, &pool_source, coords, dem)
            };
            raster_resources.bind_dem_texture(
                device,
                source,
                coords,
                &entry.texture,
                dem.revision_key(),
            );
        }
    }
    deferred
}

/// Uploads an imagery tile stored at `coords` and returns its `wgpu::Texture` handle for mipmap
/// generation.
fn upload_imagery(
    raster_resources: &mut RasterResources,
    device: &wgpu::Device,
    queue: &crate::render::upload_queue::UploadQueue,
    coords: WorldTileCoords,
    data: &AvailableRasterLayerData,
) -> wgpu::Texture {
    let (width, height) = data.image.dimensions();

    // Raster style colors are sampled in the encoded color space, matching WebGL's default
    // RGBA upload path. An sRGB texture view would decode the texels to linear values before
    // writing them to the non-sRGB render target, making imagery too dark.
    let texture = raster_resources.create_imagery_texture(device, width, height);

    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            aspect: wgpu::TextureAspect::All,
            texture: texture.as_ref(),
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
        },
        &data.image,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * width),
            rows_per_image: Some(height),
        },
        texture.extent(),
    );

    let mips = texture.as_ref().clone();
    raster_resources.bind_texture(device, &data.source, &coords, texture);
    mips
}

#[cfg(test)]
mod tests;
