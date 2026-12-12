#![expect(
    clippy::expect_used,
    reason = "unit tests unwrap fixture parsing and tile setup"
)]

use std::{collections::HashSet, sync::Arc};

use image::{Rgba, RgbaImage};

use super::*;
use crate::{
    io::{
        apc::{IntoMessage, Message, MessageTag},
        tile_sources::TileKind,
    },
    raster::{
        AvailableRasterLayerData, DefaultRasterTransferables, LayerRaster, RasterSourceId,
        RasterTransferables,
    },
    render::{
        settings::BufferPoolSizes,
        tile_view_pattern::{HasTile, ViewTileSources},
    },
    terrain::{
        transferables::{DemMessageTag, LayerDem},
        DemTile,
    },
};

#[derive(Default)]
struct LoadedTiles(HashSet<WorldTileCoords>);

impl HasTile for LoadedTiles {
    fn has_tile(&self, coords: WorldTileCoords, _world: &World) -> bool {
        self.0.contains(&coords)
    }
}

#[test]
fn missing_children_wait_for_sparse_fallback_ancestor_before_settling() {
    let ancestor = WorldTileCoords::from((75, 96, 8_u8.into()));
    let target = WorldTileCoords::from((300, 384, 10_u8.into()));
    let children = target.get_children();

    let mut world = World::default();
    let mut sources = ViewTileSources::default();
    sources.add_resource_query::<&LoadedTiles>(TileKind::Raster);
    world.resources.insert(sources);
    world.resources.insert(LoadedTiles(HashSet::new()));

    let src = RasterSourceId::from("vfr_sectional");
    for child in &children {
        let mut comp = crate::raster::RasterLayersDataComponent::default();
        comp.record(crate::raster::RasterLayerData::Missing(
            crate::raster::MissingRasterLayerData {
                coords: *child,
                source: src.clone(),
            },
        ));
        world.tiles.spawn_mut(*child).expect("spawn").insert(comp);
    }

    let pending_shapes: Vec<_> = select_targets(
        std::iter::once(target),
        &Style::default(),
        &world,
        &[(src.clone(), children.to_vec())],
    )
    .pop()
    .expect("target")
    .1
    .into_iter()
    .filter(|shape| shape.raster_source.is_some())
    .collect();
    assert!(
        pending_shapes.is_empty(),
        "must wait for fallback walk, got {pending_shapes:?}"
    );

    for z9_or_z10 in [target, target.get_parent().expect("z9")] {
        let mut comp = crate::raster::RasterLayersDataComponent::default();
        comp.record(crate::raster::RasterLayerData::Missing(
            crate::raster::MissingRasterLayerData {
                coords: z9_or_z10,
                source: src.clone(),
            },
        ));
        world
            .tiles
            .spawn_mut(z9_or_z10)
            .expect("spawn")
            .insert(comp);
    }
    world
        .resources
        .insert(LoadedTiles([ancestor].into_iter().collect()));
    let settled_shapes: Vec<_> = select_targets(
        std::iter::once(target),
        &Style::default(),
        &world,
        &[(src, children.to_vec())],
    )
    .pop()
    .expect("target")
    .1
    .into_iter()
    .filter(|shape| shape.raster_source.is_some())
    .collect();
    assert_eq!(settled_shapes.len(), 1);
    assert_eq!(settled_shapes[0].coords, ancestor);
    assert!(settled_shapes[0].view_complete);
    assert!(!settled_shapes[0].absent);
}

const TERRARIUM: [f64; 4] = [256.0, 1.0, 1.0 / 256.0, 32768.0];

fn terrarium_pixel(elevation: f64) -> Rgba<u8> {
    let value = elevation + 32768.0;
    let red = (value / 256.0).floor();
    let green = (value - red * 256.0).floor();
    let blue = ((value - red * 256.0 - green) * 256.0).round();
    Rgba([red as u8, green as u8, blue as u8, 255])
}

fn gradient_tile(base: f64) -> DemTile {
    let mut image = RgbaImage::new(4, 4);
    for y in 0..4 {
        for x in 0..4 {
            image.put_pixel(
                x,
                y,
                terrarium_pixel(base + 100.0 * f64::from(x) + 10.0 * f64::from(y)),
            );
        }
    }
    DemTile::from_image(&image, TERRARIUM).expect("square image decodes")
}

#[derive(Debug)]
struct SerializedDem(WorldTileCoords, RgbaImage);
impl IntoMessage for SerializedDem {
    fn into(self) -> Message {
        Message::new(Self::message_tag(), Box::new(self))
    }
}
impl LayerDem for SerializedDem {
    fn message_tag() -> &'static dyn MessageTag {
        &DemMessageTag::LayerDem
    }
    fn build_from(coords: WorldTileCoords, image: RgbaImage) -> Self {
        Self(coords, image)
    }
    fn coords(&self) -> WorldTileCoords {
        self.0
    }
    fn into_image(self) -> RgbaImage {
        self.1
    }
}

#[derive(Debug)]
struct SerializedRaster(WorldTileCoords, RasterSourceId, RgbaImage);
impl IntoMessage for SerializedRaster {
    fn into(self) -> Message {
        Message::new(Self::message_tag(), Box::new(self))
    }
}
impl LayerRaster for SerializedRaster {
    fn message_tag() -> &'static dyn MessageTag {
        <DefaultRasterTransferables as RasterTransferables>::LayerRaster::message_tag()
    }
    fn build_from(coords: WorldTileCoords, source: RasterSourceId, image: RgbaImage) -> Self {
        Self(coords, source, image)
    }
    fn coords(&self) -> WorldTileCoords {
        self.0
    }
    fn to_layer(self) -> AvailableRasterLayerData {
        AvailableRasterLayerData {
            coords: self.0,
            source: self.1,
            image: self.2,
        }
    }
}

#[test]
fn to_rgba_image_and_serialized_transferables_roundtrip_interior_samples() {
    let mut source_image = RgbaImage::new(4, 4);
    for y in 0..4 {
        for x in 0..4 {
            source_image.put_pixel(
                x,
                y,
                terrarium_pixel(250.0 + 75.0 * f64::from(x) + 12.5 * f64::from(y)),
            );
        }
    }
    let mut dem = DemTile::from_image(&source_image, TERRARIUM).expect("DEM");
    let neighbour = gradient_tile(4000.0);
    dem.backfill_border(&neighbour, 1, 0).expect("border");

    let reconstructed = dem.to_rgba_image();
    assert_eq!(reconstructed, source_image);

    let shared = Arc::new(dem);
    let empty_fallback = Arc::new(RgbaImage::new(0, 0));
    let coords = WorldTileCoords::from((132, 91, 8_u8.into()));

    let dem_msg = SerializedDem::build_from_cached_dem(
        coords,
        Arc::clone(&shared),
        40_075_016.686,
        Arc::clone(&empty_fallback),
    );
    assert_eq!(dem_msg.into_image(), source_image);

    let raster_msg = SerializedRaster::build_from_dem(
        coords,
        RasterSourceId::from("terrain-dem"),
        shared,
        40_075_016.686,
        empty_fallback,
    );
    assert_eq!(raster_msg.to_layer().image, source_image);

    let defaults = BufferPoolSizes::default();
    assert!(defaults.feature_metadata >= 3_000_000);
    assert!(defaults.feature_metadata < defaults.vertices);
}
