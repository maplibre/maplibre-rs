//! Queries the screen bounds of symbols accepted by the latest placement pass.
use serde::Serialize;

use crate::{
    coords::WorldTileCoords,
    sdf::SymbolLayersDataComponent,
    style::{
        expression::Value,
        filter::{FeatureContext, Filter, FilterError, GeometryType},
        Style,
    },
    tcs::world::World,
};

#[derive(Default, Debug)]
pub(crate) struct PlacedSymbols(pub(crate) Vec<PlacedSymbol>);

/// The map's bearing when the symbols were placed, in radians, which decides the order of
/// labels drawn by their height on the screen.
#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct PlacementBearing(pub(crate) f64);

/// The map's pitch when the symbols were placed, in radians.
#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct PlacementPitch(pub(crate) f64);

#[derive(Clone, Debug)]
pub(crate) struct PlacedSymbol {
    pub(crate) coords: WorldTileCoords,
    pub(crate) layer: String,
    pub(crate) feature: usize,
    pub(crate) rectangles: [Option<[f64; 4]>; 2],
    /// One box per glyph of a text that follows a line; empty for other labels, whose text
    /// is the first rectangle.
    pub(crate) glyph_boxes: Vec<[f64; 4]>,
    /// Ground elevation in metres at the symbol's anchor.
    pub(crate) ground: f32,
}

impl PlacedSymbol {
    /// The screen areas a pointer can hit: the icon, and the text, glyph by glyph on a line.
    fn hit_areas(&self) -> impl Iterator<Item = [f64; 4]> + '_ {
        let text = if self.glyph_boxes.is_empty() {
            self.rectangles[0]
        } else {
            None
        };
        text.into_iter()
            .chain(self.rectangles[1])
            .chain(self.glyph_boxes.iter().copied())
    }
}

/// A rendered symbol and its source attributes, ordered from the topmost style layer.
#[derive(Clone, Debug, Serialize)]
pub struct RenderedSymbol {
    /// Style layer ID.
    pub layer: String,
    /// Style source ID.
    pub source: Option<String>,
    /// Vector source layer.
    pub source_layer: String,
    /// Original feature ID, if supplied by the source.
    pub id: Option<u64>,
    /// Original source attributes.
    pub properties: std::collections::BTreeMap<String, serde_json::Value>,
    /// Runtime `feature-state` entries currently assigned to this feature.
    pub state: std::collections::BTreeMap<String, serde_json::Value>,
    /// The kind of the source feature's geometry, which GL JS reports for a label.
    pub geometry_type: GeometryType,
    /// Rendered text, also useful for accessible selection feedback.
    pub text: String,
    /// Geographic anchor as longitude and latitude in degrees.
    pub coordinates: [f64; 2],
}

/// Region of a query, in screen pixels with y down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QueryGeometry {
    /// Features under one pixel position.
    Point([f64; 2]),
    /// Features overlapping a rectangle given by two opposite corners.
    Box {
        /// One corner.
        min: [f64; 2],
        /// The opposite corner.
        max: [f64; 2],
    },
}

impl QueryGeometry {
    pub(crate) fn bounds(self) -> Option<[f64; 4]> {
        let [x0, y0, x1, y1] = match self {
            Self::Point([x, y]) => [x, y, x, y],
            Self::Box { min, max } => [min[0], min[1], max[0], max[1]],
        };
        [x0, y0, x1, y1]
            .iter()
            .all(|value| value.is_finite())
            .then(|| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
    }
}

/// Narrows a feature query, as the options of GL JS `queryRenderedFeatures`.
#[derive(Clone, Debug, Default)]
pub struct QueryOptions {
    /// Style layer ids to query; every layer when `None`.
    pub layers: Option<Vec<String>>,
    /// A layer filter, in the legacy or the expression syntax, applied to each candidate.
    pub filter: Option<serde_json::Value>,
}

/// Why a query could not run.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum QueryError {
    /// The geometry has a coordinate that is not a finite number.
    #[error("query geometry must have finite coordinates")]
    InvalidGeometry,
    /// A requested layer is not in the style.
    #[error("layer `{layer}` does not exist in the style and cannot be queried")]
    UnknownLayer {
        /// The requested id.
        layer: String,
    },
    /// The filter is not valid.
    #[error("query filter is invalid")]
    InvalidFilter(#[source] FilterError),
    /// Fill and line features cannot be located in this view.
    #[error("fill and line features cannot be queried with {reason}")]
    UnsupportedView {
        /// What the view uses that the query cannot unproject through.
        reason: &'static str,
    },
}

/// Returns placed text or icons whose screen bounds contain the point, in pixels with y down.
/// An optional layer list restricts results. Hidden collision candidates are excluded.
pub fn query_rendered_symbols(
    world: &World,
    style: &Style,
    point: [f64; 2],
    layers: Option<&[&str]>,
) -> Vec<RenderedSymbol> {
    let options = QueryOptions {
        layers: layers.map(|layers| layers.iter().map(|layer| (*layer).to_owned()).collect()),
        filter: None,
    };
    query_rendered_symbols_in(world, style, QueryGeometry::Point(point), &options)
        .unwrap_or_default()
}

/// Returns the placed symbols overlapping a point or box, topmost style layer first and, within
/// a layer, by descending sort key. Layers that are hidden are skipped, a filter is evaluated
/// with each symbol's properties at its tile's zoom, and unloaded tiles yield nothing. Only
/// symbols are queryable here; use `query_rendered_features` for fill and line features.
pub fn query_rendered_symbols_in(
    world: &World,
    style: &Style,
    geometry: QueryGeometry,
    options: &QueryOptions,
) -> Result<Vec<RenderedSymbol>, QueryError> {
    query_rendered_symbols_with_elevation(world, style, geometry, options)
        .map(|items| items.into_iter().map(|(symbol, _, _)| symbol).collect())
}

/// Returns placed symbols overlapping `geometry` paired with their normalized Mercator position
/// and ground elevation in metres.
pub(crate) fn query_rendered_symbols_with_elevation(
    world: &World,
    style: &Style,
    geometry: QueryGeometry,
    options: &QueryOptions,
) -> Result<Vec<(RenderedSymbol, [f64; 2], f64)>, QueryError> {
    let bounds = geometry.bounds().ok_or(QueryError::InvalidGeometry)?;
    for layer in options.layers.iter().flatten() {
        if !style.layers.iter().any(|candidate| &candidate.id == layer) {
            return Err(QueryError::UnknownLayer {
                layer: layer.clone(),
            });
        }
    }
    let filter = options
        .filter
        .as_ref()
        .map(Filter::parse)
        .transpose()
        .map_err(QueryError::InvalidFilter)?;
    let Some(placed) = world.resources.get::<PlacedSymbols>() else {
        return Ok(Vec::new());
    };
    let bearing = world
        .resources
        .get::<PlacementBearing>()
        .map_or(0.0, |bearing| bearing.0);
    let pitch = world
        .resources
        .get::<PlacementPitch>()
        .map_or(0.0, |pitch| pitch.0);
    let mut matches: Vec<_> = placed
        .0
        .iter()
        .filter_map(|hit| {
            evaluate_symbol_hit(
                world,
                style,
                bounds,
                options,
                filter.as_ref(),
                (pitch, bearing),
                hit,
            )
        })
        .collect();
    // As GL JS `queryRenderedSymbols`: the topmost layer first, its tiles from the lowest zoom
    // and then top to bottom, and in each tile the labels drawn last first. A tile's labels are
    // drawn by symbol-sort-key, or by height on the rotated screen where they may overlap.
    matches.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(b.2.cmp(&a.2)));
    Ok(matches.into_iter().map(|(_, _, _, item)| item).collect())
}

type SymbolHitMatch = (
    u32,
    (u8, i32, i32),
    (i64, i64),
    (RenderedSymbol, [f64; 2], f64),
);

fn evaluate_symbol_hit(
    world: &World,
    style: &Style,
    bounds: [f64; 4],
    options: &QueryOptions,
    filter: Option<&Filter>,
    (pitch, bearing): (f64, f64),
    hit: &PlacedSymbol,
) -> Option<SymbolHitMatch> {
    if options
        .layers
        .as_ref()
        .is_some_and(|layers| !layers.contains(&hit.layer))
        || !hit.hit_areas().any(|r| {
            r[0] <= bounds[2] && r[2] >= bounds[0] && r[1] <= bounds[3] && r[3] >= bounds[1]
        })
    {
        return None;
    }
    let layer = world
        .tiles
        .query::<&SymbolLayersDataComponent>(hit.coords)?
        .layers
        .iter()
        .find(|layer| layer.style_layer_id == hit.layer)?;
    let feature = layer.features.get(hit.feature)?;
    let style_layer = style.layers.iter().find(|layer| layer.id == hit.layer)?;
    if style_layer.is_hidden() {
        return None;
    }
    let resolved_properties = resolve_symbol_properties(
        world,
        hit.coords,
        style_layer.source.as_deref(),
        &layer.source_layer,
        &feature.data,
    );
    if let Some(filter) = filter {
        let id = feature
            .data
            .id
            .map(|id| Value::from_json(&serde_json::json!(id)));
        let passes = filter.evaluate_with_camera(
            &FeatureContext {
                properties: resolved_properties.as_ref(),
                geometry_type: feature.data.geometry_type,
                id,
                zoom: f64::from(u8::from(hit.coords.z)),
            },
            pitch.to_degrees(),
            bearing.to_degrees(),
        );
        if !passes {
            return None;
        }
    }
    Some((
        style_layer.index,
        (u8::from(hit.coords.z), hit.coords.y, hit.coords.x),
        symbol_draw_order(style_layer, feature, hit, bearing),
        {
            let scale = 2_f64.powi(i32::from(u8::from(hit.coords.z)));
            let mercator = [
                (f64::from(hit.coords.x) + f64::from(feature.text_anchor.x) / 4096.0) / scale,
                (f64::from(hit.coords.y) + f64::from(feature.text_anchor.y) / 4096.0) / scale,
            ];
            (
                build_rendered_symbol(
                    hit,
                    style_layer,
                    &layer.source_layer,
                    feature,
                    resolved_properties.as_ref(),
                ),
                mercator,
                f64::from(hit.ground),
            )
        },
    ))
}

fn symbol_draw_order(
    style_layer: &crate::style::layer::StyleLayer,
    feature: &crate::sdf::Feature,
    hit: &PlacedSymbol,
    bearing: f64,
) -> (i64, i64) {
    let zoom = f64::from(u8::from(hit.coords.z));
    match &style_layer.paint {
        Some(crate::style::layer::LayerPaint::Symbol(paint))
            if crate::sdf::tessellation::sorts_by_height(paint, zoom) =>
        {
            // As GL JS `sortFeatures`: by height on the rotated screen, equal heights the
            // later feature first.
            let anchor = [feature.text_anchor.x, feature.text_anchor.y];
            (
                crate::sdf::tessellation::rotated_height(anchor, bearing),
                -(hit.feature as i64),
            )
        }
        _ => (0, hit.feature as i64),
    }
}

fn build_rendered_symbol(
    hit: &PlacedSymbol,
    style_layer: &crate::style::layer::StyleLayer,
    source_layer: &str,
    feature: &crate::sdf::Feature,
    resolved_properties: &crate::style::expression::FeatureProperties,
) -> RenderedSymbol {
    let scale = 2_f64.powi(i32::from(u8::from(hit.coords.z)));
    let x = (f64::from(hit.coords.x) + f64::from(feature.text_anchor.x) / 4096.0) / scale;
    let y = (f64::from(hit.coords.y) + f64::from(feature.text_anchor.y) / 4096.0) / scale;
    RenderedSymbol {
        layer: hit.layer.clone(),
        source: style_layer.source.clone(),
        source_layer: source_layer.to_owned(),
        id: feature.data.id,
        properties: crate::style::feature_state::extract_source_properties(resolved_properties),
        state: crate::style::feature_state::extract_feature_state(resolved_properties),
        geometry_type: feature.data.geometry_type,
        text: feature.str.clone(),
        coordinates: [
            (x * 360.0 + 180.0).rem_euclid(360.0) - 180.0,
            (std::f64::consts::PI * (1.0 - 2.0 * y))
                .sinh()
                .atan()
                .to_degrees(),
        ],
    }
}

fn resolve_symbol_properties<'a>(
    world: &World,
    coords: crate::coords::WorldTileCoords,
    source: Option<&str>,
    source_layer: &str,
    data: &'a crate::sdf::SymbolFeatureData,
) -> std::borrow::Cow<'a, crate::style::expression::FeatureProperties> {
    let Some(feature_idx) = data.source_feature_index else {
        return std::borrow::Cow::Borrowed(&data.properties);
    };
    let Some(mut indexes) = world.tiles.as_ref().tile_indexes(&coords) else {
        return std::borrow::Cow::Borrowed(&data.properties);
    };
    let Some(resolved) = indexes
        .find(|(src, _)| *src == source)
        .and_then(|(_, tile_index)| tile_index.feature_properties(source_layer, feature_idx))
    else {
        return std::borrow::Cow::Borrowed(&data.properties);
    };
    let has_missing_state = data.properties.iter().any(|(k, _)| {
        k.starts_with(crate::style::expression::FEATURE_STATE_PREFIX) && !resolved.contains_key(k)
    });
    if !has_missing_state {
        return std::borrow::Cow::Owned((*resolved).clone());
    }
    let mut merged = (*resolved).clone();
    for (k, v) in data.properties.iter() {
        if k.starts_with(crate::style::expression::FEATURE_STATE_PREFIX) {
            merged.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    std::borrow::Cow::Owned(merged)
}

impl crate::context::MapContext {
    /// Placed symbols under a point or box, topmost first; see [`query_rendered_symbols_in`].
    pub fn query_rendered_symbols(
        &self,
        geometry: QueryGeometry,
        options: &QueryOptions,
    ) -> Result<Vec<RenderedSymbol>, QueryError> {
        query_rendered_symbols_in(&self.world, &self.style, geometry, options)
    }
}

#[cfg(test)]
mod tests;
