//! Feature filters of style layers: the legacy filter syntax and expression filters, lowered
//! into one boolean [`Expression`] and evaluated per feature.
//!
//! Legacy filters name a property directly (`["==", "level", "low"]`) while expression filters
//! read it through an operand (`["==", ["get", "level"], "low"]`). Both forms compare typed
//! values, so a number never equals its string spelling and a missing property is unequal to
//! everything. A filter the engine cannot parse is an error rather than a filter that quietly
//! admits or drops features.

use serde_json::Value as Json;
use thiserror::Error;

use crate::style::expression::{
    EvaluationContext, Expression, FeatureProperties, ParseError, Value,
};

/// Why a filter cannot be evaluated.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FilterError {
    /// The filter is not a valid boolean expression.
    #[error("invalid filter: {source}")]
    Invalid {
        /// What the expression engine rejected.
        #[source]
        source: ParseError,
    },
    /// The filter is neither an array nor a boolean.
    #[error("filter must be an array or a boolean, found {found}")]
    NotAFilter {
        /// The kind of JSON value found instead.
        found: String,
    },
}

/// The geometry kind a filter can test with `$type` or `["geometry-type"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GeometryType {
    /// Points and multi-points.
    Point,
    /// Lines and multi-lines.
    LineString,
    /// Polygons and multi-polygons.
    Polygon,
    /// 3D triangle meshes (MLT v2 `Meshes` layout).
    Mesh,
    /// A geometry the source did not classify.
    #[default]
    Unknown,
}

impl GeometryType {
    /// The geometry kind of an MVT feature type code.
    pub fn from_mvt(kind: i32) -> Self {
        match kind {
            1 => Self::Point,
            2 => Self::LineString,
            3 => Self::Polygon,
            _ => Self::Unknown,
        }
    }

    /// The geometry kind of a GeoJSON geometry type name.
    pub fn from_geojson(name: &str) -> Self {
        match name {
            "Point" | "MultiPoint" => Self::Point,
            "LineString" | "MultiLineString" => Self::LineString,
            "Polygon" | "MultiPolygon" => Self::Polygon,
            _ => Self::Unknown,
        }
    }

    /// The name `["geometry-type"]` evaluates to.
    pub fn name(self) -> &'static str {
        match self {
            Self::Point => "Point",
            Self::LineString => "LineString",
            Self::Polygon => "Polygon",
            Self::Mesh => "Mesh",
            Self::Unknown => "Unknown",
        }
    }
}

/// What a filter can observe about one feature.
pub struct FeatureContext<'a> {
    /// The feature's typed properties.
    pub properties: &'a FeatureProperties,
    /// The feature's geometry kind.
    pub geometry_type: GeometryType,
    /// The feature's id, when the source assigned one.
    pub id: Option<Value>,
    /// Zoom of the tile being processed, which is what GL JS hands to filters.
    pub zoom: f64,
}

/// A layer filter, parsed once.
#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    expression: Expression,
}

/// Whether a filter, at any depth, reads `feature-state`, which a tile's features cannot
/// answer when the filter runs.
fn reads_feature_state(value: &Json) -> bool {
    match value {
        Json::Array(items) => {
            items.first().and_then(Json::as_str) == Some("feature-state")
                || items.iter().any(reads_feature_state)
        }
        _ => false,
    }
}

impl Filter {
    /// Parses a layer's `filter` value; `null` and an empty array pass every feature.
    pub fn parse(value: &Json) -> Result<Self, FilterError> {
        let expression = match value {
            Json::Null => Expression::Literal(Value::Bool(true)),
            Json::Array(items) if items.is_empty() => Expression::Literal(Value::Bool(true)),
            Json::Array(_) if reads_feature_state(value) => {
                return Err(FilterError::Invalid {
                    source: ParseError {
                        key: String::new(),
                        message: "\"feature-state\" is not allowed in a filter".to_owned(),
                    },
                })
            }
            Json::Bool(_) | Json::Array(_) => crate::style::expression::parse_filter(value)
                .map_err(|source| FilterError::Invalid { source })?,
            other => {
                return Err(FilterError::NotAFilter {
                    found: kind_name(other).to_string(),
                })
            }
        };
        Ok(Self { expression })
    }

    /// Whether the feature passes the filter; a filter that fails to evaluate drops the
    /// feature, as GL JS does.
    pub fn evaluate(&self, feature: &FeatureContext) -> bool {
        self.evaluate_with_camera(feature, 0.0, 0.0)
    }

    /// Evaluates the filter with explicit camera `pitch_deg` and `bearing_deg` in degrees.
    pub fn evaluate_with_camera(
        &self,
        feature: &FeatureContext,
        pitch_deg: f64,
        bearing_deg: f64,
    ) -> bool {
        let bearing = if bearing_deg.is_finite() {
            let wrapped = (bearing_deg + 180.0).rem_euclid(360.0) - 180.0;
            if wrapped <= -180.0 {
                wrapped + 360.0
            } else {
                wrapped
            }
        } else {
            0.0
        };
        let pitch = if pitch_deg.is_finite() {
            pitch_deg
        } else {
            0.0
        };
        let context = EvaluationContext {
            zoom: feature.zoom,
            pitch,
            bearing,
            properties: Some(feature.properties),
            geometry_type: Some(feature.geometry_type.name()),
            id: feature.id.as_ref(),
            ..EvaluationContext::default()
        };
        self.expression
            .evaluate(&context)
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    /// Whether this filter references `["pitch"]` or `["bearing"]`.
    pub fn uses_camera_orientation(&self) -> bool {
        self.expression.uses_camera_orientation()
    }

    /// The boolean expression the filter evaluates.
    pub fn expression(&self) -> &Expression {
        &self.expression
    }
}

fn kind_name(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}

/// Typed properties from a GeoJSON `properties` object.
pub fn properties_from_json(properties: Option<&Json>) -> FeatureProperties {
    properties
        .and_then(Json::as_object)
        .map(|object| {
            object
                .iter()
                .map(|(key, value)| (key.clone(), Value::from_json(value)))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
