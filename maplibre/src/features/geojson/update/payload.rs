//! A `setData` payload handed over as bytes: a URL when it came as a string that is not a
//! JSON document, the parsed document otherwise.

use std::sync::Arc;

use serde_json::Value;

use super::{GeoJsonData, SourceUpdateError};
use crate::features::geojson::index::GeoJsonError;

pub(super) fn parse_geojson_bytes_payload(
    source_name: &str,
    bytes: &[u8],
    was_string: bool,
) -> Result<GeoJsonData, SourceUpdateError> {
    if was_string {
        let trimmed = bytes.trim_ascii_start();
        if !trimmed.starts_with(b"{") && !trimmed.starts_with(b"[") {
            let url = std::str::from_utf8(bytes).map_err(|_| {
                let err = serde_json::from_slice::<Value>(b"\xff")
                    .err()
                    .unwrap_or_else(|| serde::de::Error::custom("invalid UTF-8"));
                SourceUpdateError::Invalid {
                    source_name: source_name.to_owned(),
                    source: GeoJsonError::Json(err),
                }
            })?;
            return Ok(GeoJsonData::Url(url.to_owned()));
        }
    }
    let value =
        serde_json::from_slice::<Value>(bytes).map_err(|err| SourceUpdateError::Invalid {
            source_name: source_name.to_owned(),
            source: GeoJsonError::Json(err),
        })?;
    Ok(GeoJsonData::Inline(Arc::new(value)))
}
