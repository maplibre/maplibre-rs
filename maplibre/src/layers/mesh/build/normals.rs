//! Latitude-corrected face normals and crease-angle + seam vertex splitting for 3D meshes.

use std::ops::Range;

use crate::{
    coords::{WorldTileCoords, EXTENT},
    io::vector_tile::mlt::mesh::DecodedMeshLayer,
    render::shaders::{FillShaderFeatureMetadata, MeshVertex},
};

/// Cosine of the 35-degree crease angle separating smooth curved surfaces from crisp corners.
pub(super) const CREASE_ANGLE_COS: f32 = 0.819_152_04;

/// Mean equatorial radius of Earth in metres (WGS84 / Web Mercator sphere).
const EARTH_RADIUS_METERS: f64 = 6_378_137.0;

/// Area-weighted raw normal squared length threshold below which a triangle is degenerate.
const DEGENERATE_NORMAL_LEN_SQ: f64 = 1e-12;

/// Horizontal ground metres per canonical 4096 tile unit at the latitude of `coords`.
pub(crate) fn meters_per_tile_unit(coords: WorldTileCoords) -> f64 {
    let tiles = 2_f64.powi(i32::from(u8::from(coords.z)));
    let y_norm = (f64::from(coords.y) + 0.5) / tiles;
    let lat_rad = (std::f64::consts::PI * (1.0 - 2.0 * y_norm)).sinh().atan();
    let cos_lat = lat_rad.cos().max(1e-4);
    (2.0 * std::f64::consts::PI * EARTH_RADIUS_METERS * cos_lat) / (tiles * EXTENT)
}

/// Output buffers accumulating vertex/index geometry across all selected features in one layer.
pub(super) struct MeshBuildBuffers {
    pub(super) vertices: Vec<MeshVertex>,
    pub(super) indices: Vec<u32>,
    pub(super) vertex_colors: Vec<FillShaderFeatureMetadata>,
}

impl MeshBuildBuffers {
    pub(super) fn new() -> Self {
        Self {
            vertices: Vec::new(),
            indices: Vec::new(),
            vertex_colors: Vec::new(),
        }
    }
}

struct FaceGeom {
    local_corners: [usize; 3],
    area_normal: [f64; 3],
    unit_normal: [f32; 3],
    color: FillShaderFeatureMetadata,
}

/// Emits crease-split [`MeshVertex`] vertices, indices, and colors for one mesh feature.
pub(super) fn emit_feature_mesh(
    layer: &DecodedMeshLayer<'_>,
    v_range: Range<usize>,
    tris: &[[u32; 3]],
    tri_colors: &[FillShaderFeatureMetadata],
    vert_colors: Option<&[FillShaderFeatureMetadata]>,
    m_per_unit: f64,
    out: &mut MeshBuildBuffers,
) {
    let local_vert_count = v_range.len();
    if local_vert_count == 0 || tris.is_empty() {
        return;
    }
    let local_verts = extract_local_vertices(layer, v_range.clone());
    let faces =
        build_non_degenerate_faces(tris, v_range.start, &local_verts, tri_colors, m_per_unit);
    if faces.is_empty() {
        return;
    }

    let (offsets, incident) = build_vertex_adjacency(local_vert_count, &faces);
    let mut corner_out = vec![[u32::MAX; 3]; faces.len()];
    let mut visited = Vec::new();
    let mut cluster = Vec::new();

    for local_v in 0..local_vert_count {
        let Some(&start) = offsets.get(local_v) else {
            continue;
        };
        let Some(&end) = offsets.get(local_v + 1) else {
            continue;
        };
        let Some(inc) = incident.get(start..end) else {
            continue;
        };
        if inc.is_empty() {
            continue;
        }
        let Some(&(pos, elev)) = local_verts.get(local_v) else {
            continue;
        };
        let v_color_override = vert_colors.and_then(|slice| slice.get(local_v).copied());
        split_vertex_clusters(
            (pos, elev, v_color_override),
            inc,
            &faces,
            (&mut visited, &mut cluster),
            &mut corner_out,
            out,
        );
    }

    for corners in &corner_out {
        if corners[0] != u32::MAX && corners[1] != u32::MAX && corners[2] != u32::MAX {
            out.indices.extend_from_slice(corners);
        }
    }
}

fn extract_local_vertices(
    layer: &DecodedMeshLayer<'_>,
    v_range: Range<usize>,
) -> Vec<([f32; 2], f32)> {
    let mut verts = Vec::with_capacity(v_range.len());
    for abs_v in v_range {
        verts.push(layer.vertex_pos_meters(abs_v).unwrap_or(([0.0, 0.0], 0.0)));
    }
    verts
}

/// Computes the outward normal in `ExtrusionLight` map axes `(x_east, y_south, z_up)`.
/// MLT v2 triangles are CCW in right-handed `(x_east, y_north, z_up)`; because tile Y points
/// south (`y_south = -y_north`), `e2 × e1` points outward in map axes.
fn compute_face_normal(
    a: ([f32; 2], f32),
    b: ([f32; 2], f32),
    c: ([f32; 2], f32),
    m_per_unit: f64,
) -> Option<([f64; 3], [f32; 3])> {
    let e1 = [
        f64::from(b.0[0] - a.0[0]) * m_per_unit,
        f64::from(b.0[1] - a.0[1]) * m_per_unit,
        f64::from(b.1 - a.1),
    ];
    let e2 = [
        f64::from(c.0[0] - a.0[0]) * m_per_unit,
        f64::from(c.0[1] - a.0[1]) * m_per_unit,
        f64::from(c.1 - a.1),
    ];
    let cross = [
        e2[1] * e1[2] - e2[2] * e1[1],
        e2[2] * e1[0] - e2[0] * e1[2],
        e2[0] * e1[1] - e2[1] * e1[0],
    ];
    let len_sq = cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2];
    if !len_sq.is_finite() || len_sq <= DEGENERATE_NORMAL_LEN_SQ {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    let unit = [
        (cross[0] * inv) as f32,
        (cross[1] * inv) as f32,
        (cross[2] * inv) as f32,
    ];
    Some((cross, unit))
}

fn build_non_degenerate_faces(
    tris: &[[u32; 3]],
    v_start: usize,
    local_verts: &[([f32; 2], f32)],
    tri_colors: &[FillShaderFeatureMetadata],
    m_per_unit: f64,
) -> Vec<FaceGeom> {
    let fallback = FillShaderFeatureMetadata::from_rgba([0.75, 0.75, 0.75, 1.0]);
    let mut faces = Vec::with_capacity(tris.len());
    for (tri_idx, &[a, b, c]) in tris.iter().enumerate() {
        let Some(la) = (a as usize).checked_sub(v_start) else {
            continue;
        };
        let Some(lb) = (b as usize).checked_sub(v_start) else {
            continue;
        };
        let Some(lc) = (c as usize).checked_sub(v_start) else {
            continue;
        };
        if la == lb || lb == lc || la == lc {
            continue;
        }
        let (Some(&va), Some(&vb), Some(&vc)) = (
            local_verts.get(la),
            local_verts.get(lb),
            local_verts.get(lc),
        ) else {
            continue;
        };
        let Some((area_normal, unit_normal)) = compute_face_normal(va, vb, vc, m_per_unit) else {
            continue;
        };
        let color = tri_colors.get(tri_idx).copied().unwrap_or(fallback);
        faces.push(FaceGeom {
            local_corners: [la, lb, lc],
            area_normal,
            unit_normal,
            color,
        });
    }
    faces
}

fn build_vertex_adjacency(
    local_vert_count: usize,
    faces: &[FaceGeom],
) -> (Vec<usize>, Vec<(usize, u8)>) {
    let mut counts = vec![0_usize; local_vert_count];
    for face in faces {
        for &lv in &face.local_corners {
            if let Some(count) = counts.get_mut(lv) {
                *count += 1;
            }
        }
    }
    let mut offsets = Vec::with_capacity(local_vert_count + 1);
    let mut total = 0_usize;
    for count in &counts {
        offsets.push(total);
        total += *count;
    }
    offsets.push(total);

    let mut cursor = offsets.get(..local_vert_count).unwrap_or(&[]).to_vec();
    let mut incident = vec![(0_usize, 0_u8); total];
    for (face_idx, face) in faces.iter().enumerate() {
        for (slot, &lv) in face.local_corners.iter().enumerate() {
            if let Some(pos) = cursor.get_mut(lv) {
                if let Some(dst) = incident.get_mut(*pos) {
                    *dst = (face_idx, slot as u8);
                }
                *pos += 1;
            }
        }
    }
    (offsets, incident)
}

fn grow_smooth_cluster(
    seed: usize,
    seed_color: FillShaderFeatureMetadata,
    ignore_color_seam: bool,
    inc: &[(usize, u8)],
    faces: &[FaceGeom],
    visited: &mut [bool],
    cluster: &mut Vec<usize>,
) {
    if let Some(flag) = visited.get_mut(seed) {
        *flag = true;
    }
    cluster.clear();
    cluster.push(seed);
    let mut scan = 0_usize;
    while scan < cluster.len() {
        let Some(&cur_idx) = cluster.get(scan) else {
            break;
        };
        scan += 1;
        let Some(cur_normal) = inc
            .get(cur_idx)
            .and_then(|&(fi, _)| faces.get(fi))
            .map(|f| f.unit_normal)
        else {
            continue;
        };
        for cand in 0..inc.len() {
            if visited.get(cand).copied().unwrap_or(true) {
                continue;
            }
            let Some(cand_face) = inc.get(cand).and_then(|&(fi, _)| faces.get(fi)) else {
                continue;
            };
            if !ignore_color_seam && cand_face.color != seed_color {
                continue;
            }
            let dot = cur_normal[0] * cand_face.unit_normal[0]
                + cur_normal[1] * cand_face.unit_normal[1]
                + cur_normal[2] * cand_face.unit_normal[2];
            if dot >= CREASE_ANGLE_COS {
                if let Some(flag) = visited.get_mut(cand) {
                    *flag = true;
                }
                cluster.push(cand);
            }
        }
    }
}

fn average_cluster_normal(
    cluster: &[usize],
    inc: &[(usize, u8)],
    faces: &[FaceGeom],
    fallback: [f32; 3],
) -> [f32; 3] {
    let mut sum = [0.0_f64; 3];
    for &idx in cluster {
        if let Some(face) = inc.get(idx).and_then(|&(fi, _)| faces.get(fi)) {
            sum[0] += face.area_normal[0];
            sum[1] += face.area_normal[1];
            sum[2] += face.area_normal[2];
        }
    }
    let len = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt();
    if len.is_finite() && len > 1e-12 {
        [
            (sum[0] / len) as f32,
            (sum[1] / len) as f32,
            (sum[2] / len) as f32,
        ]
    } else {
        fallback
    }
}

fn split_vertex_clusters(
    (pos, elev, vert_color_override): ([f32; 2], f32, Option<FillShaderFeatureMetadata>),
    inc: &[(usize, u8)],
    faces: &[FaceGeom],
    (visited, cluster): (&mut Vec<bool>, &mut Vec<usize>),
    corner_out: &mut [[u32; 3]],
    out: &mut MeshBuildBuffers,
) {
    visited.clear();
    visited.resize(inc.len(), false);

    for seed in 0..inc.len() {
        if visited.get(seed).copied().unwrap_or(true) {
            continue;
        }
        let Some(seed_face) = inc.get(seed).and_then(|&(fi, _)| faces.get(fi)) else {
            continue;
        };
        let seed_color = seed_face.color;
        grow_smooth_cluster(
            seed,
            seed_color,
            vert_color_override.is_some(),
            inc,
            faces,
            visited,
            cluster,
        );
        let normal = average_cluster_normal(cluster, inc, faces, seed_face.unit_normal);
        let Ok(out_v_idx) = u32::try_from(out.vertices.len()) else {
            return;
        };
        out.vertices.push(MeshVertex::new(pos, elev, normal));
        out.vertex_colors
            .push(vert_color_override.unwrap_or(seed_color));
        for &idx in cluster.iter() {
            if let Some(&(face_idx, slot)) = inc.get(idx)
                && let Some(corners) = corner_out.get_mut(face_idx)
                && let Some(dst) = corners.get_mut(usize::from(slot))
            {
                *dst = out_v_idx;
            }
        }
    }
}
