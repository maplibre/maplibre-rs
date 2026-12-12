//! Shared MLT v2 mesh tile encoders, live tile client, and headless GPU map builders.

use std::{sync::Arc, time::Duration};

use geo_types::{Geometry, MultiPoint, Point};
use mlt_core::{
    encoder::{EncoderConfig, Network, Profile, WireVersion},
    HeightMode, MValue, MValueScope, PropKind, PropValue, TileLayer, ZAxis, ZStep,
};

use crate::{
    coords::{LatLon, WorldTileCoords, ZoomLevel},
    headless::{create_headless_renderer, create_headless_renderer_with_loader, map::HeadlessMap},
    io::{
        resource_loader::SharedLoader,
        source_client::{HttpClient, SourceFetchError},
    },
    map::RenderPlugin,
    mesh::MeshPlugin,
    projection::ProjectionType,
    render::settings::RendererSettings,
    style::Style,
    vector::DefaultVectorTransferables,
};

pub(super) const SEA_LEVEL_DEM: image::Rgba<u8> = image::Rgba([128, 0, 0, 255]);
pub(super) const PLATEAU_500M_DEM: image::Rgba<u8> = image::Rgba([129, 244, 0, 255]);

pub(super) fn tile_z15() -> WorldTileCoords {
    WorldTileCoords::from((16384, 16384, ZoomLevel::new(15)))
}

pub(super) fn tile_z13() -> WorldTileCoords {
    WorldTileCoords::from((4096, 4096, ZoomLevel::new(13)))
}

pub(super) fn tile_point_lat_lon(coords: WorldTileCoords, tx: f64, ty: f64) -> LatLon {
    let n = 2_f64.powi(i32::from(u8::from(coords.z)));
    let u = (f64::from(coords.x) + tx / 4096.0) / n;
    let v = (f64::from(coords.y) + ty / 4096.0) / n;
    let lon = u * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * v))
        .sinh()
        .atan()
        .to_degrees();
    LatLon::new(lat, lon)
}

pub(super) fn mlt_v2_cfg() -> EncoderConfig {
    EncoderConfig::from_profile(Profile::Native(Network::Cellular4G))
        .with_wire_version(WireVersion::V02)
}

pub(super) struct BoxFeatureSpec<'a> {
    pub(super) bounds: [i32; 4],
    pub(super) z_range: [i32; 2],
    pub(super) mode: HeightMode,
    pub(super) override_wall_color: Option<&'a str>,
    pub(super) id: Option<u64>,
    pub(super) kind: Option<&'a str>,
}

pub(super) fn encode_box_tile(
    bounds: [i32; 4],
    z_range: [i32; 2],
    mode: HeightMode,
    override_wall_color: Option<&str>,
) -> Box<[u8]> {
    encode_box_tile_with_spec(BoxFeatureSpec {
        bounds,
        z_range,
        mode,
        override_wall_color,
        id: None,
        kind: None,
    })
}

pub(super) fn encode_box_tile_with_spec(spec: BoxFeatureSpec<'_>) -> Box<[u8]> {
    let [x0, y0, x1, y1] = spec.bounds;
    let [z0, z1] = spec.z_range;
    let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
    builder
        .set_meshes(ZAxis {
            step: ZStep::new(0).expect("1m"),
            mode: spec.mode,
        })
        .expect("set_meshes");
    let kind_col = spec
        .kind
        .map(|_| builder.add_property("kind", PropKind::Str).expect("kind"));
    let part_col = builder
        .add_scoped_m_value("part", PropKind::Str, MValueScope::Triangle)
        .expect("part");
    let color_col = builder
        .add_scoped_m_value("color", PropKind::Str, MValueScope::Triangle)
        .expect("color");
    let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(x0, y1),
        Point::new(x1, y1),
        Point::new(x1, y0),
        Point::new(x0, y0),
        Point::new(x0, y1),
        Point::new(x1, y1),
        Point::new(x1, y0),
        Point::new(x0, y0),
    ])));
    if let Some(id) = spec.id {
        f.id(Some(id));
    }
    if let (Some(col), Some(kind)) = (kind_col, spec.kind) {
        f.property(col, PropValue::Str(Some(kind.into())))
            .expect("kind prop");
    }
    let wall_override = spec.override_wall_color.unwrap_or("");
    f.z(vec![z0, z0, z0, z0, z1, z1, z1, z1])
        .expect("z")
        .triangles(vec![
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ])
        .expect("tris")
        .m_value(
            part_col,
            MValue::Str(Some(vec![
                "roof".into(),
                "roof".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
                "wall".into(),
            ])),
        )
        .expect("part")
        .m_value(
            color_col,
            MValue::Str(Some(vec![
                "".into(),
                "".into(),
                wall_override.into(),
                wall_override.into(),
                "".into(),
                "".into(),
                "".into(),
                "".into(),
                "".into(),
                "".into(),
            ])),
        )
        .expect("color");
    f.finish().expect("finish");
    builder
        .finish()
        .encode(mlt_v2_cfg())
        .expect("encode")
        .into_boxed_slice()
}

pub(super) struct MeshMapSpec {
    pub(super) style: Style,
    pub(super) coords: WorldTileCoords,
    pub(super) center: LatLon,
    pub(super) zoom: f64,
    pub(super) pitch: f64,
    pub(super) tile_bytes: Box<[u8]>,
    pub(super) dem_pixel: Option<image::Rgba<u8>>,
}

pub(super) async fn build_mesh_map(mut spec: MeshMapSpec) -> HeadlessMap {
    spec.style.center = Some([spec.center.longitude, spec.center.latitude]);
    spec.style.zoom = Some(spec.zoom);
    spec.style.pitch = Some(spec.pitch);
    for (idx, layer) in spec.style.layers.iter_mut().enumerate() {
        layer.index = idx as u32;
    }
    let mesh_layer = spec
        .style
        .layers
        .iter()
        .find(|l| l.type_ == "mesh")
        .expect("mesh layer")
        .clone();
    let projection = spec
        .style
        .projection
        .as_ref()
        .map_or(ProjectionType::Mercator, |p| p.projection_type.clone());

    let (kernel, renderer) = create_headless_renderer(64, 64, None)
        .await
        .expect("renderer");
    let mut map = HeadlessMap::new(
        spec.style,
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(crate::background::BackgroundPlugin),
            Box::new(crate::vector::VectorPlugin::<DefaultVectorTransferables>::default()),
            Box::new(MeshPlugin::<DefaultVectorTransferables>::default()),
            Box::new(crate::map::TerrainPlugin::<
                crate::terrain::DefaultDemTransferables,
            >::default()),
            Box::new(crate::headless::HeadlessPlugin::new(false).preserve_tile_sources()),
        ],
    )
    .expect("headless map");
    if let Some(pixel) = spec.dem_pixel {
        map.load_dem_tiles(vec![
            (
                WorldTileCoords::default(),
                image::RgbaImage::from_pixel(2, 2, pixel),
            ),
            (spec.coords, image::RgbaImage::from_pixel(2, 2, pixel)),
        ])
        .expect("load DEM");
    }
    let processed = map
        .process_tile_at(spec.tile_bytes, &mesh_layer, spec.coords, projection)
        .expect("process MLT mesh tile");
    assert!(
        !processed.meshes.is_empty(),
        "expected non-empty mesh bucket"
    );
    map.render_tile(processed).expect("render MLT mesh tile");
    map.run_frame().expect("second settled frame");
    map
}

#[derive(Clone)]
struct SingleTileClient {
    expected_suffix: String,
    tile_bytes: Arc<[u8]>,
}

#[async_trait::async_trait]
impl HttpClient for SingleTileClient {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        if url.ends_with(&self.expected_suffix) {
            Ok(self.tile_bytes.to_vec())
        } else {
            Err(SourceFetchError::not_found(url))
        }
    }
}

pub(super) async fn build_live_mesh_map(
    mut style: Style,
    coords: WorldTileCoords,
    center: LatLon,
    zoom: f64,
    tile_bytes: Box<[u8]>,
) -> HeadlessMap {
    style.center = Some([center.longitude, center.latitude]);
    style.zoom = Some(zoom);
    style.pitch = Some(0.0);
    for (idx, layer) in style.layers.iter_mut().enumerate() {
        layer.index = idx as u32;
    }
    let client = SingleTileClient {
        expected_suffix: format!("/{}/{}/{}.mlt", u8::from(coords.z), coords.x, coords.y),
        tile_bytes: Arc::from(tile_bytes),
    };
    let (kernel, renderer) = create_headless_renderer_with_loader(
        64,
        64,
        RendererSettings::default(),
        SharedLoader::new(client),
    )
    .await
    .expect("live renderer");
    HeadlessMap::new(
        style,
        renderer,
        kernel,
        vec![
            Box::new(RenderPlugin),
            Box::new(crate::background::BackgroundPlugin),
            Box::new(crate::vector::VectorPlugin::<DefaultVectorTransferables>::default()),
            Box::new(MeshPlugin::<DefaultVectorTransferables>::default()),
        ],
    )
    .expect("live headless map")
}

pub(super) async fn settle_live_frames(
    map: &mut HeadlessMap,
    mut predicate: impl FnMut(&[u8]) -> bool,
) -> Vec<u8> {
    let mut pixels = Vec::new();
    for _ in 0..80 {
        map.frame_input_mut().timestamp += Duration::from_millis(16);
        map.run_frame().expect("live frame");
        pixels = read_pixels_64(map);
        if predicate(&pixels) {
            return pixels;
        }
        for _ in 0..8 {
            crate::headless::map::test_async::yield_once().await;
        }
    }
    pixels
}

pub(super) fn read_pixels_64(map: &HeadlessMap) -> Vec<u8> {
    let buffer = map.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * 64 * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = map.device().create_command_encoder(&Default::default());
    let texture = map.head_texture().expect("head texture");
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    map.queue().submit([encoder.finish()]);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.expect("map_async"));
    map.device()
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = buffer
        .slice(..)
        .get_mapped_range()
        .expect("mapped")
        .to_vec();
    buffer.unmap();
    data
}

pub(super) fn base_mesh_style(
    globe: bool,
    terrain: bool,
    bg: &str,
    mesh_paint: serde_json::Value,
) -> Style {
    let mut root = serde_json::json!({
        "version": 8,
        "sources": {
            "v": {"type": "vector", "tiles": ["https://tiles.example/{z}/{x}/{y}.mlt"]}
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": bg}},
            {
                "id": "landmarks-3d",
                "type": "mesh",
                "source": "v",
                "source-layer": "landmarks",
                "paint": mesh_paint
            }
        ]
    });
    if globe {
        root["projection"] = serde_json::json!({"type": "globe"});
    }
    if terrain {
        root["sources"]["dem"] = serde_json::json!({
            "type": "raster-dem",
            "tiles": ["https://dem.example/{z}/{x}/{y}.png"],
            "encoding": "terrarium"
        });
        root["terrain"] = serde_json::json!({"source": "dem"});
    }
    serde_json::from_value(root).expect("style")
}

pub(super) fn count_red_pixels(pixels: &[u8]) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 100 && p[1] < 40 && p[2] < 40)
        .count()
}

pub(super) fn count_green_pixels(pixels: &[u8]) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[1] > 100 && p[0] < 40 && p[2] < 40)
        .count()
}

pub(super) fn count_blue_pixels(pixels: &[u8]) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[2] > 100 && p[0] < 40 && p[1] < 40)
        .count()
}
