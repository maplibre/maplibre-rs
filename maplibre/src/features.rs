//! Scene features and host interactions: background, heatmap, GeoJSON, input, and benchmarks.

pub mod background;
pub mod benchmarking;
#[cfg(feature = "geojson")]
pub mod geojson;
pub mod heatmap;
pub mod input;
