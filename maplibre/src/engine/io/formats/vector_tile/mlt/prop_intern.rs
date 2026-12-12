//! Shared memoized MLT property interning and coordinate helpers reused by v1 and v2 layers.

use std::sync::Arc;

use geo_types::Geometry as Geo;
use mlt_core::{
    ParsedLayer01, ParsedProperty, ParsedSharedDict, ParsedSharedDictItem, ParsedStrings,
    PresentValues, PropValueRef,
};
use rustc_hash::FxHashMap;

use crate::{
    coords::WorldTileCoords,
    style::expression::{
        empty_feature_properties, FeatureProperties, Geometry as ExprGeometry, Value,
    },
};

/// Compact hashable atom for deduplicating identical feature property maps across a layer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PropAtom<'a> {
    Bool(bool),
    Bits(u64),
    Str(&'a str),
}

impl<'a> PropAtom<'a> {
    #[inline]
    pub(crate) fn from_f64(n: f64) -> Self {
        Self::Bits(if n == 0.0 { 0 } else { n.to_bits() })
    }

    #[inline]
    pub(crate) fn to_value(self) -> Value {
        match self {
            Self::Bool(b) => Value::Bool(b),
            Self::Bits(bits) => Value::Number(f64::from_bits(bits)),
            Self::Str(s) => Value::String(s.to_owned()),
        }
    }
}

/// Converts a borrowed MLT property reference into a style expression [`Value`].
#[inline]
pub(crate) fn prop_ref_to_value(val: PropValueRef<'_>) -> Value {
    match val {
        PropValueRef::Bool(b) => Value::Bool(b),
        PropValueRef::I8(i) => Value::Number(f64::from(i)),
        PropValueRef::U8(u) => Value::Number(f64::from(u)),
        PropValueRef::I32(i) => Value::Number(f64::from(i)),
        PropValueRef::U32(u) => Value::Number(f64::from(u)),
        PropValueRef::I64(i) => Value::Number(i as f64),
        PropValueRef::U64(u) => Value::Number(u as f64),
        PropValueRef::F32(f) => Value::Number(f64::from(f)),
        PropValueRef::F64(f) => Value::Number(f),
        PropValueRef::Str(s) => Value::String(s.to_owned()),
    }
}

/// Columnar reader for a single flattened property column, advancing in O(1) per feature.
enum ColumnCursor<'a> {
    Bool(mlt_core::PresenceOptIter<'a, bool>),
    I8(mlt_core::PresenceOptIter<'a, i8>),
    U8(mlt_core::PresenceOptIter<'a, u8>),
    I32(mlt_core::PresenceOptIter<'a, i32>),
    U32(mlt_core::PresenceOptIter<'a, u32>),
    I64(mlt_core::PresenceOptIter<'a, i64>),
    U64(mlt_core::PresenceOptIter<'a, u64>),
    F32(mlt_core::PresenceOptIter<'a, f32>),
    F64(mlt_core::PresenceOptIter<'a, f64>),
    Str {
        strings: &'a ParsedStrings<'a>,
        idx: u32,
    },
    Shared {
        dict: &'a ParsedSharedDict<'a>,
        item: &'a ParsedSharedDictItem<'a>,
        idx: usize,
    },
}

impl<'a> ColumnCursor<'a> {
    fn next_atom(&mut self) -> Option<PropAtom<'a>> {
        match self {
            Self::Bool(it) => it.next().flatten().map(PropAtom::Bool),
            Self::I8(it) => it
                .next()
                .flatten()
                .map(|v| PropAtom::from_f64(f64::from(v))),
            Self::U8(it) => it
                .next()
                .flatten()
                .map(|v| PropAtom::from_f64(f64::from(v))),
            Self::I32(it) => it
                .next()
                .flatten()
                .map(|v| PropAtom::from_f64(f64::from(v))),
            Self::U32(it) => it
                .next()
                .flatten()
                .map(|v| PropAtom::from_f64(f64::from(v))),
            Self::I64(it) => it.next().flatten().map(|v| PropAtom::from_f64(v as f64)),
            Self::U64(it) => it.next().flatten().map(|v| PropAtom::from_f64(v as f64)),
            Self::F32(it) => it
                .next()
                .flatten()
                .map(|v| PropAtom::from_f64(f64::from(v))),
            Self::F64(it) => it.next().flatten().map(PropAtom::from_f64),
            Self::Str { strings, idx } => {
                let current = *idx;
                *idx = idx.saturating_add(1);
                strings.get(current).map(PropAtom::Str)
            }
            Self::Shared { dict, item, idx } => {
                let current = *idx;
                *idx = idx.saturating_add(1);
                item.get(dict, current).map(PropAtom::Str)
            }
        }
    }
}

fn build_cursors<'a>(properties: &'a [ParsedProperty<'a>]) -> Vec<ColumnCursor<'a>> {
    let mut out = Vec::with_capacity(properties.len());
    for prop in properties {
        push_property_cursors(prop, &mut out);
    }
    out
}

fn push_property_cursors<'a>(prop: &'a ParsedProperty<'a>, out: &mut Vec<ColumnCursor<'a>>) {
    fn scalar<'a, T: Copy>(
        values: &'a PresentValues<'a, T>,
        wrap: fn(mlt_core::PresenceOptIter<'a, T>) -> ColumnCursor<'a>,
    ) -> ColumnCursor<'a> {
        wrap(values.iter_optional())
    }
    match prop {
        ParsedProperty::Bool(v) => out.push(scalar(v, ColumnCursor::Bool)),
        ParsedProperty::I8(v) => out.push(scalar(v, ColumnCursor::I8)),
        ParsedProperty::U8(v) => out.push(scalar(v, ColumnCursor::U8)),
        ParsedProperty::I32(v) => out.push(scalar(v, ColumnCursor::I32)),
        ParsedProperty::U32(v) => out.push(scalar(v, ColumnCursor::U32)),
        ParsedProperty::I64(v) => out.push(scalar(v, ColumnCursor::I64)),
        ParsedProperty::U64(v) => out.push(scalar(v, ColumnCursor::U64)),
        ParsedProperty::F32(v) => out.push(scalar(v, ColumnCursor::F32)),
        ParsedProperty::F64(v) => out.push(scalar(v, ColumnCursor::F64)),
        ParsedProperty::Str(strings) => out.push(ColumnCursor::Str { strings, idx: 0 }),
        ParsedProperty::SharedDict(dict) => {
            for item in dict.items() {
                out.push(ColumnCursor::Shared { dict, item, idx: 0 });
            }
        }
        _ => {}
    }
}

/// Extracted feature IDs, deduplicated property maps, and `hide_3d` presence for a parsed layer.
pub(crate) struct InternedLayerProps {
    pub(crate) ids: Vec<Option<u64>>,
    pub(crate) base_props: Vec<Arc<FeatureProperties>>,
    pub(crate) has_hide_3d: bool,
}

/// Extracts feature IDs and interned property maps directly from columnar MLT storage without
/// materializing per-feature `geo_types::Geometry` values.
pub(crate) fn intern_layer_properties(parsed: &ParsedLayer01<'_>) -> InternedLayerProps {
    let count = parsed.feature_count();
    let ids = parsed
        .id()
        .map_or_else(|| vec![None; count], |ids| ids.materialize());
    let col_names: Vec<String> = parsed.iterate_prop_names().map(|n| n.to_string()).collect();
    let has_hide_3d = col_names.iter().any(|name| name == "hide_3d");
    let mut cursors = build_cursors(parsed.properties());
    let mut base_props = Vec::with_capacity(count);
    let empty = empty_feature_properties();
    let mut memo: FxHashMap<Vec<(u16, PropAtom<'_>)>, Arc<FeatureProperties>> =
        FxHashMap::default();
    let mut key_scratch: Vec<(u16, PropAtom<'_>)> = Vec::with_capacity(cursors.len());

    for _ in 0..count {
        key_scratch.clear();
        for (col_idx, cursor) in cursors.iter_mut().enumerate() {
            if let Some(atom) = cursor.next_atom()
                && let Ok(idx_u16) = u16::try_from(col_idx)
            {
                key_scratch.push((idx_u16, atom));
            }
        }
        base_props.push(intern_row(&key_scratch, &col_names, empty, &mut memo));
    }

    InternedLayerProps {
        ids,
        base_props,
        has_hide_3d,
    }
}

fn intern_row<'a>(
    key_scratch: &[(u16, PropAtom<'a>)],
    col_names: &[String],
    empty: &Arc<FeatureProperties>,
    memo: &mut FxHashMap<Vec<(u16, PropAtom<'a>)>, Arc<FeatureProperties>>,
) -> Arc<FeatureProperties> {
    if key_scratch.is_empty() {
        return Arc::clone(empty);
    }
    if let Some(existing) = memo.get(key_scratch) {
        return Arc::clone(existing);
    }
    let mut props = FeatureProperties::default();
    for &(col_idx, atom) in key_scratch {
        if let Some(name) = col_names.get(usize::from(col_idx)) {
            props.insert(name.clone(), atom.to_value());
        }
    }
    let arc = if props.is_empty() {
        Arc::clone(empty)
    } else {
        Arc::new(props)
    };
    memo.insert(key_scratch.to_vec(), Arc::clone(&arc));
    arc
}

/// Converts a tile-space integer geometry into geographic `(lon, lat)` expression geometry.
pub(crate) fn lonlat_i32(
    geometry: &Geo<i32>,
    coords: WorldTileCoords,
    extent: f64,
) -> ExprGeometry {
    let tiles = 2_f64.powi(i32::from(u8::from(coords.z)));
    let convert = |c: &geo_types::Coord<i32>| {
        let x = (f64::from(coords.x) + f64::from(c.x) / extent) / tiles;
        let y = (f64::from(coords.y) + f64::from(c.y) / extent) / tiles;
        let longitude = x * 360.0 - 180.0;
        let latitude = (std::f64::consts::PI * (1.0 - 2.0 * y))
            .sinh()
            .atan()
            .to_degrees();
        [longitude, latitude]
    };
    let mut out = ExprGeometry::default();
    collect_i32(geometry, &convert, &mut out);
    out
}

fn collect_i32(
    geometry: &Geo<i32>,
    convert: &dyn Fn(&geo_types::Coord<i32>) -> [f64; 2],
    out: &mut ExprGeometry,
) {
    let line = |ls: &geo_types::LineString<i32>| ls.0.iter().map(convert).collect::<Vec<_>>();
    let polygon = |poly: &geo_types::Polygon<i32>| {
        std::iter::once(poly.exterior())
            .chain(poly.interiors())
            .map(line)
            .collect::<Vec<_>>()
    };
    match geometry {
        Geo::Point(p) => out.points.push(convert(&p.0)),
        Geo::MultiPoint(mp) => out.points.extend(mp.0.iter().map(|p| convert(&p.0))),
        Geo::Line(seg) => out.lines.push(vec![convert(&seg.start), convert(&seg.end)]),
        Geo::LineString(ls) => out.lines.push(line(ls)),
        Geo::MultiLineString(mls) => out.lines.extend(mls.0.iter().map(line)),
        Geo::Polygon(p) => out.polygons.push(polygon(p)),
        Geo::MultiPolygon(mp) => out.polygons.extend(mp.0.iter().map(polygon)),
        Geo::GeometryCollection(gc) => gc.0.iter().for_each(|part| collect_i32(part, convert, out)),
        Geo::Rect(r) => out.polygons.push(polygon(&r.to_polygon())),
        Geo::Triangle(t) => out.polygons.push(polygon(&t.to_polygon())),
    }
}
