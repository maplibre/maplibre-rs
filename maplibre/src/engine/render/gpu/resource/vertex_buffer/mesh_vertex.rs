//! Compact 16-byte GPU vertex format (`MeshVertex`) for MLT v2 3D landmark triangle meshes.
//!
//! Stores full-precision `f32` tile-local `(x, y)` (so unclipped cross-tile landmarks never
//! saturate `i16` bounds), `f32` elevation in metres (supporting negative foundations below
//! `z = 0`), and a 4-byte octahedral `Snorm16x2` 3D unit normal in `ExtrusionLight` map axes
//! `(x_east, y_south, z_up)`.

use bytemuck_derive::{Pod, Zeroable};

use super::gpu_vertex::PoolVertex;

/// 16-byte GPU-resident vertex for 3D landmark meshes stored in `MeshBufferPool`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct MeshVertex {
    /// Unclipped tile-local `(x, y)` on the renderer's 4096-unit grid.
    pub position: [f32; 2],
    /// Vertex elevation in metres (MSL for `Absolute`, or `base_z + ground_m` for `Ground`).
    pub elevation: f32,
    /// Octahedral-encoded 3D unit normal (`Snorm16x2`) in map axes `(x_east, y_south, z_up)`.
    pub normal_oct: [i16; 2],
}

impl MeshVertex {
    /// Builds a [`MeshVertex`] from tile-local `position`, `elevation` in metres, and a 3D normal.
    #[inline]
    pub fn new(position: [f32; 2], elevation: f32, normal: [f32; 3]) -> Self {
        Self {
            position,
            elevation,
            normal_oct: encode_octahedral_normal(normal),
        }
    }

    /// Returns a copy of this vertex with `elevation` translated vertically by `delta_meters`.
    #[inline]
    pub fn with_elevation_offset(self, delta_meters: f32) -> Self {
        Self {
            elevation: self.elevation + delta_meters,
            ..self
        }
    }
}

impl PoolVertex for MeshVertex {
    type Gpu = Self;

    #[inline]
    fn encode_vertices<'a>(
        _layer_type: &str,
        src: &'a [Self],
        _scratch: &'a mut Vec<Self::Gpu>,
    ) -> &'a [Self::Gpu] {
        src
    }
}

/// Encodes a 3D normal vector into octahedral `Snorm16x2` (`[-32767, 32767]`).
/// Non-finite or zero-length normals default to straight up `[0.0, 0.0, 1.0]`.
#[inline]
pub fn encode_octahedral_normal(normal: [f32; 3]) -> [i16; 2] {
    let len_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    let [nx, ny, nz] = if len_sq.is_finite() && len_sq > 1e-20 {
        let inv = len_sq.sqrt().recip();
        [normal[0] * inv, normal[1] * inv, normal[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    };
    let l1 = nx.abs() + ny.abs() + nz.abs();
    let (mut ox, mut oy) = (nx / l1, ny / l1);
    if nz < 0.0 {
        let prev_x = ox;
        let prev_y = oy;
        ox = (1.0 - prev_y.abs()) * sign_not_zero(prev_x);
        oy = (1.0 - prev_x.abs()) * sign_not_zero(prev_y);
    }
    [
        (ox.clamp(-1.0, 1.0) * 32767.0).round() as i16,
        (oy.clamp(-1.0, 1.0) * 32767.0).round() as i16,
    ]
}

/// Decodes an octahedral `Snorm16x2` normal back into a unit 3D vector (matching WGSL decoding).
#[inline]
pub fn decode_octahedral_normal(oct: [i16; 2]) -> [f32; 3] {
    let ox = (f32::from(oct[0]) / 32767.0).clamp(-1.0, 1.0);
    let oy = (f32::from(oct[1]) / 32767.0).clamp(-1.0, 1.0);
    let mut nz = 1.0 - ox.abs() - oy.abs();
    let (mut nx, mut ny) = (ox, oy);
    if nz < 0.0 {
        let prev_x = nx;
        let prev_y = ny;
        nx = (1.0 - prev_y.abs()) * sign_not_zero(prev_x);
        ny = (1.0 - prev_x.abs()) * sign_not_zero(prev_y);
    }
    let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-12);
    nz /= len;
    [nx / len, ny / len, nz]
}

#[inline]
fn sign_not_zero(v: f32) -> f32 {
    if v >= 0.0 {
        1.0
    } else {
        -1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_vertex_layout_is_16_bytes() {
        assert_eq!(std::mem::size_of::<MeshVertex>(), 16);
        assert_eq!(std::mem::align_of::<MeshVertex>(), 4);
    }

    #[test]
    fn octahedral_normal_roundtrips_cardinal_and_diagonal_directions() {
        let samples = [
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.577_350_26, 0.577_350_26, 0.577_350_26],
            [-0.577_350_26, 0.577_350_26, -0.577_350_26],
        ];
        for n in samples {
            let decoded = decode_octahedral_normal(encode_octahedral_normal(n));
            let dot = n[0] * decoded[0] + n[1] * decoded[1] + n[2] * decoded[2];
            assert!(
                dot > 0.9999,
                "normal {n:?} decoded to {decoded:?} (dot={dot})"
            );
        }
    }

    #[test]
    fn degenerate_normals_default_to_up() {
        let decoded = decode_octahedral_normal(encode_octahedral_normal([0.0, 0.0, 0.0]));
        assert!((decoded[2] - 1.0).abs() < 1e-4);
        let nan_decoded = decode_octahedral_normal(encode_octahedral_normal([f32::NAN, 0.0, 1.0]));
        assert!((nan_decoded[2] - 1.0).abs() < 1e-4);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn prop_octahedral_normal_roundtrip_error_below_two_thousandths(
            theta in -std::f32::consts::PI..=std::f32::consts::PI,
            z in -1.0_f32..=1.0_f32,
        ) {
            let r = (1.0 - z * z).max(0.0).sqrt();
            let input = [r * theta.cos(), r * theta.sin(), z];
            let encoded = encode_octahedral_normal(input);
            let decoded = decode_octahedral_normal(encoded);
            let err_sq = (input[0] - decoded[0]).powi(2)
                + (input[1] - decoded[1]).powi(2)
                + (input[2] - decoded[2]).powi(2);
            prop_assert!(decoded.iter().all(|c| c.is_finite()));
            prop_assert!(err_sq.sqrt() < 0.002, "in={input:?} out={decoded:?} err={}", err_sq.sqrt());
        }
    }
}
