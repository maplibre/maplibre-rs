//! Terrain depth sampling and occlusion checks for 3D feature picking.

use super::surface::{sample_ground_elevation, unproject_screen_pixel};
use crate::{
    render::{
        resolved_view::{ProjectedWindowPoint, ResolvedFrameView},
        view_state::ViewState,
    },
    tcs::world::World,
    terrain::coverage::TerrainCoverageIndex,
};

/// Context shared across terrain occlusion queries in one frame.
#[derive(Clone, Copy)]
pub(super) struct OcclusionContext<'a> {
    pub(super) view_state: &'a ViewState,
    pub(super) world: &'a World,
    pub(super) resolved: &'a ResolvedFrameView,
    pub(super) terrain_index: Option<&'a TerrainCoverageIndex>,
}

impl OcclusionContext<'_> {
    /// Whether active terrain coverage data is present for occlusion checks.
    pub(super) fn has_terrain(&self) -> bool {
        self.terrain_index.is_some_and(|idx| !idx.is_empty())
    }
}

/// Depth (`clip.z / clip.w`, smaller = closer) of the terrain surface under `pixel`, or `None`
/// when no terrain index is present or the screen ray misses terrain into the sky.
pub(super) fn terrain_depth_at_pixel(ctx: OcclusionContext<'_>, pixel: [f64; 2]) -> Option<f64> {
    if !ctx.has_terrain() {
        return None;
    }
    let ground_xy = unproject_screen_pixel(
        ctx.world,
        ctx.view_state,
        ctx.resolved,
        ctx.terrain_index,
        pixel,
    )?;
    let elev = sample_ground_elevation(ctx.world, ctx.resolved, ctx.terrain_index, ground_xy);
    ctx.resolved
        .project_world_point(ground_xy, elev)
        .map(|p| p.depth)
}

/// Whether `depth` lies significantly behind `terrain_depth` (`depth > td + tolerance`).
#[inline]
pub(super) fn is_depth_occluded_by_terrain(depth: f64, terrain_depth: Option<f64>) -> bool {
    terrain_depth.is_some_and(|td| depth > td + (td.abs() * 1e-4).max(1e-5))
}

/// Whether a feature standing at `projected` is occluded behind terrain at its screen pixel.
pub(super) fn is_standing_point_occluded(
    ctx: OcclusionContext<'_>,
    projected: &ProjectedWindowPoint,
) -> bool {
    if !ctx.has_terrain() {
        return false;
    }
    let terrain_depth = terrain_depth_at_pixel(ctx, projected.window);
    is_depth_occluded_by_terrain(projected.depth, terrain_depth)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cgmath::Deg;
    use geo_types::{LineString, Polygon};
    use image::{Rgba, RgbaImage};
    use rstar::RTree;

    use super::{super::query_rendered_features, *};
    use crate::{
        coords::{WorldCoords, WorldTileCoords, Zoom, ZoomLevel, EXTENT, TILE_SIZE},
        euclid::{Box2D, Point2D},
        io::geometry_index::{FeatureMeta, IndexedGeometry, TileIndex},
        render::{resource::OverAlignedVertexBuffer, shaders::ShaderSymbolVertex},
        sdf::{
            query::{PlacedSymbol, PlacedSymbols, QueryGeometry, QueryOptions},
            Feature, SymbolFeatureData, SymbolLayerData, SymbolLayersDataComponent,
        },
        style::{
            expression::{FeatureProperties, Value},
            filter::GeometryType,
            Style,
        },
        terrain::{DemTile, DemTileComponent, LoadedDem},
        window::PhysicalSize,
    };

    fn terrarium_tile(elevation_m: f64) -> DemTile {
        let encoded = elevation_m + 32768.0;
        let r = (encoded / 256.0).floor() as u8;
        let g = (encoded - f64::from(r) * 256.0).floor() as u8;
        let img = RgbaImage::from_pixel(64, 64, Rgba([r, g, 0, 255]));
        DemTile::from_image(&img, [256.0, 1.0, 1.0 / 256.0, 32768.0]).unwrap()
    }

    fn ridge_style() -> Style {
        serde_json::from_value(serde_json::json!({
            "version": 8,
            "sources": {
                "dem": {
                    "type": "raster-dem",
                    "tiles": ["https://example.test/{z}/{x}/{y}.png"],
                    "encoding": "terrarium",
                    "tileSize": 64,
                    "maxzoom": 12
                },
                "v": {"type": "vector"}
            },
            "terrain": {"source": "dem", "exaggeration": 1.0},
            "layers": [
                {
                    "id": "msl-buried",
                    "type": "fill-extrusion",
                    "source": "v",
                    "source-layer": "bldg",
                    "filter": ["==", ["get", "kind"], "buried"],
                    "paint": {
                        "fill-extrusion-base": 0,
                        "fill-extrusion-height": 20,
                        "fill-extrusion-base-datum": "msl",
                        "fill-extrusion-height-datum": "msl"
                    }
                },
                {
                    "id": "msl-summit",
                    "type": "fill-extrusion",
                    "source": "v",
                    "source-layer": "bldg",
                    "filter": ["==", ["get", "kind"], "summit"],
                    "paint": {
                        "fill-extrusion-base": 1500,
                        "fill-extrusion-height": 1520,
                        "fill-extrusion-base-datum": "msl",
                        "fill-extrusion-height-datum": "msl"
                    }
                },
                {"id": "labels", "type": "symbol", "source": "v", "source-layer": "lbl", "layout": {"text-field": "{name}"}}
            ]
        }))
        .unwrap()
    }

    fn make_props(pairs: &[(&str, &str)]) -> FeatureProperties {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect()
    }

    fn dummy_symbol_feature(id: u64, name: &str) -> Feature {
        Feature {
            parts: [None, None, None],
            data: SymbolFeatureData {
                id: Some(id),
                properties: Arc::new(make_props(&[("name", name)])),
                sort_key: 0.0,
                geometry_type: GeometryType::Point,
                source_feature_index: None,
            },
            bbox: Box2D::zero(),
            indices: 0..0,
            text_anchor: Point2D::new(2048.0, 1200.0),
            anchor_shifts: Vec::new(),
            text_sets: Vec::new(),
            anchor_sets: Vec::new(),
            text_colors: Vec::new(),
            fallback: false,
            repeat_key: None,
            str: name.to_owned(),
            line: None,
        }
    }

    fn populate_plateau_world(tile: WorldTileCoords) -> World {
        let mut world = World::default();
        let plateau_dem = terrarium_tile(1500.0);
        for dy in -2..=2 {
            for dx in -2..=2 {
                let c = WorldTileCoords {
                    x: tile.x + dx,
                    y: tile.y + dy,
                    z: tile.z,
                };
                let _ = world.tiles.spawn_mut(c);
                if let Some(dem_c) = c.get_parent() {
                    let _ = world
                        .tiles
                        .spawn_mut(dem_c)
                        .unwrap()
                        .insert(DemTileComponent::Loaded(LoadedDem::new(
                            plateau_dem.clone(),
                        )));
                }
            }
        }
        world
    }

    fn seed_plateau_symbols(
        world: &mut World,
        resolved: &ResolvedFrameView,
        tile: WorldTileCoords,
        center: [f64; 2],
    ) -> (
        crate::render::resolved_view::ProjectedWindowPoint,
        crate::render::resolved_view::ProjectedWindowPoint,
    ) {
        let sym_behind_proj = resolved
            .project_world_point(center, 0.0)
            .unwrap_or_else(|| panic!("behind failed for {center:?}"));
        let sym_top_proj = resolved
            .project_world_point(center, 1500.0)
            .unwrap_or_else(|| panic!("top failed for {center:?}"));
        let sym_layer = SymbolLayerData {
            atlas: None,
            coords: tile,
            style_layer_id: "labels".into(),
            source_layer: "lbl".into(),
            buffer: OverAlignedVertexBuffer::<ShaderSymbolVertex, u32>::from_iters(
                Vec::new(),
                Vec::new(),
                0,
            ),
            features: vec![
                dummy_symbol_feature(1, "hidden-valley"),
                dummy_symbol_feature(2, "visible-summit"),
            ],
        };
        world
            .tiles
            .spawn_mut(tile)
            .unwrap()
            .insert(SymbolLayersDataComponent {
                pending_assets: false,
                layers: vec![sym_layer],
                ..Default::default()
            });
        world.resources.insert(PlacedSymbols(vec![
            PlacedSymbol {
                coords: tile,
                layer: "labels".into(),
                feature: 0,
                rectangles: [
                    Some([
                        sym_behind_proj.window[0] - 20.0,
                        sym_behind_proj.window[1] - 20.0,
                        sym_behind_proj.window[0] + 20.0,
                        sym_behind_proj.window[1] + 20.0,
                    ]),
                    None,
                ],
                glyph_boxes: Vec::new(),
                ground: 0.0,
            },
            PlacedSymbol {
                coords: tile,
                layer: "labels".into(),
                feature: 1,
                rectangles: [
                    Some([
                        sym_top_proj.window[0] - 20.0,
                        sym_top_proj.window[1] - 20.0,
                        sym_top_proj.window[0] + 20.0,
                        sym_top_proj.window[1] + 20.0,
                    ]),
                    None,
                ],
                glyph_boxes: Vec::new(),
                ground: 1500.0,
            },
        ]));
        (sym_behind_proj, sym_top_proj)
    }

    fn seed_msl_extrusions(world: &mut World, tile: WorldTileCoords) {
        let ring = LineString::from(vec![
            (1968.0, 1120.0),
            (2128.0, 1120.0),
            (2128.0, 1280.0),
            (1968.0, 1280.0),
            (1968.0, 1120.0),
        ]);
        let poly = Polygon::new(ring, Vec::new());
        world.tiles.geometry_index.index_tile(
            &tile,
            Some("v".into()),
            TileIndex::Spatial {
                tree: RTree::bulk_load(vec![
                    IndexedGeometry::from_polygon(
                        poly.clone(),
                        FeatureMeta {
                            properties: Arc::new(make_props(&[
                                ("name", "buried-extrusion"),
                                ("kind", "buried"),
                            ])),
                            source_layer: Arc::from("bldg"),
                            id: Some(10),
                            feature_index: 10,
                        },
                    )
                    .unwrap(),
                    IndexedGeometry::from_polygon(
                        poly,
                        FeatureMeta {
                            properties: Arc::new(make_props(&[
                                ("name", "summit-extrusion"),
                                ("kind", "summit"),
                            ])),
                            source_layer: Arc::from("bldg"),
                            id: Some(11),
                            feature_index: 11,
                        },
                    )
                    .unwrap(),
                ]),
            },
        );
    }

    #[test]
    fn terrain_plateau_occludes_subsurface_symbols_and_msl_extrusions() {
        let style = ridge_style();
        let zoom = Zoom::new(12.0);
        let tile = WorldTileCoords {
            x: 2130,
            y: 1435,
            z: ZoomLevel::new(12),
        };
        let tile_px = TILE_SIZE / zoom.scale_to_zoom_level(tile.z);
        let center = [
            (f64::from(tile.x) + 2048.0 / EXTENT) * tile_px,
            (f64::from(tile.y) + 2048.0 / EXTENT) * tile_px,
        ];
        let target = [
            (f64::from(tile.x) + 2048.0 / EXTENT) * tile_px,
            (f64::from(tile.y) + 1200.0 / EXTENT) * tile_px,
        ];
        let mut view = ViewState::new(
            PhysicalSize::new(800, 600).unwrap(),
            WorldCoords::at_ground(center[0], center[1]),
            zoom,
            Deg(65.0),
            Deg(36.87),
        );
        view.set_center_elevation(1500.0);
        let mut world = populate_plateau_world(tile);
        let resolved = ResolvedFrameView::resolve(&style, &view).unwrap();
        let (sym_behind_proj, sym_top_proj) =
            seed_plateau_symbols(&mut world, &resolved, tile, target);
        seed_msl_extrusions(&mut world, tile);

        let hits = query_rendered_features(
            &world,
            &style,
            &view,
            QueryGeometry::Box {
                min: [0.0, 0.0],
                max: [800.0, 600.0],
            },
            &QueryOptions::default(),
        )
        .unwrap();
        let names: Vec<_> = hits
            .iter()
            .filter_map(|f| f.properties.get("name").and_then(|v| v.as_str()))
            .collect();
        let terrain_index = super::super::surface::resolve_terrain_index(&world, &style, &resolved);
        let ctx = OcclusionContext {
            view_state: &view,
            world: &world,
            resolved: &resolved,
            terrain_index: terrain_index.as_deref(),
        };
        let td_behind = terrain_depth_at_pixel(ctx, sym_behind_proj.window);
        let td_top = terrain_depth_at_pixel(ctx, sym_top_proj.window);
        assert!(
            is_standing_point_occluded(ctx, &sym_behind_proj),
            "behind={sym_behind_proj:?}, td_behind={td_behind:?}, has_terrain={}",
            ctx.has_terrain()
        );
        assert!(
            !is_standing_point_occluded(ctx, &sym_top_proj),
            "top={sym_top_proj:?}, td_top={td_top:?}"
        );
        assert!(names.contains(&"visible-summit"), "got {names:?}");
        assert!(names.contains(&"summit-extrusion"), "got {names:?}");
        assert!(
            !names.contains(&"hidden-valley"),
            "buried symbol leaked: {names:?}; behind={sym_behind_proj:?}, td_behind={td_behind:?}"
        );
        assert!(
            !names.contains(&"buried-extrusion"),
            "buried extrusion leaked: {names:?}"
        );
    }

    #[test]
    fn multi_part_extrusion_dedup_keeps_nearest_part_depth() {
        let style: Style = serde_json::from_value(serde_json::json!({
            "version": 8,
            "sources": {"v": {"type": "vector"}},
            "layers": [{
                "id": "b",
                "type": "fill-extrusion",
                "source": "v",
                "source-layer": "bldg",
                "paint": {"fill-extrusion-height": ["get", "h"]}
            }]
        }))
        .unwrap();
        let zoom = Zoom::new(15.0);
        let tile = WorldTileCoords {
            x: 16384,
            y: 16384,
            z: ZoomLevel::new(15),
        };
        let tile_px = TILE_SIZE / zoom.scale_to_zoom_level(tile.z);
        let center = [
            (tile.x as f64 + 2048.0 / EXTENT) * tile_px,
            (tile.y as f64 + 2048.0 / EXTENT) * tile_px,
        ];
        let view = ViewState::new(
            PhysicalSize::new(800, 600).unwrap(),
            WorldCoords::at_ground(center[0], center[1]),
            zoom,
            Deg(0.0),
            Deg(36.87),
        );
        let make_props = |name: &str, h: f64| {
            let mut props = FeatureProperties::default();
            props.insert("h".into(), Value::Number(h));
            props.insert("name".into(), Value::String(name.into()));
            props
        };
        let part_meta = |props: FeatureProperties, id: u64| FeatureMeta {
            properties: Arc::new(props),
            source_layer: Arc::from("bldg"),
            id: Some(id),
            feature_index: id as u32,
        };
        let ring = |cx: f64, cy: f64, half: f64| {
            LineString::from(vec![
                (cx - half, cy - half),
                (cx + half, cy - half),
                (cx + half, cy + half),
                (cx - half, cy + half),
                (cx - half, cy - half),
            ])
        };
        let mut world = World::default();
        let _ = world.tiles.spawn_mut(tile);
        world.tiles.geometry_index.index_tile(
            &tile,
            Some("v".into()),
            TileIndex::Spatial {
                tree: RTree::bulk_load(vec![
                    IndexedGeometry::from_polygon(
                        Polygon::new(ring(2048.0, 2048.0, 120.0), Vec::new()),
                        part_meta(make_props("multi", 10.0), 1),
                    )
                    .unwrap(),
                    IndexedGeometry::from_polygon(
                        Polygon::new(ring(2048.0, 2048.0, 120.0), Vec::new()),
                        part_meta(make_props("rival", 50.0), 2),
                    )
                    .unwrap(),
                    IndexedGeometry::from_polygon(
                        Polygon::new(ring(2048.0, 2048.0, 120.0), Vec::new()),
                        part_meta(make_props("multi", 200.0), 1),
                    )
                    .unwrap(),
                ]),
            },
        );
        let hits = query_rendered_features(
            &world,
            &style,
            &view,
            crate::sdf::query::QueryGeometry::Box {
                min: [0.0, 0.0],
                max: [800.0, 600.0],
            },
            &crate::sdf::query::QueryOptions::default(),
        )
        .unwrap();
        let names: Vec<_> = hits
            .iter()
            .filter_map(|f| f.properties.get("name").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(names, ["multi", "rival"]);
    }
}
