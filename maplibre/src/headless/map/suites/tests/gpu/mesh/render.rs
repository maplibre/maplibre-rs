//! Headless GPU rendering tests for flat/globe projections, DEM grounding, unclipped borders,
//! two-pass translucency, and double-sided unclosed surfaces.

use cgmath::Deg;
use geo_types::{Geometry, MultiPoint, Point};
use mlt_core::{HeightMode, TileLayer, ZAxis, ZStep};

use super::fixtures::{
    base_mesh_style, build_mesh_map, count_blue_pixels, count_green_pixels, count_red_pixels,
    encode_box_tile, mlt_v2_cfg, read_pixels_64, tile_point_lat_lon, tile_z13, tile_z15,
    MeshMapSpec, PLATEAU_500M_DEM, SEA_LEVEL_DEM,
};
use crate::coords::WorldTileCoords;

#[test]
fn flat_mercator_landmark_box_renders_m_value_colors_and_override() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let bytes = encode_box_tile(
            [1920, 1920, 2176, 2176],
            [0, 45],
            HeightMode::Absolute,
            Some("#00ff00"),
        );
        let style = base_mesh_style(
            false,
            false,
            "#080808",
            serde_json::json!({
                "mesh-color": [
                    "to-color",
                    ["get", "color"],
                    ["match", ["get", "part"], "roof", "#ff0000", "wall", "#0000ff", "#888888"]
                ]
            }),
        );
        let map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 2048.0, 2048.0),
            zoom: 15.0,
            pitch: 45.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let pixels = read_pixels_64(&map);
        let red = count_red_pixels(&pixels);
        let green = count_green_pixels(&pixels);
        assert!(red > 25, "expected red roof pixels, got {red}");
        assert!(
            green > 25,
            "expected green south-wall override pixels, got {green}"
        );
    });
}

#[test]
fn globe_projection_landmark_renders_on_curved_surface() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let bytes = encode_box_tile(
            [1920, 1920, 2176, 2176],
            [0, 45],
            HeightMode::Absolute,
            None,
        );
        let style = base_mesh_style(
            true,
            false,
            "#080808",
            serde_json::json!({
                "mesh-color": [
                    "match", ["get", "part"],
                    "roof", "#ff0000",
                    "wall", "#0000ff",
                    "#888888"
                ]
            }),
        );
        let map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 2048.0, 2048.0),
            zoom: 15.0,
            pitch: 45.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let pixels = read_pixels_64(&map);
        let red = count_red_pixels(&pixels);
        let blue = count_blue_pixels(&pixels);
        assert!(red > 20, "expected red globe roof pixels, got {red}");
        assert!(blue > 20, "expected blue globe wall pixels, got {blue}");
    });
}

#[test]
fn ground_mode_landmark_regrounds_onto_plateau_dem_while_absolute_is_occluded() {
    futures::executor::block_on(async {
        let coords = tile_z13();
        let center = tile_point_lat_lon(coords, 2048.0, 2048.0);
        let style_paint = serde_json::json!({"mesh-color": "#00ff00"});

        let ground_bytes = encode_box_tile(
            [1750, 1750, 2350, 2350],
            [-20, 150],
            HeightMode::RelativeToGround,
            None,
        );
        let mut ground_map = build_mesh_map(MeshMapSpec {
            style: base_mesh_style(true, true, "#600000", style_paint.clone()),
            coords,
            center,
            zoom: 13.0,
            pitch: 0.0,
            tile_bytes: ground_bytes,
            dem_pixel: Some(SEA_LEVEL_DEM),
        })
        .await;
        ground_map
            .load_dem_tiles(vec![
                (
                    WorldTileCoords::default(),
                    image::RgbaImage::from_pixel(2, 2, PLATEAU_500M_DEM),
                ),
                (coords, image::RgbaImage::from_pixel(2, 2, PLATEAU_500M_DEM)),
            ])
            .expect("upgrade DEM to 500m plateau");
        ground_map.run_frame().expect("re-ground frame");
        ground_map.run_frame().expect("settled frame");
        let ground_green = read_pixels_64(&ground_map)
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 100 && p[0] < 60 && p[2] < 60)
            .count();
        assert!(
            ground_green > 40,
            "Ground landmark must re-ground above 500m plateau, got {ground_green}"
        );

        let abs_bytes = encode_box_tile(
            [1750, 1750, 2350, 2350],
            [0, 150],
            HeightMode::Absolute,
            None,
        );
        let abs_map = build_mesh_map(MeshMapSpec {
            style: base_mesh_style(true, true, "#600000", style_paint),
            coords,
            center,
            zoom: 13.0,
            pitch: 0.0,
            tile_bytes: abs_bytes,
            dem_pixel: Some(PLATEAU_500M_DEM),
        })
        .await;
        let abs_green = read_pixels_64(&abs_map)
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 100 && p[0] < 60 && p[2] < 60)
            .count();
        assert_eq!(
            abs_green, 0,
            "Absolute landmark below 500m terrain must be depth-occluded, got {abs_green}"
        );
    });
}

#[test]
fn unclipped_cross_tile_landmark_renders_past_tile_border() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let bytes = encode_box_tile(
            [3600, 1700, 4600, 2400],
            [0, 120],
            HeightMode::Absolute,
            None,
        );
        let style = base_mesh_style(
            false,
            false,
            "#080808",
            serde_json::json!({"mesh-color": "#00ff00"}),
        );
        let map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 4096.0, 2048.0),
            zoom: 15.0,
            pitch: 0.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let pixels = read_pixels_64(&map);
        let (mut left_green, mut right_green) = (0_usize, 0_usize);
        for y in 0..64 {
            for x in 0..64 {
                let p = &pixels[(y * 64 + x) * 4..][..4];
                if p[1] > 100 && p[0] < 40 && p[2] < 40 {
                    if x < 28 {
                        left_green += 1;
                    } else if x >= 36 {
                        right_green += 1;
                    }
                }
            }
        }
        assert!(
            left_green > 40,
            "expected landmark pixels inside tile, got {left_green}"
        );
        assert!(
            right_green > 40,
            "expected unclipped landmark pixels past x=4096 border, got {right_green}"
        );
    });
}

#[test]
fn translucent_mesh_two_pass_avoids_double_blending_overlapping_layers() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
        builder
            .set_meshes(ZAxis {
                step: ZStep::new(0).expect("1m"),
                mode: HeightMode::Absolute,
            })
            .expect("meshes");
        let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
            Point::new(1500, 2600),
            Point::new(2600, 2600),
            Point::new(2600, 1500),
            Point::new(1500, 1500),
            Point::new(2048, 2600),
            Point::new(2600, 2600),
            Point::new(2600, 1500),
            Point::new(2048, 1500),
        ])));
        f.z(vec![20, 20, 20, 20, 120, 120, 120, 120])
            .expect("z")
            .triangles(vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]])
            .expect("tris");
        f.finish().expect("finish");
        let bytes = builder
            .finish()
            .encode(mlt_v2_cfg())
            .expect("encode")
            .into_boxed_slice();

        let style = base_mesh_style(
            false,
            false,
            "#ff0000",
            serde_json::json!({"mesh-color": "#00ff00", "mesh-opacity": 0.5}),
        );
        let map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 2048.0, 2048.0),
            zoom: 15.0,
            pitch: 0.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let pixels = read_pixels_64(&map);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]]
        };
        let single_layer = px(14, 32);
        let double_overlap = px(50, 32);
        assert!(
            single_layer[0] > 80 && single_layer[1] > 80,
            "single translucent layer should blend green over red: {single_layer:?}"
        );
        assert!(
            single_layer[0].abs_diff(double_overlap[0]) <= 4
                && single_layer[1].abs_diff(double_overlap[1]) <= 4,
            "2-pass stencil must prevent double-blending: single={single_layer:?} overlap={double_overlap:?}"
        );
    });
}

#[test]
fn double_sided_unclosed_ribbon_is_visible_from_opposite_bearings() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
        builder
            .set_meshes(ZAxis {
                step: ZStep::new(0).expect("1m"),
                mode: HeightMode::Absolute,
            })
            .expect("meshes");
        let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
            Point::new(1800, 2048),
            Point::new(2300, 2048),
            Point::new(2300, 2048),
            Point::new(1800, 2048),
        ])));
        f.z(vec![0, 0, 160, 160])
            .expect("z")
            .triangles(vec![[0, 1, 2], [0, 2, 3]])
            .expect("tris");
        f.finish().expect("finish");
        let bytes = builder
            .finish()
            .encode(mlt_v2_cfg())
            .expect("encode")
            .into_boxed_slice();

        let style = base_mesh_style(
            false,
            false,
            "#080808",
            serde_json::json!({"mesh-color": "#00ff00"}),
        );
        let mut map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 2048.0, 2048.0),
            zoom: 15.0,
            pitch: 55.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let front_green = read_pixels_64(&map)
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 80 && p[0] < 40 && p[2] < 40)
            .count();
        assert!(
            front_green > 25,
            "front side of ribbon must render: {front_green}"
        );

        map.view_state_mut().camera_mut().set_bearing(Deg(180.0));
        map.run_frame().expect("bearing 180 frame");
        map.run_frame().expect("settled bearing 180 frame");
        let back_green = read_pixels_64(&map)
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 80 && p[0] < 40 && p[2] < 40)
            .count();
        assert!(
            back_green > 25,
            "back side of unclosed ribbon must render: {back_green}"
        );
    });
}
