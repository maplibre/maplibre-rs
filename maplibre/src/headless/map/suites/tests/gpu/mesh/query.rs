//! End-to-end 3D picking tests via `query_rendered_features` on MLT v2 landmark meshes.

use geo_types::{Geometry, MultiPoint, Point};
use mlt_core::{HeightMode, PropKind, PropValue, TileLayer, ZAxis, ZStep};

use super::fixtures::{
    base_mesh_style, build_mesh_map, mlt_v2_cfg, tile_point_lat_lon, tile_z15, MeshMapSpec,
};
use crate::sdf::query::{QueryGeometry, QueryOptions};

#[test]
fn query_rendered_features_picks_mlt_mesh_and_orders_tallest_first() {
    futures::executor::block_on(async {
        let coords = tile_z15();
        let mut builder = TileLayer::builder("landmarks", 4096).expect("builder");
        builder
            .set_meshes(ZAxis {
                step: ZStep::new(0).expect("1m"),
                mode: HeightMode::Absolute,
            })
            .expect("meshes");
        let name_col = builder.add_property("name", PropKind::Str).expect("name");
        for (id, name, z_top) in [(1_u64, "plaza", 10_i32), (2_u64, "tower", 50_i32)] {
            let mut f = builder.feature(Geometry::MultiPoint(MultiPoint::new(vec![
                Point::new(1940, 2156),
                Point::new(2156, 2156),
                Point::new(2156, 1940),
                Point::new(1940, 1940),
            ])));
            f.id(Some(id))
                .property(name_col, PropValue::Str(Some(name.into())))
                .expect("prop")
                .z(vec![z_top, z_top, z_top, z_top])
                .expect("z")
                .triangles(vec![[0, 1, 2], [0, 2, 3]])
                .expect("tris");
            f.finish().expect("finish");
        }
        let bytes = builder
            .finish()
            .encode(mlt_v2_cfg())
            .expect("encode")
            .into_boxed_slice();

        let style = base_mesh_style(
            false,
            false,
            "#080808",
            serde_json::json!({"mesh-color": "#00aaff"}),
        );
        let map = build_mesh_map(MeshMapSpec {
            style,
            coords,
            center: tile_point_lat_lon(coords, 2048.0, 2048.0),
            zoom: 15.0,
            pitch: 0.0,
            tile_bytes: bytes,
            dem_pixel: None,
        })
        .await;
        let hits = map
            .query_rendered_features(QueryGeometry::Point([32.0, 32.0]), &QueryOptions::default())
            .expect("query point");
        assert_eq!(
            hits.len(),
            2,
            "expected both stacked mesh landmarks, got {hits:?}"
        );
        assert_eq!(hits[0].geometry_type, "Mesh");
        assert_eq!(
            hits[0].properties.get("name"),
            Some(&serde_json::json!("tower"))
        );
        assert_eq!(
            hits[1].properties.get("name"),
            Some(&serde_json::json!("plaza"))
        );

        let misses = map
            .query_rendered_features(QueryGeometry::Point([1.0, 1.0]), &QueryOptions::default())
            .expect("query corner");
        assert!(
            misses.is_empty(),
            "corner pixel must miss landmark meshes: {misses:?}"
        );
    });
}
