//! Screen-space 3D triangle picking for MLT v2 `Meshes` features with rigid-body DEM grounding
//! and terrain depth occlusion.

use geo::{LineString, Polygon};

use super::{
    super::{
        globe::project_clipped_ring_3d,
        occlusion::{terrain_depth_at_pixel, OcclusionContext},
        order::Candidate,
        surface::{sample_ground_elevation, ScreenQuery},
        tiles::QueryTile,
    },
    face::{visible_face_depth, Projected},
};
use crate::{io::geometry_index::IndexedMesh, render::resolved_view::ResolvedFrameView};

fn to_projected(p: crate::render::resolved_view::ProjectedWindowPoint) -> Projected {
    Projected {
        x: p.window[0],
        y: p.window[1],
        depth: p.depth,
    }
}

fn tri_polygon(corners: &[Projected]) -> Polygon<f64> {
    let mut ring: Vec<(f64, f64)> = corners.iter().map(|c| (c.x, c.y)).collect();
    if let Some(&first) = ring.first() {
        ring.push(first);
    }
    Polygon::new(LineString::from(ring), Vec::new())
}

fn broad_phase_bbox_hits(
    mesh: &IndexedMesh,
    ground_m: f64,
    (origin, world_per_unit, translate): ([f64; 2], f64, [f64; 2]),
    resolved: &ResolvedFrameView,
    screen: ScreenQuery,
) -> bool {
    let Some(([min_x, min_y], [max_x, max_y])) = mesh.xy_bounds() else {
        return false;
    };
    let z0 = f64::from(mesh.z_bounds[0]) + ground_m;
    let z1 = f64::from(mesh.z_bounds[1]) + ground_m;
    let mut sx0 = f64::INFINITY;
    let mut sy0 = f64::INFINITY;
    let mut sx1 = f64::NEG_INFINITY;
    let mut sy1 = f64::NEG_INFINITY;
    let mut any_projected = false;
    for x in [min_x, max_x] {
        for y in [min_y, max_y] {
            let wp = [
                origin[0] + x * world_per_unit + translate[0],
                origin[1] + y * world_per_unit + translate[1],
            ];
            for z in [z0, z1] {
                if let Some(p) = resolved.project_world_point(wp, z) {
                    any_projected = true;
                    sx0 = sx0.min(p.window[0]);
                    sy0 = sy0.min(p.window[1]);
                    sx1 = sx1.max(p.window[0]);
                    sy1 = sy1.max(p.window[1]);
                }
            }
        }
    }
    if !any_projected {
        // If all corners fell behind the camera/horizon, only a huge straddling mesh could hit;
        // let narrow-phase clipped triangles decide cleanly.
        return true;
    }
    match screen {
        ScreenQuery::Point([px, py]) => px >= sx0 && px <= sx1 && py >= sy0 && py <= sy1,
        ScreenQuery::Box([bx0, by0, bx1, by1]) => {
            bx1 >= sx0 && bx0 <= sx1 && by1 >= sy0 && by0 <= sy1
        }
    }
}

struct ProjectedMeshVertices {
    world: Vec<([f64; 2], f64)>,
    screen: Vec<Option<Projected>>,
}

fn project_mesh_vertices(
    mesh: &IndexedMesh,
    ground_m: f64,
    (origin, world_per_unit, translate): ([f64; 2], f64, [f64; 2]),
    resolved: &ResolvedFrameView,
) -> ProjectedMeshVertices {
    let mut world = Vec::with_capacity(mesh.vertices.len());
    let mut screen = Vec::with_capacity(mesh.vertices.len());
    for &[vx, vy, vz] in mesh.vertices.iter() {
        let wp = [
            origin[0] + f64::from(vx) * world_per_unit + translate[0],
            origin[1] + f64::from(vy) * world_per_unit + translate[1],
        ];
        let z = f64::from(vz) + ground_m;
        world.push((wp, z));
        screen.push(resolved.project_world_point(wp, z).map(to_projected));
    }
    ProjectedMeshVertices { world, screen }
}

/// Returns the nearest unoccluded screen depth where `screen` hits `mesh`, or `None` on a miss.
pub(crate) fn mesh_depth(
    mesh: &IndexedMesh,
    tile: &QueryTile,
    candidate: &Candidate,
    (screen, occlusion): (ScreenQuery, OcclusionContext<'_>),
) -> Option<f64> {
    let resolved = occlusion.resolved;
    let xform = (tile.origin, tile.world_per_unit, candidate.translate);
    let ground_m = if mesh.ground_relative {
        let center_wp = [
            tile.origin[0] + f64::from(mesh.bbox_center[0]) * tile.world_per_unit,
            tile.origin[1] + f64::from(mesh.bbox_center[1]) * tile.world_per_unit,
        ];
        sample_ground_elevation(
            occlusion.world,
            resolved,
            occlusion.terrain_index,
            center_wp,
        )
    } else {
        0.0
    };
    if !broad_phase_bbox_hits(mesh, ground_m, xform, resolved, screen) {
        return None;
    }

    let point_terrain_depth = match screen {
        ScreenQuery::Point(point) => terrain_depth_at_pixel(occlusion, point),
        ScreenQuery::Box(_) => None,
    };
    let ProjectedMeshVertices {
        world: world_pts,
        screen: screen_pts,
    } = project_mesh_vertices(mesh, ground_m, xform, resolved);
    let project_wp = |pt: [f64; 2], metres: f64| resolved.project_world_point(pt, metres);
    let mut nearest: Option<f64> = None;

    for &[a, b, c] in mesh.triangles.iter() {
        let (ai, bi, ci) = (a as usize, b as usize, c as usize);
        let (Some(&pa), Some(&pb), Some(&pc)) =
            (screen_pts.get(ai), screen_pts.get(bi), screen_pts.get(ci))
        else {
            continue;
        };
        let depth = if let (Some(sa), Some(sb), Some(sc)) = (pa, pb, pc) {
            let tri = [sa, sb, sc];
            if !screen.meets(&tri_polygon(&tri)) {
                continue;
            }
            visible_face_depth(screen, &tri, Some(occlusion), point_terrain_depth)
        } else {
            let (Some(&wa), Some(&wb), Some(&wc)) =
                (world_pts.get(ai), world_pts.get(bi), world_pts.get(ci))
            else {
                continue;
            };
            let clipped: Vec<Projected> = project_clipped_ring_3d(&[wa, wb, wc], &project_wp)
                .into_iter()
                .map(to_projected)
                .collect();
            if clipped.len() < 3 || !screen.meets(&tri_polygon(&clipped)) {
                continue;
            }
            visible_face_depth(screen, &clipped, Some(occlusion), point_terrain_depth)
        };
        if let Some(d) = depth {
            nearest = Some(nearest.map_or(d, |cur| cur.min(d)));
        }
    }
    nearest
}

#[cfg(test)]
mod tests {
    use cgmath::Deg;

    use super::*;
    use crate::{
        coords::{WorldCoords, WorldTileCoords, Zoom, ZoomLevel, EXTENT, TILE_SIZE},
        render::{resolved_view::ResolvedFrameView, view_state::ViewState},
        style::{layer::StyleLayer, Style},
        tcs::world::World,
        window::PhysicalSize,
    };

    fn test_view() -> (Style, ViewState, ResolvedFrameView, QueryTile) {
        let style = Style::default();
        let center_x = (16384.0 + 512.0 / EXTENT) * TILE_SIZE;
        let center_y = (16384.0 + 512.0 / EXTENT) * TILE_SIZE;
        let view_state = ViewState::new(
            PhysicalSize::new(512, 512).expect("size"),
            WorldCoords::at_ground(center_x, center_y),
            Zoom::new(15.0),
            Deg(30.0),
            Deg(36.87),
        );
        let resolved = ResolvedFrameView::resolve(&style, &view_state).expect("resolved");
        let coords = WorldTileCoords {
            x: 16384,
            y: 16384,
            z: ZoomLevel::new(15),
        };
        let tiles = 2_f64.powi(15);
        let tile_world = resolved.world_size / tiles;
        let tile = QueryTile {
            coords,
            wrap: 0,
            zoom_level: 15,
            origin: [
                f64::from(coords.x) * tile_world,
                f64::from(coords.y) * tile_world,
            ],
            world_per_unit: tile_world / EXTENT,
            units_per_pixel: EXTENT / tile_world,
            local: [0.0, 0.0, EXTENT, EXTENT],
            footprint: None,
        };
        (style, view_state, resolved, tile)
    }

    fn flat_mesh(z: f32) -> IndexedMesh {
        IndexedMesh::new(
            vec![
                [0.0, 0.0, z],
                [1024.0, 0.0, z],
                [1024.0, 1024.0, z],
                [0.0, 1024.0, z],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
            [512.0, 512.0],
            false,
        )
        .expect("mesh")
    }

    #[test]
    fn picks_3d_mesh_triangle_and_orders_higher_roof_nearer_than_lower_roof() {
        let (_style, view_state, resolved, tile) = test_view();
        let world = World::default();
        let layer: StyleLayer = serde_json::from_value(serde_json::json!({
            "id": "landmarks-3d",
            "type": "mesh",
            "source": "v",
            "source-layer": "landmarks"
        }))
        .expect("layer");
        let candidate = Candidate::new(&layer, 15.0, 0.0).expect("candidate");
        let occlusion = OcclusionContext {
            view_state: &view_state,
            world: &world,
            resolved: &resolved,
            terrain_index: None,
        };

        let low = flat_mesh(10.0);
        let high = flat_mesh(80.0);
        let wp = [
            tile.origin[0] + 512.0 * tile.world_per_unit,
            tile.origin[1] + 512.0 * tile.world_per_unit,
        ];
        let hit_px = resolved
            .project_world_point(wp, 80.0)
            .expect("high roof center projects")
            .window;

        let d_high = mesh_depth(
            &high,
            &tile,
            &candidate,
            (ScreenQuery::Point(hit_px), occlusion),
        )
        .expect("high mesh hits at its roof");
        let d_low = mesh_depth(
            &low,
            &tile,
            &candidate,
            (ScreenQuery::Point(hit_px), occlusion),
        )
        .expect("low mesh also hits under the same screen pixel");
        assert!(
            d_high < d_low,
            "higher pitched roof should be nearer to camera (d_high={d_high}, d_low={d_low})"
        );
        assert!(
            mesh_depth(
                &high,
                &tile,
                &candidate,
                (ScreenQuery::Point([2.0, 2.0]), occlusion)
            )
            .is_none(),
            "far corner pixel must miss the landmark mesh"
        );
    }
}
