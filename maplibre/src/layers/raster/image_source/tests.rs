use image::{Rgba, RgbaImage};

use super::*;

fn checker() -> RgbaImage {
    let mut image = RgbaImage::new(2, 2);
    image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    image.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
    image.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
    image.put_pixel(1, 1, Rgba([255, 255, 255, 255]));
    image
}

/// Corners of the whole world at the equator's latitude limits, so it fills the zoom 0 tile.
const WORLD: [[f64; 2]; 4] = [
    [-180.0, 85.0511287798],
    [180.0, 85.0511287798],
    [180.0, -85.0511287798],
    [-180.0, -85.0511287798],
];

#[test]
fn corners_keep_their_place() {
    let tile = render_tile(&checker(), WORLD, WorldTileCoords::from((0, 0, 0u8.into())))
        .expect("the world covers tile zero");
    assert_eq!(tile.get_pixel(2, 2).0, [255, 0, 0, 255], "top left");
    assert_eq!(tile.get_pixel(509, 2).0, [0, 255, 0, 255], "top right");
    assert_eq!(tile.get_pixel(2, 509).0, [0, 0, 255, 255], "bottom left");
    assert_eq!(
        tile.get_pixel(509, 509).0,
        [255, 255, 255, 255],
        "bottom right"
    );
}

#[test]
fn a_tile_beside_the_image_is_skipped() {
    let small = [[-10.0, 10.0], [-5.0, 10.0], [-5.0, 5.0], [-10.0, 5.0]];
    assert!(render_tile(&checker(), small, WorldTileCoords::from((3, 0, 3u8.into()))).is_none());
}

#[test]
fn pixels_outside_the_quad_stay_transparent() {
    let small = [[-10.0, 10.0], [-5.0, 10.0], [-5.0, 5.0], [-10.0, 5.0]];
    let tile = render_tile(&checker(), small, WorldTileCoords::from((0, 0, 0u8.into())))
        .expect("the quad lies in tile zero");
    assert_eq!(tile.get_pixel(0, 0).0[3], 0);
}

#[test]
fn the_part_of_an_image_past_the_antimeridian_wraps_to_the_other_side() {
    let wrapped = [
        [-270.0, 85.0511287798],
        [90.0, 85.0511287798],
        [90.0, -85.0511287798],
        [-270.0, -85.0511287798],
    ];
    let tile = render_tile(
        &checker(),
        wrapped,
        WorldTileCoords::from((0, 0, 0u8.into())),
    )
    .expect("the image covers tile zero");
    // Longitudes 90 to 180 show the image's first quarter, its red left edge.
    assert_eq!(tile.get_pixel(500, 2).0, [255, 0, 0, 255]);
    assert_eq!(tile.get_pixel(255, 2).0, [0, 255, 0, 255]);
}

/// Serves one small PNG for every URL and counts the requests.
#[derive(Clone, Default)]
struct Pictures(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

#[cfg_attr(not(feature = "thread-safe-futures"), async_trait::async_trait(?Send))]
#[cfg_attr(feature = "thread-safe-futures", async_trait::async_trait)]
impl crate::io::source_client::HttpClient for Pictures {
    async fn fetch(
        &self,
        url: &str,
    ) -> Result<Vec<u8>, crate::io::source_client::SourceFetchError> {
        use image::ImageEncoder;
        self.0.lock().unwrap().push(url.to_owned());
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        Ok(bytes)
    }
}

#[tokio::test]
async fn the_picture_is_fetched_once_per_version_even_from_the_same_url() {
    use crate::{
        io::source_client::{HttpSourceClient, SourceClient},
        style::source::{fresh_generation, ImageSource},
    };
    let http = Pictures::default();
    let client = SourceClient::new(HttpSourceClient::new(http.clone()));
    let mut source = ImageSource {
        url: "https://images.invalid/a.png".to_owned(),
        coordinates: WORLD,
        generation: fresh_generation(),
    };
    let tile = WorldTileCoords::default();
    for _ in 0..2 {
        assert!(load_tile(&client, &source, tile).await.unwrap().is_some());
    }
    assert_eq!(
        http.0.lock().unwrap().len(),
        1,
        "one version is fetched once"
    );

    source.generation = fresh_generation();
    load_tile(&client, &source, tile).await.unwrap();
    assert_eq!(
        http.0.lock().unwrap().len(),
        2,
        "a new version is fetched again from the same URL"
    );
}

/// A 1×1 PNG of `rgba`, with `profile` embedded when given.
fn png(rgba: [u8; 4], profile: Option<moxcms::ColorProfile>) -> Vec<u8> {
    use image::ImageEncoder;
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    if let Some(profile) = profile {
        encoder.set_icc_profile(profile.encode().unwrap()).unwrap();
    }
    encoder
        .write_image(&rgba, 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    bytes
}

#[test]
fn a_picture_in_another_colour_space_is_converted_to_srgb() {
    let orange = [200, 100, 50, 255];
    assert_eq!(
        decode(&png(orange, None)).unwrap().get_pixel(0, 0).0,
        orange,
        "a picture with no profile keeps its values"
    );
    // Display P3 is wider than sRGB, so its orange takes more red and less blue in sRGB.
    let [r, g, b, a] = decode(&png(orange, Some(moxcms::ColorProfile::new_display_p3())))
        .unwrap()
        .get_pixel(0, 0)
        .0;
    assert!(
        r >= 210 && g < 100 && b <= 40 && a == 255,
        "{:?}",
        [r, g, b, a]
    );
}

#[test]
fn reload_clears_stale_image_layers_and_scopes_refresh_to_image_source() {
    use crate::{
        io::tile_retry::{self, RequestDisposition, RequestKind, TileRequestOutcome},
        raster::{
            EmptyRasterLayerData, RasterLayerData, RasterLayersDataComponent, RasterSourceId,
        },
        style::Style,
        tcs::world::World,
    };

    let plate_a = [
        [-74.20, 40.72],
        [-74.14, 40.72],
        [-74.14, 40.67],
        [-74.20, 40.67],
    ];
    let plate_b = [
        [-73.83, 40.67],
        [-73.73, 40.67],
        [-73.73, 40.61],
        [-73.83, 40.61],
    ];
    let mut style: Style = serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {
            "procedure_plate": {
                "type": "image",
                "url": "file:///plate_a.png",
                "coordinates": plate_a
            }
        },
        "layers": []
    }))
    .expect("style");

    let ewr_tile = WorldTileCoords::from((1204, 1540, 12u8.into()));
    let jfk_tile = WorldTileCoords::from((1209, 1541, 12u8.into()));
    let plate_id = RasterSourceId::from("procedure_plate");
    let sat_id = RasterSourceId::from("satellite");

    let mut world = World::default();
    for (attempt, coords) in [(1_u64, ewr_tile), (2_u64, jfk_tile)] {
        tile_retry::started(&mut world, coords, RequestKind::Raster, attempt, None);
        tile_retry::completed(
            &mut world,
            TileRequestOutcome {
                coords,
                kind: RequestKind::Raster,
                attempt: Some(attempt),
                disposition: RequestDisposition::Complete,
            },
        );
        world
            .tiles
            .spawn_mut(coords)
            .expect("spawn")
            .insert(RasterLayersDataComponent {
                layers: vec![
                    RasterLayerData::Empty(EmptyRasterLayerData {
                        coords,
                        source: sat_id.clone(),
                    }),
                    RasterLayerData::Empty(EmptyRasterLayerData {
                        coords,
                        source: plate_id.clone(),
                    }),
                ],
            });
    }

    style
        .update_image_source(
            "procedure_plate",
            "file:///plate_b.png".to_owned(),
            Some(plate_b),
        )
        .expect("update image source");
    reload(&mut world, &style, "procedure_plate");

    for coords in [ewr_tile, jfk_tile] {
        let comp = world
            .tiles
            .query::<&RasterLayersDataComponent>(coords)
            .expect("comp");
        assert!(comp.has_empty_source(&sat_id), "other raster kept");
        assert!(
            !comp.has_source_result(&plate_id),
            "stale procedure_plate layer must be cleared across all tiles"
        );
    }
    assert!(
        !tile_retry::due(&mut world, ewr_tile, RequestKind::Raster),
        "old plate tile outside new bounds should not re-fetch"
    );
    assert!(
        tile_retry::due(&mut world, jfk_tile, RequestKind::Raster),
        "new plate tile should be scheduled for immediate refresh"
    );
    assert!(tile_retry::source_pending_refresh(
        &world,
        jfk_tile,
        Some("procedure_plate")
    ));
    assert!(!tile_retry::source_pending_refresh(
        &world,
        jfk_tile,
        Some("satellite")
    ));
}

#[test]
fn minified_thin_lines_on_rotated_plate_preserve_continuous_contrast() {
    let mut plate = RgbaImage::from_pixel(1024, 1024, Rgba([255, 255, 255, 255]));
    for i in (64..1024).step_by(64) {
        for p in 0..1024 {
            plate.put_pixel(i, p, Rgba([0, 0, 0, 255]));
            plate.put_pixel(p, i, Rgba([0, 0, 0, 255]));
        }
    }
    // Rotated quad spanning ~140 px inside a 512x512 tile (~7.3:1 minification).
    let quad = [
        [-121.30, 44.72],
        [-121.02, 44.66],
        [-121.08, 44.36],
        [-121.36, 44.42],
    ];
    let tile = render_tile(&plate, quad, WorldTileCoords::from((41, 92, 8u8.into())))
        .expect("plate covers zoom 8 tile");

    let dark_pixels = tile
        .pixels()
        .filter(|px| px.0[3] == 255 && px.0[0] < 245)
        .count();
    let darkest_luma = tile
        .pixels()
        .filter(|px| px.0[3] == 255)
        .map(|px| px.0[0])
        .min()
        .unwrap_or(255);

    assert!(
        dark_pixels >= 2500,
        "expected continuous antialiased grid lines at ~7x minification, got {dark_pixels} dark pixels"
    );
    assert!(
        darkest_luma <= 215,
        "expected visible darkened strokes on grid intersections, got min luma {darkest_luma}"
    );
}
