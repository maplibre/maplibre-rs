//! Rigid-body terrain DEM elevation for `MeshHeightMode::Ground` landmark meshes.

use crate::{
    coords::{WorldTileCoords, EXTENT},
    io::vector_tile::MeshHeightMode,
    mesh::AvailableMeshLayerBucket,
    render::shaders::MeshVertex,
    terrain::dem_lookup::DemLookup,
};

/// Samples ground elevation in metres at tile-local `point` on `coords`, returning `0.0` when
/// terrain is absent or the DEM tile covering `point` is not yet loaded.
#[inline]
pub(crate) fn sample_tile_ground_meters(
    coords: WorldTileCoords,
    point: [f32; 2],
    lookup: Option<&DemLookup<'_>>,
) -> f32 {
    let Some(lookup) = lookup else {
        return 0.0;
    };
    let tiles = 2_f64.powi(i32::from(u8::from(coords.z)));
    let mx = (f64::from(coords.x) + f64::from(point[0]) / EXTENT) / tiles;
    let my = (f64::from(coords.y) + f64::from(point[1]) / EXTENT) / tiles;
    let sampled = lookup.finest(mx, my).unwrap_or(0.0);
    if sampled.is_finite() {
        sampled as f32
    } else {
        0.0
    }
}

/// Applies pre-sampled per-feature ground offsets into `out` without altering normals or geometry
/// proportions.
pub(crate) fn apply_ground_offsets_into(
    bucket: &AvailableMeshLayerBucket,
    offsets: Option<&[f32]>,
    out: &mut Vec<MeshVertex>,
) {
    out.clear();
    out.extend_from_slice(&bucket.buffer.vertices);
    let Some(offsets) = offsets.filter(|_| bucket.height_mode == MeshHeightMode::Ground) else {
        return;
    };
    for (idx, span) in bucket.features.iter().enumerate() {
        let ground_m = offsets.get(idx).copied().unwrap_or(0.0);
        if ground_m == 0.0 {
            continue;
        }
        let start = span.vertex_range.start as usize;
        let end = (span.vertex_range.end as usize).min(out.len());
        if let Some(slice) = out.get_mut(start..end) {
            for vertex in slice {
                *vertex = vertex.with_elevation_offset(ground_m);
            }
        }
    }
}

#[cfg(test)]
/// Applies rigid-body per-feature ground offsets directly from `lookup` into `out`.
pub(crate) fn elevate_ground_vertices_into(
    bucket: &AvailableMeshLayerBucket,
    lookup: Option<&DemLookup<'_>>,
    out: &mut Vec<MeshVertex>,
) {
    let offsets: Option<Vec<f32>> = lookup.map(|lookup| {
        bucket
            .features
            .iter()
            .map(|span| sample_tile_ground_meters(bucket.coords, span.bbox_center, Some(lookup)))
            .collect()
    });
    apply_ground_offsets_into(bucket, offsets.as_deref(), out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        coords::ZoomLevel,
        mesh::MeshFeatureSpan,
        render::resource::OverAlignedVertexBuffer,
        style::{
            source::{DemEncoding, RasterDemSource, Source},
            terrain::TerrainSpecification,
            Style,
        },
        tcs::tiles::Tiles,
        terrain::{source::dem_source, DemTile, DemTileComponent, LoadedDem},
    };

    fn flat_dem(elevation_m: f32, unpack: [f64; 4]) -> DemTile {
        let encoded = (elevation_m + 32768.0).clamp(0.0, 65535.99);
        let r = (encoded / 256.0).floor() as u8;
        let rem = encoded - f32::from(r) * 256.0;
        let g = rem.floor() as u8;
        let b = ((rem - f32::from(g)) * 256.0).round().clamp(0.0, 255.0) as u8;
        let dim = 4_u32;
        let stride = dim + 4;
        let mut rgba = Vec::with_capacity((stride * stride * 4) as usize);
        for _ in 0..(stride * stride) {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        DemTile::from_raw_parts(
            dim,
            stride,
            rgba,
            unpack,
            f64::from(elevation_m),
            f64::from(elevation_m),
        )
        .expect("flat dem")
    }

    #[test]
    fn ground_mode_shifts_entire_feature_rigidly_including_negative_foundation() {
        let mut style = Style::default();
        style.sources.insert(
            "dem".to_owned(),
            Source::RasterDem(RasterDemSource {
                tiles: Some(vec!["https://example.com/{z}/{x}/{y}.png".to_owned()]),
                tile_size: Some(256),
                encoding: Some(DemEncoding::Terrarium),
                minzoom: Some(0),
                maxzoom: Some(14),
                ..Default::default()
            }),
        );
        style.terrain = Some(TerrainSpecification {
            source: "dem".to_owned(),
            exaggeration: 1.0,
        });
        let dem_src = dem_source(&style).expect("dem source");
        let coords = WorldTileCoords {
            x: 0,
            y: 0,
            z: ZoomLevel::new(0),
        };
        let mut tiles = Tiles::default();
        tiles
            .spawn_mut(coords)
            .expect("spawn")
            .insert(DemTileComponent::Loaded(LoadedDem::new(flat_dem(
                120.0,
                dem_src.unpack,
            ))));
        let lookup = DemLookup::build(&tiles, &dem_src);

        let v0 = MeshVertex::new([1024.0, 1024.0], -5.0, [0.0, 0.0, 1.0]);
        let v1 = MeshVertex::new([2048.0, 1024.0], 25.0, [0.0, 0.0, 1.0]);
        let v2 = MeshVertex::new([1536.0, 2048.0], 0.0, [0.0, 0.0, 1.0]);
        let bucket = AvailableMeshLayerBucket {
            coords,
            source_layer: "landmarks".to_owned(),
            style_layer_id: "landmarks-3d".to_owned(),
            height_mode: MeshHeightMode::Ground,
            buffer: OverAlignedVertexBuffer::from_vecs(vec![v0, v1, v2], vec![0, 1, 2], 3),
            vertex_colors: vec![],
            features: vec![MeshFeatureSpan {
                bbox_center: [1536.0, 1536.0],
                vertex_range: 0..3,
                index_range: 0..3,
            }],
            cpu_released: false,
        };

        let mut elevated = Vec::new();
        elevate_ground_vertices_into(&bucket, Some(&lookup), &mut elevated);
        assert!((elevated[0].elevation - 115.0).abs() < 0.25);
        assert!((elevated[1].elevation - 145.0).abs() < 0.25);
        assert!((elevated[2].elevation - 120.0).abs() < 0.25);
        assert_eq!(elevated[0].normal_oct, v0.normal_oct);
    }
}
