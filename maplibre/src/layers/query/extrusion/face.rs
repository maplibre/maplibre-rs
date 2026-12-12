//! Projected extrusion face plane depth interpolation, Sutherland-Hodgman box clipping,
//! and terrain-occluded visibility checks.

use super::super::{
    occlusion::{is_depth_occluded_by_terrain, terrain_depth_at_pixel, OcclusionContext},
    surface::ScreenQuery,
};

/// A point projected to the window with its depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Projected {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) depth: f64,
}

/// The depth at which `screen` meets `face`: where a point falls on the face's plane, or
/// for a box the face's nearest corner, as GL JS `getIntersectionDistance`.
pub(super) fn face_depth(screen: ScreenQuery, face: &[Projected]) -> f64 {
    let ScreenQuery::Point([px, py]) = screen else {
        return face
            .iter()
            .map(|corner| corner.depth)
            .filter(|d| d.is_finite())
            .fold(f64::INFINITY, f64::min);
    };
    let Some(a) = face.first() else {
        return f64::INFINITY;
    };
    let Some(b) = face.iter().find(|b| (b.x, b.y) != (a.x, a.y)) else {
        return f64::INFINITY;
    };
    let dot = |u: [f64; 2], v: [f64; 2]| u[0] * v[0] + u[1] * v[1];
    let ab = [b.x - a.x, b.y - a.y];
    let ap = [px - a.x, py - a.y];
    let ab_len2 = dot(ab, ab);
    let mut best_cond = 0.0_f64;
    let mut best_depth = None;
    for c in face {
        let ac = [c.x - a.x, c.y - a.y];
        let scale = (ab_len2 * dot(ac, ac)).max(1.0);
        let denom = ab_len2 * dot(ac, ac) - dot(ab, ac) * dot(ab, ac);
        if denom.abs() <= 1e-12 * scale {
            continue;
        }
        let v = (dot(ac, ac) * dot(ap, ab) - dot(ab, ac) * dot(ap, ac)) / denom;
        let w = (ab_len2 * dot(ap, ac) - dot(ab, ac) * dot(ap, ab)) / denom;
        let depth = a.depth * (1.0 - v - w) + b.depth * v + c.depth * w;
        let cond = denom.abs() / scale;
        if depth.is_finite() && cond > best_cond {
            best_cond = cond;
            best_depth = Some(depth);
        }
    }
    best_depth.unwrap_or_else(|| {
        face.iter()
            .map(|corner| corner.depth)
            .filter(|d| d.is_finite())
            .fold(f64::INFINITY, f64::min)
    })
}

#[derive(Clone, Copy)]
enum ClipEdge {
    MinX(f64),
    MaxX(f64),
    MinY(f64),
    MaxY(f64),
}

impl ClipEdge {
    fn contains(self, p: Projected) -> bool {
        match self {
            Self::MinX(v) => p.x >= v,
            Self::MaxX(v) => p.x <= v,
            Self::MinY(v) => p.y >= v,
            Self::MaxY(v) => p.y <= v,
        }
    }

    fn intersect(self, a: Projected, b: Projected) -> Projected {
        let (va, vb, bound) = match self {
            Self::MinX(v) | Self::MaxX(v) => (a.x, b.x, v),
            Self::MinY(v) | Self::MaxY(v) => (a.y, b.y, v),
        };
        let denom = vb - va;
        let t = if denom.abs() > 1e-12 {
            ((bound - va) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Projected {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
            depth: a.depth + (b.depth - a.depth) * t,
        }
    }
}

pub(super) fn clip_face_to_box(
    face: &[Projected],
    [min_x, min_y, max_x, max_y]: [f64; 4],
) -> Vec<Projected> {
    let mut poly = match (face.first(), face.last()) {
        (Some(a), Some(b)) if face.len() > 1 && (a.x, a.y) == (b.x, b.y) => {
            face.get(..face.len() - 1).unwrap_or(face).to_vec()
        }
        _ => face.to_vec(),
    };
    let edges = [
        ClipEdge::MinX(min_x),
        ClipEdge::MaxX(max_x),
        ClipEdge::MinY(min_y),
        ClipEdge::MaxY(max_y),
    ];
    for edge in edges {
        let Some(&last) = poly.last() else {
            return Vec::new();
        };
        let mut next = Vec::with_capacity(poly.len());
        let mut prev = last;
        let mut prev_in = edge.contains(prev);
        for &curr in &poly {
            let curr_in = edge.contains(curr);
            if curr_in {
                if !prev_in {
                    next.push(edge.intersect(prev, curr));
                }
                next.push(curr);
            } else if prev_in {
                next.push(edge.intersect(prev, curr));
            }
            prev = curr;
            prev_in = curr_in;
        }
        poly = next;
    }
    poly
}

pub(super) fn visible_face_depth(
    screen: ScreenQuery,
    face_pts: &[Projected],
    occlusion: Option<OcclusionContext<'_>>,
    point_terrain_depth: Option<f64>,
) -> Option<f64> {
    let ScreenQuery::Box(bounds) = screen else {
        let depth = face_depth(screen, face_pts);
        return (depth.is_finite() && !is_depth_occluded_by_terrain(depth, point_terrain_depth))
            .then_some(depth);
    };
    let clipped = clip_face_to_box(face_pts, bounds);
    if clipped.is_empty() {
        return None;
    }
    let Some(ctx) = occlusion.filter(OcclusionContext::has_terrain) else {
        return clipped
            .iter()
            .map(|c| c.depth)
            .filter(|d| d.is_finite())
            .reduce(f64::min);
    };
    let n = clipped.len() as f64;
    let sum = clipped.iter().fold([0.0; 3], |acc, p| {
        [acc[0] + p.x, acc[1] + p.y, acc[2] + p.depth]
    });
    let centroid = Projected {
        x: sum[0] / n,
        y: sum[1] / n,
        depth: sum[2] / n,
    };
    clipped
        .iter()
        .copied()
        .chain(std::iter::once(centroid))
        .filter(|sample| {
            sample.depth.is_finite()
                && !is_depth_occluded_by_terrain(
                    sample.depth,
                    terrain_depth_at_pixel(ctx, [sample.x, sample.y]),
                )
        })
        .map(|sample| sample.depth)
        .reduce(f64::min)
}
