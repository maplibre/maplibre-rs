//! Whether a query meets a fill extrusion as it stands on screen, and how near, as GL JS
//! `FillExtrusionStyleLayer.queryIntersectsFeature` decides it.
//!
//! The polygon's rings are projected at their base and at their top; the query meets the
//! extrusion when it meets the projected top, floating floor, or one of the walls between the
//! two. The distance at the meeting point orders extrusions nearest first.

use geo::{LineString, Polygon};

pub(super) use super::surface::ScreenQuery;
use super::{
    occlusion::{terrain_depth_at_pixel, OcclusionContext},
    surface::sample_ground_elevation,
    tiles::QueryTile,
    Candidate,
};
use crate::{
    render::resolved_view::ResolvedFrameView,
    style::layer::{ElevationDatum, ExtrusionPart, LayerPaint},
};
#[cfg(test)]
use crate::{render::view_state::ViewState, style::Style};

mod face;
pub(super) mod mesh;

#[cfg(test)]
use face::{clip_face_to_box, face_depth};
use face::{visible_face_depth, Projected};

/// Projects a world-pixel position `metres` above sea level to the window, or `None` behind the
/// camera or globe horizon.
#[cfg(test)]
fn project_resolved(
    resolved: &ResolvedFrameView,
    [x, y]: [f64; 2],
    metres: f64,
) -> Option<Projected> {
    let proj = resolved.project_world_point([x, y], metres)?;
    Some(Projected {
        x: proj.window[0],
        y: proj.window[1],
        depth: proj.depth,
    })
}

#[cfg(test)]
fn project(view_state: &ViewState, point: [f64; 2], metres: f64) -> Option<Projected> {
    let resolved = ResolvedFrameView::resolve(&Style::default(), view_state).ok()?;
    project_resolved(&resolved, point, metres)
}

fn face(corners: &[Projected]) -> Polygon<f64> {
    Polygon::new(
        LineString::from(
            corners
                .iter()
                .map(|corner| (corner.x, corner.y))
                .collect::<Vec<_>>(),
        ),
        Vec::new(),
    )
}

fn ring_from_projected(pts: Vec<Projected>) -> Option<Vec<Projected>> {
    if pts.len() < 3 {
        return None;
    }
    let mut ring = pts;
    if let (Some(&first), Some(&last)) = (ring.first(), ring.last()) {
        if (first.x, first.y) != (last.x, last.y) {
            ring.push(first);
        }
    }
    Some(ring)
}

fn to_projected(p: crate::render::resolved_view::ProjectedWindowPoint) -> Projected {
    Projected {
        x: p.window[0],
        y: p.window[1],
        depth: p.depth,
    }
}

#[derive(Clone, Copy)]
struct ExtrusionHeights<'a> {
    raw_base: f64,
    raw_top: f64,
    base_datum: ElevationDatum,
    height_datum: ElevationDatum,
    centroid_ground: f64,
    occlusion: Option<OcclusionContext<'a>>,
}

impl ExtrusionHeights<'_> {
    fn base_and_top(&self, pt: [f64; 2]) -> (f64, f64) {
        let needs_vertex = self.base_datum == ElevationDatum::VertexAgl
            || self.height_datum == ElevationDatum::VertexAgl;
        let vertex_ground = if needs_vertex {
            self.occlusion.map_or(0.0, |ctx| {
                sample_ground_elevation(ctx.world, ctx.resolved, ctx.terrain_index, pt)
            })
        } else {
            0.0
        };
        let resolve = |datum| match datum {
            ElevationDatum::Msl => 0.0,
            ElevationDatum::CentroidAgl => self.centroid_ground,
            ElevationDatum::VertexAgl => vertex_ground,
        };
        let base = self.raw_base + resolve(self.base_datum);
        let top = (self.raw_top + resolve(self.height_datum)).max(base);
        (base, top)
    }
}

fn horizontal_face_depth(
    resolved: &ResolvedFrameView,
    rings: &[Vec<[f64; 2]>],
    heights: ExtrusionHeights<'_>,
    use_top: bool,
    (query, point_terrain_depth): (ScreenQuery, Option<f64>),
) -> Option<f64> {
    let project_wp = |point: [f64; 2], metres: f64| resolved.project_world_point(point, metres);
    let clipped: Vec<Vec<Projected>> = rings
        .iter()
        .filter_map(|ring| {
            let pts: Vec<([f64; 2], f64)> = ring
                .iter()
                .map(|&pt| {
                    let (base, top) = heights.base_and_top(pt);
                    (pt, if use_top { top } else { base })
                })
                .collect();
            let projected: Vec<Projected> =
                super::globe::project_clipped_ring_3d(&pts, &project_wp)
                    .into_iter()
                    .map(to_projected)
                    .collect();
            ring_from_projected(projected)
        })
        .collect();
    let (outer, holes) = clipped.split_first()?;
    let polygon = Polygon::new(
        LineString::from(outer.iter().map(|c| (c.x, c.y)).collect::<Vec<_>>()),
        holes
            .iter()
            .map(|ring| LineString::from(ring.iter().map(|c| (c.x, c.y)).collect::<Vec<_>>()))
            .collect(),
    );
    query
        .meets(&polygon)
        .then(|| visible_face_depth(query, outer, heights.occlusion, point_terrain_depth))
        .flatten()
}

fn nearest_wall_depth(
    resolved: &ResolvedFrameView,
    rings: &[Vec<[f64; 2]>],
    heights: ExtrusionHeights<'_>,
    (query, point_terrain_depth): (ScreenQuery, Option<f64>),
) -> Option<f64> {
    let project_wp = |point: [f64; 2], metres: f64| resolved.project_world_point(point, metres);
    let mut nearest: Option<f64> = None;
    for ring in rings {
        for pair in ring.windows(2) {
            let &[a, b] = pair else {
                continue;
            };
            let (a_base, a_top) = heights.base_and_top(a);
            let (b_base, b_top) = heights.base_and_top(b);
            let quad = [(a, a_top), (b, b_top), (b, b_base), (a, a_base)];
            let clipped: Vec<Projected> = super::globe::project_clipped_ring_3d(&quad, &project_wp)
                .into_iter()
                .map(to_projected)
                .collect();
            let Some(wall) = ring_from_projected(clipped) else {
                continue;
            };
            if query.meets(&face(&wall)) {
                if let Some(d) =
                    visible_face_depth(query, &wall, heights.occlusion, point_terrain_depth)
                {
                    nearest = Some(nearest.map_or(d, |cur| cur.min(d)));
                }
            }
        }
    }
    nearest
}

/// The depth at which `query` meets `part` of the extrusion of `rings` (world pixels, outer ring
/// first), or `None` when it misses or is occluded behind terrain.
fn intersection_depth_part(
    resolved: &ResolvedFrameView,
    rings: &[Vec<[f64; 2]>],
    heights: ExtrusionHeights<'_>,
    (part, has_floating_floor): (ExtrusionPart, bool),
    query: ScreenQuery,
) -> Option<f64> {
    let point_terrain_depth = match (query, heights.occlusion) {
        (ScreenQuery::Point(px), Some(ctx)) => terrain_depth_at_pixel(ctx, px),
        _ => None,
    };
    let mut nearest: Option<f64> = None;
    let mut consider = |candidate: Option<f64>| {
        if let Some(d) = candidate {
            nearest = Some(nearest.map_or(d, |cur| cur.min(d)));
        }
    };
    if matches!(part, ExtrusionPart::Full | ExtrusionPart::Roof) {
        consider(horizontal_face_depth(
            resolved,
            rings,
            heights,
            true,
            (query, point_terrain_depth),
        ));
    }
    if matches!(part, ExtrusionPart::Floor) || (part == ExtrusionPart::Full && has_floating_floor) {
        consider(horizontal_face_depth(
            resolved,
            rings,
            heights,
            false,
            (query, point_terrain_depth),
        ));
    }
    if matches!(part, ExtrusionPart::Full | ExtrusionPart::Walls) {
        consider(nearest_wall_depth(
            resolved,
            rings,
            heights,
            (query, point_terrain_depth),
        ));
    }
    nearest
}

#[cfg(test)]
pub(super) fn intersection_depth(
    view_state: &ViewState,
    rings: &[Vec<[f64; 2]>],
    span: (f64, f64),
    query: ScreenQuery,
) -> Option<f64> {
    let resolved = ResolvedFrameView::resolve(&Style::default(), view_state).ok()?;
    let heights = ExtrusionHeights {
        raw_base: span.0,
        raw_top: span.1,
        base_datum: ElevationDatum::Msl,
        height_datum: ElevationDatum::Msl,
        centroid_ground: 0.0,
        occlusion: None,
    };
    intersection_depth_part(
        &resolved,
        rings,
        heights,
        (ExtrusionPart::Full, span.0 > 0.0),
        query,
    )
}

fn extrusion_rings(
    polygon: &geo_types::Polygon<f64>,
    tile: &QueryTile,
    translate: [f64; 2],
) -> Vec<Vec<[f64; 2]>> {
    std::iter::once(polygon.exterior())
        .chain(polygon.interiors())
        .map(|ring| {
            ring.coords()
                .map(|point| {
                    [
                        tile.origin[0] + point.x * tile.world_per_unit + translate[0],
                        tile.origin[1] + point.y * tile.world_per_unit + translate[1],
                    ]
                })
                .collect()
        })
        .collect()
}

fn sample_extrusion_ground(rings: &[Vec<[f64; 2]>], occlusion: OcclusionContext<'_>) -> f64 {
    let Some(ext) = rings.first().filter(|ext| !ext.is_empty()) else {
        return 0.0;
    };
    let count = ext.len().saturating_sub(1).max(1);
    let sum = ext
        .iter()
        .take(count)
        .fold([0.0, 0.0], |acc, pt| [acc[0] + pt[0], acc[1] + pt[1]]);
    sample_ground_elevation(
        occlusion.world,
        occlusion.resolved,
        occlusion.terrain_index,
        [sum[0] / count as f64, sum[1] / count as f64],
    )
}

fn eval_extrusion_metres(
    property: &Option<crate::style::property::StyleProperty<f32>>,
    properties: &crate::style::expression::FeatureProperties,
    zoom: f64,
) -> f64 {
    property
        .as_ref()
        .and_then(|value| value.evaluate_for(properties, zoom))
        .map_or(0.0, f64::from)
}

fn eval_extrusion_datum(
    property: &Option<crate::style::property::StyleProperty<String>>,
    properties: &crate::style::expression::FeatureProperties,
    zoom: f64,
) -> ElevationDatum {
    property
        .as_ref()
        .and_then(|value| value.evaluate_for(properties, zoom))
        .map_or(ElevationDatum::CentroidAgl, |value| {
            ElevationDatum::from_extrusion_str(&value)
        })
}

/// Where a fill extrusion stands: its rings in world pixels and its base and top in metres.
pub(super) fn extruded_depth(
    polygon: &geo_types::Polygon<f64>,
    tile: &QueryTile,
    candidate: &Candidate,
    (properties, screen, occlusion): (
        &crate::style::expression::FeatureProperties,
        ScreenQuery,
        OcclusionContext<'_>,
    ),
) -> Option<f64> {
    let Some(LayerPaint::FillExtrusion(paint)) = &candidate.layer.paint else {
        return None;
    };
    let zoom = occlusion.resolved.zoom_value();
    let part = paint
        .fill_extrusion_part
        .as_ref()
        .and_then(|value| value.evaluate_for(properties, zoom))
        .map_or(ExtrusionPart::Full, |value| {
            ExtrusionPart::from_extrusion_str(&value)
        });
    let rings = extrusion_rings(polygon, tile, candidate.translate);
    let base_datum = eval_extrusion_datum(&paint.fill_extrusion_base_datum, properties, zoom);
    let height_datum = eval_extrusion_datum(&paint.fill_extrusion_height_datum, properties, zoom);
    let centroid_ground = if occlusion.has_terrain()
        && (base_datum == ElevationDatum::CentroidAgl
            || height_datum == ElevationDatum::CentroidAgl)
    {
        sample_extrusion_ground(&rings, occlusion)
    } else {
        0.0
    };
    let raw_base = eval_extrusion_metres(&paint.fill_extrusion_base, properties, zoom);
    let raw_top = eval_extrusion_metres(&paint.fill_extrusion_height, properties, zoom);
    let heights = ExtrusionHeights {
        raw_base,
        raw_top,
        base_datum,
        height_datum,
        centroid_ground,
        occlusion: Some(occlusion),
    };
    intersection_depth_part(
        occlusion.resolved,
        &rings,
        heights,
        (part, raw_base > 0.0),
        screen,
    )
}

#[cfg(test)]
mod tests;
