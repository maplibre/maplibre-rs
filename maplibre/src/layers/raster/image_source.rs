//! Resamples an `image` source into the tiles that cover it.
//!
//! Resampling the picture into raster tiles lets terrain, globe and masks treat it like any other
//! raster source. The `warp` submodule warps the picture onto its corners as GL JS's default
//! `auto` warp does; the `perspective` and `flat` warps a GL JS map can be set to are not offered.

use image::RgbaImage;

use crate::coords::WorldTileCoords;

mod pyramid;
mod warp;

use pyramid::ImagePyramid;

/// Pixels per side of a resampled tile.
pub const IMAGE_TILE_SIZE: u32 = 512;

fn mercator([longitude, latitude]: [f64; 2]) -> [f64; 2] {
    let x = (longitude + 180.0) / 360.0;
    let y = 0.5
        - (std::f64::consts::FRAC_PI_4 + latitude.to_radians() / 2.0)
            .tan()
            .ln()
            / std::f64::consts::TAU;
    [x, y]
}

/// Draws one triangle of the warped picture into the tile: each pixel whose centre it covers
/// takes the picture at the texture coordinates interpolated across it and divided by the
/// interpolated weight, as GPU interpolation of GL JS's `v_pos0` gives them. A pixel an earlier
/// triangle or world copy already drew keeps its colour.
fn fill(
    tile: &mut RgbaImage,
    drawn: &mut [bool],
    pyramid: &ImagePyramid,
    [(a, ta), (b, tb), (c, tc)]: [([f64; 2], [f64; 3]); 3],
) {
    let determinant = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if determinant == 0.0 || !determinant.is_finite() {
        return;
    }
    let dl1_dx = (c[1] - a[1]) / determinant;
    let dl1_dy = -(c[0] - a[0]) / determinant;
    let dl2_dx = -(b[1] - a[1]) / determinant;
    let dl2_dy = (b[0] - a[0]) / determinant;
    let dl0_dx = -dl1_dx - dl2_dx;
    let dl0_dy = -dl1_dy - dl2_dy;
    let dt_dx = [
        dl0_dx * ta[0] + dl1_dx * tb[0] + dl2_dx * tc[0],
        dl0_dx * ta[1] + dl1_dx * tb[1] + dl2_dx * tc[1],
        dl0_dx * ta[2] + dl1_dx * tb[2] + dl2_dx * tc[2],
    ];
    let dt_dy = [
        dl0_dy * ta[0] + dl1_dy * tb[0] + dl2_dy * tc[0],
        dl0_dy * ta[1] + dl1_dy * tb[1] + dl2_dy * tc[1],
        dl0_dy * ta[2] + dl1_dy * tb[2] + dl2_dy * tc[2],
    ];
    let size = f64::from(IMAGE_TILE_SIZE);
    let lo = |values: [f64; 3]| values.into_iter().fold(f64::MAX, f64::min).floor().max(0.0);
    let hi = |values: [f64; 3]| values.into_iter().fold(f64::MIN, f64::max).ceil().min(size);
    let (x0, x1) = (lo([a[0], b[0], c[0]]), hi([a[0], b[0], c[0]]));
    let (y0, y1) = (lo([a[1], b[1], c[1]]), hi([a[1], b[1], c[1]]));
    for py in y0 as u32..y1 as u32 {
        for px in x0 as u32..x1 as u32 {
            let index = (py * IMAGE_TILE_SIZE + px) as usize;
            if drawn.get(index).copied().unwrap_or(true) {
                continue;
            }
            let (x, y) = (f64::from(px) + 0.5, f64::from(py) + 0.5);
            let l1 = ((x - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (y - a[1])) / determinant;
            let l2 = ((b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1])) / determinant;
            let l0 = 1.0 - l1 - l2;
            if l0 < 0.0 || l1 < 0.0 || l2 < 0.0 {
                continue;
            }
            let [ta0, ta1, ta2] = ta;
            let [tb0, tb1, tb2] = tb;
            let [tc0, tc1, tc2] = tc;
            let t0 = l0 * ta0 + l1 * tb0 + l2 * tc0;
            let t1 = l0 * ta1 + l1 * tb1 + l2 * tc1;
            let w = l0 * ta2 + l1 * tb2 + l2 * tc2;
            let w_sq = w * w;
            let (u, v) = (t0 / w, t1 / w);
            let du_dx = (dt_dx[0] * w - t0 * dt_dx[2]) / w_sq;
            let dv_dx = (dt_dx[1] * w - t1 * dt_dx[2]) / w_sq;
            let du_dy = (dt_dy[0] * w - t0 * dt_dy[2]) / w_sq;
            let dv_dy = (dt_dy[1] * w - t1 * dt_dy[2]) / w_sq;
            let [r, g, blue, alpha] = pyramid.sample_filtered(u, v, du_dx, dv_dx, du_dy, dv_dy);
            if alpha > 0.0 {
                tile.put_pixel(
                    px,
                    py,
                    image::Rgba(
                        [r / alpha, g / alpha, blue / alpha, alpha]
                            .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8),
                    ),
                );
                if let Some(slot) = drawn.get_mut(index) {
                    *slot = true;
                }
            }
        }
    }
}

/// Copies of the world an image can wrap onto before the rest are ignored.
const MAX_WORLD_SHIFTS: usize = 4;

/// The part of the image inside `tile`, or `None` when the image does not touch it.
pub fn render_tile(
    image: &RgbaImage,
    coordinates: [[f64; 2]; 4],
    tile: WorldTileCoords,
) -> Option<RgbaImage> {
    let pyramid = ImagePyramid::from_image(image);
    render_tile_pyramid(&pyramid, coordinates, tile)
}

fn render_tile_pyramid(
    pyramid: &ImagePyramid,
    coordinates: [[f64; 2]; 4],
    tile: WorldTileCoords,
) -> Option<RgbaImage> {
    let tile_count = 2_f64.powi(i32::from(u8::from(tile.z)));
    let corners = coordinates.map(mercator);
    let (west, east) = corners.iter().fold((f64::MAX, f64::MIN), |(lo, hi), c| {
        (lo.min(c[0]), hi.max(c[0]))
    });
    let (north, south) = corners.iter().fold((f64::MAX, f64::MIN), |(lo, hi), c| {
        (lo.min(c[1]), hi.max(c[1]))
    });
    let (left, top) = (
        f64::from(tile.x) / tile_count,
        f64::from(tile.y) / tile_count,
    );
    let size = 1.0 / tile_count;
    // The image may reach past the antimeridian, so the tile also shows it shifted by whole worlds.
    let shifts: Vec<f64> = ((west - left - size).floor() as i64..=(east - left).ceil() as i64)
        .map(|shift| shift as f64)
        .filter(|shift| {
            let (lo, hi) = (left + shift, left + shift + size);
            !(east < lo || west > hi)
        })
        .take(MAX_WORLD_SHIFTS)
        .collect();
    if shifts.is_empty() || south < top || north > top + size {
        return None;
    }
    let mut tile_image = RgbaImage::new(IMAGE_TILE_SIZE, IMAGE_TILE_SIZE);
    let mut drawn = vec![false; (IMAGE_TILE_SIZE * IMAGE_TILE_SIZE) as usize];
    let triangles = warp::triangles(corners);
    // Mercator units to tile pixels, for the copy of the world `shift` whole worlds east.
    let pixels = f64::from(IMAGE_TILE_SIZE) / size;
    for shift in &shifts {
        let to_tile = |[x, y]: [f64; 2]| [(x - left - shift) * pixels, (y - top) * pixels];
        for triangle in &triangles {
            let corners = triangle.map(|(position, texture)| (to_tile(position), texture));
            fill(&mut tile_image, &mut drawn, pyramid, corners);
        }
    }
    Some(tile_image)
}

/// Why an image source's picture cannot be drawn.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, thiserror::Error)]
pub enum PictureError {
    /// The bytes are not a picture the decoder reads.
    #[error("the picture cannot be decoded")]
    Decode(#[source] image::ImageError),
    /// The picture's embedded colour profile cannot be converted to sRGB.
    #[error("the picture's colour profile cannot be converted to sRGB")]
    Profile(#[source] moxcms::CmsError),
}

/// Decodes an image source's picture into sRGB, converting it from the colour profile it embeds,
/// as GL JS shows it once the browser has decoded it.
#[cfg(not(target_arch = "wasm32"))]
pub fn decode(bytes: &[u8]) -> Result<RgbaImage, PictureError> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| PictureError::Decode(image::ImageError::IoError(error)))?
        .into_decoder()
        .map_err(PictureError::Decode)?;
    let profile = decoder.icc_profile().map_err(PictureError::Decode)?;
    let picture = image::DynamicImage::from_decoder(decoder)
        .map_err(PictureError::Decode)?
        .to_rgba8();
    // A profile the converter does not understand leaves the stored values as they are.
    let Some(Ok(source)) = profile.map(|bytes| moxcms::ColorProfile::new_from_slice(&bytes)) else {
        return Ok(picture);
    };
    let transform = source
        .create_transform_8bit(
            moxcms::Layout::Rgba,
            &moxcms::ColorProfile::new_srgb(),
            moxcms::Layout::Rgba,
            moxcms::TransformOptions::default(),
        )
        .map_err(PictureError::Profile)?;
    let (width, height) = picture.dimensions();
    let mut converted = vec![0_u8; picture.as_raw().len()];
    transform
        .transform(picture.as_raw(), &mut converted)
        .map_err(PictureError::Profile)?;
    Ok(RgbaImage::from_raw(width, height, converted).unwrap_or(picture))
}

/// Makes an image source's tiles again after its picture or corners changed. Tiles outside the
/// new corners drop their previous layer and GPU texture immediately; tiles reached by the new
/// corners drop stale `Empty`/`Missing` placeholders while keeping any `Available` picture
/// visible until the refreshed tile arrives, and refresh only `name`.
pub(crate) fn reload(
    world: &mut crate::tcs::world::World,
    style: &crate::style::Style,
    name: &str,
) {
    use crate::{
        io::tile_retry::{self, RequestKind},
        raster::{RasterLayerData, RasterLayersDataComponent, RasterSourceId},
        render::eventually::Eventually,
        style::source::Source,
    };
    let (coordinates, is_remote_image) = match style.sources.get(name) {
        Some(Source::Image(image)) => (image.coordinates, true),
        Some(Source::Video(video)) => (video.coordinates, false),
        Some(Source::Canvas(canvas)) => (canvas.coordinates, false),
        _ => return,
    };
    let source = RasterSourceId::from(name);
    let coords: Vec<WorldTileCoords> = world.tiles.coords().collect();
    let mut affected = Vec::new();
    for coords in coords {
        let reached = render_tile_bounds_reach(coordinates, coords);
        if reached {
            affected.push(coords);
        }
        if let Some(component) = world
            .tiles
            .query_mut::<&mut RasterLayersDataComponent>(coords)
        {
            if reached {
                component.layers.retain(|layer| {
                    layer.source() != &source || matches!(layer, RasterLayerData::Available(_))
                });
            } else {
                component.layers.retain(|layer| layer.source() != &source);
            }
        }
        if !reached
            && let Some(Eventually::Initialized(raster)) = world
                .resources
                .get_mut::<Eventually<crate::raster::resource::RasterResources>>()
        {
            raster.remove_source_texture(&source, coords);
        }
    }
    if is_remote_image && !affected.is_empty() {
        let name_owned = name.to_owned();
        tile_retry::refresh_tiles_for_sources(
            world,
            RequestKind::Raster,
            &affected,
            std::slice::from_ref(&name_owned),
        );
    }
    crate::io::frame_signals::mark_dirty(world);
}

/// Whether the picture stretched over `coordinates` can reach the tile: its corners' bounding box
/// overlaps the tile.
fn render_tile_bounds_reach(coordinates: [[f64; 2]; 4], tile: WorldTileCoords) -> bool {
    let tile_count = 2_f64.powi(i32::from(u8::from(tile.z)));
    let corners = coordinates.map(mercator);
    let ((west, east), (north, south)) = corners.iter().fold(
        ((f64::MAX, f64::MIN), (f64::MAX, f64::MIN)),
        |((w, e), (n, s)), &[x, y]| ((w.min(x), e.max(x)), (n.min(y), s.max(y))),
    );
    let (left, top) = (
        f64::from(tile.x) / tile_count,
        f64::from(tile.y) / tile_count,
    );
    let size = 1.0 / tile_count;
    // A picture past the antimeridian shows in copies of the world, which this does not follow.
    let wraps = west < 0.0 || east > 1.0;
    wraps || !(east < left || west > left + size || south < top || north > top + size)
}

/// The tile `coords` of an image source, resampled from its picture, which is fetched and
/// decoded once through the client's shared asset cache. `Ok(None)` when the picture does not
/// reach the tile.
pub(crate) async fn load_tile<HC: crate::io::source_client::HttpClient>(
    client: &crate::io::source_client::SourceClient<HC>,
    source: &crate::style::source::ImageSource,
    coords: WorldTileCoords,
) -> Result<Option<RgbaImage>, crate::io::source_client::AssetFailure> {
    use crate::io::{cpu_work::run_cpu_bound, source_client::AssetFailure};
    let url = source.url.as_str();
    let pyramid = client
        .assets()
        .load(
            format!("image-source:{url}#{}", source.generation),
            || async {
                let bytes = client.fetch_asset(url, "image source").await?;
                #[cfg(not(target_arch = "wasm32"))]
                let pyramid =
                    run_cpu_bound(move || decode(&bytes).map(|img| ImagePyramid::from_image(&img)))
                        .await
                        .map_err(|error| {
                            AssetFailure::Terminal(format!("decoding {url}: {error}"))
                        })?
                        .map_err(|error| {
                            tracing::warn!(%url, %error, "invalid image source picture");
                            AssetFailure::Terminal(format!("invalid image {url}: {error}"))
                        })?;
                #[cfg(target_arch = "wasm32")]
                let pyramid = {
                    let picture =
                        crate::platform::decode_rgba_bytes(&bytes)
                            .await
                            .map_err(|error| {
                                tracing::warn!(%url, %error, "invalid image source picture");
                                AssetFailure::Terminal(format!("invalid image {url}: {error}"))
                            })?;
                    ImagePyramid::from_image(&picture)
                };
                let bytes = pyramid.byte_size();
                Ok((pyramid, bytes))
            },
        )
        .await?;
    let coordinates = source.coordinates;
    run_cpu_bound(move || render_tile_pyramid(&pyramid, coordinates, coords))
        .await
        .map_err(|error| AssetFailure::Terminal(format!("resampling {url}: {error}")))
}

#[cfg(test)]
mod tests;
