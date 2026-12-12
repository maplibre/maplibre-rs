//! Named vector, image, elevation and GeoJSON source definitions.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use rustc_hash::FxHashMap as HashMap;
use serde::{Deserialize, Serialize};

/// Tile URL template, which may contain `{z}`, `{x}` and `{y}` placeholders.
pub type TileUrl = String;

/// URL of a TileJSON metadata document, distinct from an individual tile URL.
pub type TileJSONUrl = String;

pub use maplibre_coords::TileAddressingScheme;

/// GeoJSON data — either an inline JSON value or a URL pointing to a GeoJSON file.
#[derive(Debug, Clone, PartialEq)]
pub enum GeoJsonData {
    /// Address of a GeoJSON document.
    Url(String),
    /// Embedded feature, feature collection or geometry JSON, shared by every request.
    Inline(Arc<serde_json::Value>),
}

impl GeoJsonData {
    /// Converts a parsed JSON [`serde_json::Value`] directly into [`GeoJsonData`].
    pub fn from_json_value(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::String(url) => Self::Url(url.clone()),
            other => Self::Inline(Arc::new(other.clone())),
        }
    }
}

impl Serialize for GeoJsonData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Url(url) => serializer.serialize_str(url),
            Self::Inline(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for GeoJsonData {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(Self::from_json_value(&value))
    }
}

/// Feature property that replaces the feature id, as the style specification's `promoteId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromoteId {
    /// One property for every layer of the source.
    Property(String),
    /// A property for each source layer; GeoJSON has the single layer `_geojson`.
    PerLayer(HashMap<String, String>),
}

impl PromoteId {
    /// Parses `promoteId` from a parsed JSON [`serde_json::Value`].
    pub(crate) fn from_json_value(value: &serde_json::Value) -> Result<Self, serde_json::Error> {
        match value {
            serde_json::Value::String(prop) => Ok(Self::Property(prop.clone())),
            serde_json::Value::Object(map) => {
                let mut out = HashMap::with_capacity_and_hasher(map.len(), Default::default());
                for (k, v) in map {
                    let Some(s) = v.as_str() else {
                        return Err(serde::de::Error::custom(
                            "promoteId layer map values must be strings",
                        ));
                    };
                    out.insert(k.clone(), s.to_owned());
                }
                Ok(Self::PerLayer(out))
            }
            _ => Err(serde::de::Error::custom(
                "promoteId must be a string or an object",
            )),
        }
    }
}

impl Serialize for PromoteId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Property(prop) => serializer.serialize_str(prop),
            Self::PerLayer(map) => map.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for PromoteId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Self::from_json_value(&value).map_err(serde::de::Error::custom)
    }
}

impl PromoteId {
    /// Returns the property promoted as the feature ID for `source_layer` (`None` or `_geojson`
    /// selects the GeoJSON layer entry when `promoteId` is per-layer).
    pub fn property_for(&self, source_layer: Option<&str>) -> Option<&str> {
        match self {
            Self::Property(name) => Some(name.as_str()),
            Self::PerLayer(map) => {
                let layer = match source_layer {
                    None | Some("") => GEOJSON_LAYER,
                    Some(name) => name,
                };
                map.get(layer)
                    .or_else(|| {
                        (layer != GEOJSON_LAYER)
                            .then(|| map.get(GEOJSON_LAYER))
                            .flatten()
                    })
                    .map(String::as_str)
            }
        }
    }
}

/// The vector tile layer name GeoJSON features are tiled into, as GL JS names it.
pub const GEOJSON_LAYER: &str = "_geojson";
/// Internal property key storing the fractional start `[0.0, 1.0]` of a clipped `lineMetrics` segment.
pub(crate) const LINE_CLIP_START_PROPERTY: &str = "\u{1}clip_start";
/// Internal property key storing the fractional end `[0.0, 1.0]` of a clipped `lineMetrics` segment.
pub(crate) const LINE_CLIP_END_PROPERTY: &str = "\u{1}clip_end";

/// Vector source layer identifier for GeoJSON sources.
#[cfg(any(test, feature = "geojson"))]
pub(crate) fn promoted_geojson_property(source: &GeoJsonSource) -> Option<String> {
    match source.promote_id.as_ref()? {
        PromoteId::Property(name) => Some(name.clone()),
        PromoteId::PerLayer(map) => map.get(GEOJSON_LAYER).cloned(),
    }
}

/// GeoJSON source declaration; workers fetch URL data, index it once per generation and tile it.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GeoJsonSource {
    /// Embedded geometry or a document URL.
    pub data: GeoJsonData,
    /// Upper zoom the source is tiled at; deeper views overzoom it. GL JS defaults to 18.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maxzoom: Option<u8>,
    /// Pixels of a 512-pixel tile that the geometry of a tile extends past its edge. GL JS
    /// defaults to 128.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer: Option<u32>,
    /// Douglas-Peucker simplification tolerance in pixels on a 512-pixel tile (`0.375` when
    /// absent; `0.0` disables simplification).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<f64>,
    /// Computes cumulative distance metrics along `LineString` features so `line-gradient`
    /// (`["line-progress"]`) interpolates smoothly across tile boundaries.
    #[serde(rename = "lineMetrics", default, skip_serializing_if = "is_false")]
    pub line_metrics: bool,
    /// Lower source zoom; nothing is tiled below it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minzoom: Option<u8>,
    /// Property whose value becomes the feature id.
    #[serde(rename = "promoteId", default, skip_serializing_if = "Option::is_none")]
    pub promote_id: Option<PromoteId>,
    /// Numbers features without an id by their position in the document.
    #[serde(rename = "generateId", default, skip_serializing_if = "is_false")]
    pub generate_id: bool,
    /// Groups nearby points into clusters that carry `cluster`, `point_count` and
    /// `point_count_abbreviated`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cluster: bool,
    /// Pixel radius, on a 512-pixel tile, within which points cluster; 50 when absent.
    #[serde(
        rename = "clusterRadius",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_radius: Option<f64>,
    /// Highest zoom that clusters; one below `maxzoom` when absent.
    #[serde(
        rename = "clusterMaxZoom",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_max_zoom: Option<u8>,
    /// Fewest points that make a cluster; 2 when absent.
    #[serde(
        rename = "clusterMinPoints",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_min_points: Option<usize>,
    /// Properties aggregated over the points of each cluster: a name for each
    /// `[operator, map expression]`.
    #[serde(
        rename = "clusterProperties",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_properties: Option<serde_json::Value>,
    /// Keeps only the features this filter accepts, before any clustering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    /// Bypasses persistent HTTP caching so live feeds are fetched afresh across sessions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub volatile: bool,
    /// Identifies this version of the data. It is unique per parsed style and per change, so
    /// workers that share one cache never mix up two documents of the same source name, and a
    /// changed value makes them load and index the data again. It is serialized, so the tile
    /// requests a worker receives as messages keep the value and share one cached index.
    #[serde(default = "fresh_generation")]
    pub generation: u64,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// A generation no other source version has, without any global counter.
pub fn fresh_generation() -> u64 {
    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// The GL JS default for a GeoJSON source's `maxzoom`.
pub const GEOJSON_DEFAULT_MAXZOOM: u8 = 18;

/// The GL JS default for a GeoJSON source's Douglas-Peucker `tolerance` (in 512-px tile pixels).
pub const GEOJSON_DEFAULT_TOLERANCE: f64 = 0.375;

impl GeoJsonSource {
    /// Effective Douglas-Peucker simplification tolerance in 512-px tile pixels (`>= 0.0`).
    pub fn effective_tolerance(&self) -> f64 {
        self.tolerance.unwrap_or(GEOJSON_DEFAULT_TOLERANCE).max(0.0)
    }
}

/// The GL JS default for a vector source's `maxzoom`, past which its last tiles are magnified.
pub const VECTOR_DEFAULT_MAXZOOM: u8 = 22;

/// The deepest zoom GeoJSON is tiled at; deeper views overzoom this level.
pub const GEOJSON_MAX_TILED_ZOOM: u8 = 18;

/// TileJSON-compatible addressing shared by vector and raster image sources.
/// Raster sources additionally use `tile_size` to choose their visible tile zoom.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct VectorSource {
    /// String which contains attribution information for the used tiles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// Declared availability bounds as `(west, south, east, north)` in geographic degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<(f64, f64, f64, f64)>,
    /// Max zoom level at which tiles are available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maxzoom: Option<u8>,
    /// Min zoom level at which tiles are available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minzoom: Option<u8>,
    /// Property whose value becomes the feature id, either source-wide or per `source-layer`.
    #[serde(rename = "promoteId", default, skip_serializing_if = "Option::is_none")]
    pub promote_id: Option<PromoteId>,
    /// Y-axis convention for tile URL expansion; omission uses XYZ.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<TileAddressingScheme>,
    /// Array of URLs which can contain place holders like {x}, {y}, {z}.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Vec<TileUrl>>,
    /// Edge length in pixels of one tile; raster sources are often 256, the default is 512.
    #[serde(rename = "tileSize", skip_serializing_if = "Option::is_none")]
    pub tile_size: Option<u32>,
    /// URL of a TileJSON document that supplies the tile URLs and zoom range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<TileJSONUrl>,
    /// Bypasses persistent HTTP caching so tiles are not stored on disk across sessions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub volatile: bool,
}

/// How elevation in meters is packed into 8-bit RGB channels of a `raster-dem` tile.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DemEncoding {
    /// Mapbox Terrain-RGB: `(R * 256 * 256 + G * 256 + B) / 10 - 10000`.
    #[default]
    #[serde(rename = "mapbox")]
    Mapbox,
    /// Terrarium: `R * 256 + G + B / 256 - 32768`.
    #[serde(rename = "terrarium")]
    Terrarium,
    /// Channel factors and base shift taken from the source definition.
    #[serde(rename = "custom")]
    Custom,
}

/// Source properties for elevation tiles.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RasterDemSource {
    /// String which contains attribution information for the used tiles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// Declared availability bounds as `(west, south, east, north)` in geographic degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<(f64, f64, f64, f64)>,
    /// Max zoom level at which tiles are available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maxzoom: Option<u8>,
    /// Min zoom level at which tiles are available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minzoom: Option<u8>,
    /// Array of URLs which can contain place holders like {x}, {y}, {z}.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Vec<TileUrl>>,
    /// URL of a TileJSON document that supplies the tile URLs and zoom range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<TileJSONUrl>,
    /// Nominal tile size in pixels used for zoom selection; [`Self::tile_size`] reads it.
    /// Omission takes the TileJSON document's, else 512.
    #[serde(rename = "tileSize", default, skip_serializing_if = "Option::is_none")]
    pub tile_size: Option<u32>,
    /// Elevation packing of the tile pixels; [`Self::encoding`] reads it. Omission takes the
    /// TileJSON document's, else `mapbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<DemEncoding>,
    /// Red channel factor for the `custom` encoding.
    #[serde(rename = "redFactor", default = "default_channel_factor")]
    pub red_factor: f64,
    /// Green channel factor for the `custom` encoding.
    #[serde(rename = "greenFactor", default = "default_channel_factor")]
    pub green_factor: f64,
    /// Blue channel factor for the `custom` encoding.
    #[serde(rename = "blueFactor", default = "default_channel_factor")]
    pub blue_factor: f64,
    /// Value subtracted after channel weighting for the `custom` encoding.
    #[serde(rename = "baseShift", default)]
    pub base_shift: f64,
    /// Bypasses persistent HTTP caching so elevation tiles are not stored on disk across sessions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub volatile: bool,
}

impl Default for RasterDemSource {
    fn default() -> Self {
        Self {
            attribution: None,
            bounds: None,
            maxzoom: None,
            minzoom: None,
            tiles: None,
            url: None,
            tile_size: None,
            encoding: None,
            red_factor: default_channel_factor(),
            green_factor: default_channel_factor(),
            blue_factor: default_channel_factor(),
            base_shift: 0.0,
            volatile: false,
        }
    }
}

/// Tile size of a `raster-dem` source that neither the style nor its TileJSON states.
pub const DEM_DEFAULT_TILE_SIZE: u32 = 512;

fn default_channel_factor() -> f64 {
    1.0
}

impl RasterDemSource {
    /// Nominal tile size in pixels, defaulting as the style specification does.
    pub fn tile_size(&self) -> u32 {
        self.tile_size.unwrap_or(DEM_DEFAULT_TILE_SIZE)
    }

    /// Elevation packing of the tile pixels, defaulting as the style specification does.
    pub fn encoding(&self) -> DemEncoding {
        self.encoding.unwrap_or_default()
    }

    /// Returns `[red, green, blue, base_shift]` such that
    /// `elevation = R * red + G * green + B * blue - base_shift` for 0..=255 channel values.
    pub fn unpack_vector(&self) -> [f64; 4] {
        match self.encoding() {
            DemEncoding::Mapbox => [6553.6, 25.6, 0.1, 10000.0],
            DemEncoding::Terrarium => [256.0, 1.0, 1.0 / 256.0, 32768.0],
            DemEncoding::Custom => [
                self.red_factor,
                self.green_factor,
                self.blue_factor,
                self.base_shift,
            ],
        }
    }
}

/// Data source selected by the JSON `type` field.
#[derive(Debug, Clone)]
pub enum Source {
    /// Vector tile geometry and feature properties.
    Vector(VectorSource),
    /// Raster image tiles, using the same URL and TileJSON fields as vector sources.
    Raster(VectorSource),
    /// Packed elevation images consumed by terrain, hillshade and relief rendering.
    RasterDem(RasterDemSource),
    /// GeoJSON features declared inline or by document URL.
    GeoJson(GeoJsonSource),
    /// One image stretched over four geographic corners.
    Image(ImageSource),
    /// Host-decoded video frames stretched over four geographic corners.
    Video(VideoSource),
    /// Host-drawn 2D/WebGL canvas frames stretched over four geographic corners.
    Canvas(CanvasSource),
}

mod serde_impl;

impl Source {
    /// Whether this source opts out of persistent HTTP caching (`"volatile": true`).
    pub fn is_volatile(&self) -> bool {
        match self {
            Self::Vector(source) | Self::Raster(source) => source.volatile,
            Self::RasterDem(source) => source.volatile,
            Self::GeoJson(source) => source.volatile,
            Self::Image(_) | Self::Video(_) | Self::Canvas(_) => false,
        }
    }
}

/// An image placed on the map by the longitude and latitude of its corners.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ImageSource {
    /// Location of the image file.
    pub url: String,
    /// `[longitude, latitude]` of the top left, top right, bottom right and bottom left
    /// corners of the image.
    pub coordinates: [[f64; 2]; 4],
    /// Identifies this version of the picture: a new one, even from the same URL, is fetched
    /// again, as GL JS `updateImage` loads it again. Serialized so workers that receive the
    /// style as a message share the cached picture.
    #[serde(default = "fresh_generation")]
    pub generation: u64,
}

/// Straight-alpha RGBA frame pixels pushed by the host for a [`VideoSource`] or [`CanvasSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFrame {
    /// Width of the frame in pixels (`> 0`).
    pub width: u32,
    /// Height of the frame in pixels (`> 0`).
    pub height: u32,
    /// Straight-alpha RGBA8 bytes (`width * height * 4`).
    pub rgba: Arc<[u8]>,
}

/// A video placed on the map by the longitude and latitude of its four corners.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct VideoSource {
    /// Candidate video URLs in preference order from the style document.
    #[serde(default)]
    pub urls: Vec<String>,
    /// `[longitude, latitude]` of the top-left, top-right, bottom-right and bottom-left corners.
    pub coordinates: [[f64; 2]; 4],
    /// Latest RGBA frame pushed by the host; skipped when serializing the style document.
    #[serde(skip)]
    pub frame: Option<MediaFrame>,
    /// Identifies the current frame and corner placement.
    #[serde(skip, default = "fresh_generation")]
    pub generation: u64,
}

fn default_animate() -> bool {
    true
}

/// A host-drawn canvas placed on the map by the longitude and latitude of its four corners.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CanvasSource {
    /// Optional DOM or host canvas identifier from the style document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<String>,
    /// `[longitude, latitude]` of the top-left, top-right, bottom-right and bottom-left corners.
    pub coordinates: [[f64; 2]; 4],
    /// Whether the canvas animates continuously (`true` when omitted per the MapLibre Style Spec).
    #[serde(default = "default_animate")]
    pub animate: bool,
    /// Latest RGBA frame pushed by the host; skipped when serializing the style document.
    #[serde(skip)]
    pub frame: Option<MediaFrame>,
    /// Identifies the current frame and corner placement.
    #[serde(skip, default = "fresh_generation")]
    pub generation: u64,
}

#[cfg(test)]
mod tests;
