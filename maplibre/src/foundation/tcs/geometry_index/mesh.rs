//! Tile-local 3D triangle mesh storage for spatial indexing and screen-space picking.

use std::sync::Arc;

use geo_types::Point;
use rstar::AABB;

use super::{ExactGeometry, FeatureMeta, IndexedGeometry};

/// Wire kind tag for an `Absolute` (MSL) 3D triangle mesh in [`super::wire::WireTileIndex`].
pub(super) const KIND_MESH_ABSOLUTE: u8 = 3;
/// Wire kind tag for a `Ground`-relative 3D triangle mesh in [`super::wire::WireTileIndex`].
pub(super) const KIND_MESH_GROUND: u8 = 4;

/// Compact tile-local 3D landmark mesh stored inside [`ExactGeometry::Mesh`].
#[derive(Debug, Clone, PartialEq)]
pub struct IndexedMesh {
    /// Tile-local `(x, y)` coordinates on the canonical 4096 grid and `z` elevation in metres.
    pub vertices: Arc<[[f32; 3]]>,
    /// Local 0-based triangle corner indices into [`Self::vertices`].
    pub triangles: Arc<[[u32; 3]]>,
    /// Exact `(x, y)` bounding-box midpoint on the canonical 4096 grid for rigid-body DEM grounding.
    pub bbox_center: [f32; 2],
    /// Vertical `[min_z, max_z]` elevation bounds in metres before terrain offsetting.
    pub z_bounds: [f32; 2],
    /// Whether `z = 0` is anchored to terrain elevation at [`Self::bbox_center`] (`Ground` mode).
    pub ground_relative: bool,
}

impl IndexedMesh {
    /// Builds a validated [`IndexedMesh`] and computes its `[min_z, max_z]` elevation range.
    pub fn new(
        vertices: Vec<[f32; 3]>,
        triangles: Vec<[u32; 3]>,
        bbox_center: [f32; 2],
        ground_relative: bool,
    ) -> Option<Self> {
        if vertices.is_empty() || triangles.is_empty() {
            return None;
        }
        let mut min_z = f32::INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        for &[x, y, z] in &vertices {
            if !(x.is_finite() && y.is_finite() && z.is_finite()) {
                return None;
            }
            min_z = min_z.min(z);
            max_z = max_z.max(z);
        }
        let v_len = vertices.len() as u32;
        if triangles
            .iter()
            .any(|&[a, b, c]| a >= v_len || b >= v_len || c >= v_len)
        {
            return None;
        }
        Some(Self {
            vertices: Arc::from(vertices),
            triangles: Arc::from(triangles),
            bbox_center,
            z_bounds: [min_z, max_z],
            ground_relative,
        })
    }

    /// Returns finite 2D `[min_x, min_y]` and `[max_x, max_y]` bounds across all vertices.
    pub fn xy_bounds(&self) -> Option<([f64; 2], [f64; 2])> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &[x, y, _] in self.vertices.iter() {
            let (xf, yf) = (f64::from(x), f64::from(y));
            min_x = min_x.min(xf);
            min_y = min_y.min(yf);
            max_x = max_x.max(xf);
            max_y = max_y.max(yf);
        }
        if min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite() {
            Some(([min_x, min_y], [max_x, max_y]))
        } else {
            None
        }
    }

    /// Approximate heap bytes owned by this mesh's vertex and triangle arrays.
    pub(super) fn geometry_bytes(&self) -> usize {
        self.vertices.len() * std::mem::size_of::<[f32; 3]>()
            + self.triangles.len() * std::mem::size_of::<[u32; 3]>()
    }

    /// Rescales `(x, y)` coordinates into a child tile while preserving elevations in metres.
    pub(super) fn rescaled(&self, scale: f64, offset: [f64; 2]) -> Self {
        let vertices: Vec<[f32; 3]> = self
            .vertices
            .iter()
            .map(|&[x, y, z]| {
                [
                    (f64::from(x) * scale - offset[0]) as f32,
                    (f64::from(y) * scale - offset[1]) as f32,
                    z,
                ]
            })
            .collect();
        let bbox_center = [
            (f64::from(self.bbox_center[0]) * scale - offset[0]) as f32,
            (f64::from(self.bbox_center[1]) * scale - offset[1]) as f32,
        ];
        Self {
            vertices: Arc::from(vertices),
            triangles: Arc::clone(&self.triangles),
            bbox_center,
            z_bounds: self.z_bounds,
            ground_relative: self.ground_relative,
        }
    }

    /// Approximate 2D Euclidean distance from `(px, py)` to this mesh's 2D bounding box.
    pub(super) fn distance_2d(&self, px: f64, py: f64) -> f64 {
        let Some(([min_x, min_y], [max_x, max_y])) = self.xy_bounds() else {
            return f64::INFINITY;
        };
        let dx = if px < min_x {
            min_x - px
        } else if px > max_x {
            px - max_x
        } else {
            0.0
        };
        let dy = if py < min_y {
            min_y - py
        } else if py > max_y {
            py - max_y
        } else {
            0.0
        };
        dx.hypot(dy)
    }
}

impl IndexedGeometry<f64> {
    /// Builds an indexed 3D triangle mesh part when its vertices have finite 2D bounds.
    pub fn from_mesh(mesh: IndexedMesh, meta: FeatureMeta) -> Option<Self> {
        let (min, max) = mesh.xy_bounds()?;
        Some(Self {
            exact: ExactGeometry::Mesh(mesh),
            bounds: AABB::from_corners(Point::from(min), Point::from(max)),
            properties: meta.properties,
            source_layer: meta.source_layer,
            id: meta.id,
            feature_index: meta.feature_index,
        })
    }
}

/// Packs `mesh` into `xy` (`2 * V + 1` f64 pairs) and `ring_ends` (`3 * T` u32 indices).
pub(super) fn push_mesh_wire(
    mesh: &IndexedMesh,
    xy: &mut Vec<f64>,
    ring_ends: &mut Vec<u32>,
) -> (u8, u32, u32) {
    let v_count = mesh.vertices.len() as u32;
    for &[x, y, _] in mesh.vertices.iter() {
        xy.push(f64::from(x));
        xy.push(f64::from(y));
    }
    for &[_, _, z] in mesh.vertices.iter() {
        xy.push(f64::from(z));
        xy.push(0.0);
    }
    xy.push(f64::from(mesh.bbox_center[0]));
    xy.push(f64::from(mesh.bbox_center[1]));
    for &[a, b, c] in mesh.triangles.iter() {
        ring_ends.push(a);
        ring_ends.push(b);
        ring_ends.push(c);
    }
    let kind = if mesh.ground_relative {
        KIND_MESH_GROUND
    } else {
        KIND_MESH_ABSOLUTE
    };
    let ring_count = (mesh.triangles.len() * 3) as u32;
    let coord_count = v_count.saturating_mul(2).saturating_add(1);
    (kind, ring_count, coord_count)
}

/// Decodes a wire-packed 3D mesh from `xy` and `ring_ends`.
pub(super) fn decode_mesh_wire(
    xy: &[f64],
    ring_ends: &[u32],
    (coord_start, coord_count): (usize, usize),
    (ring_start, ring_count): (usize, usize),
    ground_relative: bool,
    meta: FeatureMeta,
) -> Option<IndexedGeometry<f64>> {
    if coord_count < 3 || !(coord_count - 1).is_multiple_of(2) || !ring_count.is_multiple_of(3) {
        return None;
    }
    let v_count = (coord_count - 1) / 2;
    let xy_start = coord_start.checked_mul(2)?;
    let xy_end = coord_start.checked_add(coord_count)?.checked_mul(2)?;
    let pairs = xy.get(xy_start..xy_end)?;
    let mut vertices = Vec::with_capacity(v_count);
    for i in 0..v_count {
        let x = *pairs.get(2 * i)? as f32;
        let y = *pairs.get(2 * i + 1)? as f32;
        let z = *pairs.get(2 * (v_count + i))? as f32;
        vertices.push([x, y, z]);
    }
    let cx = *pairs.get(4 * v_count)? as f32;
    let cy = *pairs.get(4 * v_count + 1)? as f32;
    let idx_end = ring_start.checked_add(ring_count)?;
    let idx_slice = ring_ends.get(ring_start..idx_end)?;
    let triangles: Vec<[u32; 3]> = idx_slice.as_chunks::<3>().0.to_vec();
    let mesh = IndexedMesh::new(vertices, triangles, [cx, cy], ground_relative)?;
    IndexedGeometry::from_mesh(mesh, meta)
}

#[cfg(test)]
mod tests {
    use rstar::RTree;

    use super::{
        super::{wire::WireTileIndex, TileIndex},
        *,
    };
    use crate::style::expression::{FeatureProperties, Value};

    fn meta(name: &str, id: u64) -> FeatureMeta {
        let mut props = FeatureProperties::default();
        props.insert("name".into(), Value::String(name.into()));
        FeatureMeta {
            properties: Arc::new(props),
            source_layer: Arc::from("landmarks"),
            id: Some(id),
            feature_index: id as u32,
        }
    }

    #[test]
    fn wire_tile_index_roundtrips_absolute_and_ground_meshes() {
        let abs_mesh = IndexedMesh::new(
            vec![[10.0, 20.0, 5.0], [30.0, 20.0, 5.0], [20.0, 40.0, 45.0]],
            vec![[0, 1, 2]],
            [20.0, 30.0],
            false,
        )
        .expect("absolute mesh");
        let ground_mesh = IndexedMesh::new(
            vec![
                [-100.0, 50.0, -3.5],
                [200.0, 50.0, -3.5],
                [50.0, 250.0, 80.0],
            ],
            vec![[0, 1, 2], [2, 1, 0]],
            [50.0, 150.0],
            true,
        )
        .expect("ground mesh");

        let index = TileIndex::Spatial {
            tree: RTree::bulk_load(vec![
                IndexedGeometry::from_mesh(abs_mesh.clone(), meta("tower", 1)).expect("abs"),
                IndexedGeometry::from_mesh(ground_mesh.clone(), meta("bridge", 2)).expect("ground"),
            ]),
        };
        let wire = WireTileIndex::from_tile_index(&index);
        let decoded = wire.into_tile_index();
        let TileIndex::Spatial { tree } = decoded else {
            panic!("expected spatial tile index");
        };
        let mut meshes = Vec::new();
        for geom in tree.iter() {
            if let ExactGeometry::Mesh(m) = &geom.exact {
                meshes.push((geom.id, m.clone()));
            }
        }
        meshes.sort_by_key(|(id, _)| *id);
        assert_eq!(meshes.len(), 2);
        assert_eq!(meshes[0], (Some(1), abs_mesh));
        assert_eq!(meshes[1], (Some(2), ground_mesh));
    }

    #[test]
    fn rescaled_mesh_scales_xy_and_preserves_z() {
        let mesh = IndexedMesh::new(
            vec![
                [2048.0, 2048.0, 12.5],
                [4096.0, 2048.0, 42.0],
                [3072.0, 4096.0, 99.0],
            ],
            vec![[0, 1, 2]],
            [3072.0, 3072.0],
            true,
        )
        .expect("mesh");
        let child = mesh.rescaled(2.0, [4096.0, 4096.0]);
        assert_eq!(child.vertices[0], [0.0, 0.0, 12.5]);
        assert_eq!(child.vertices[1], [4096.0, 0.0, 42.0]);
        assert_eq!(child.bbox_center, [2048.0, 2048.0]);
        assert!(child.ground_relative);
        assert_eq!(child.z_bounds, [12.5, 99.0]);
    }
}
