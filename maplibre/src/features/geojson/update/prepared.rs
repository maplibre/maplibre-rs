//! Off-thread GeoJSON parsing, spatial indexing, and tile-reach precomputation.

use std::sync::Arc;

use serde_json::Value;

use super::{
    dynamic_points, refresh, GeoJsonError, GeoJsonIndex, GeoJsonVersions, SourceUpdateError,
};
use crate::{
    context::MapContext,
    style::{
        source::{fresh_generation, GeoJsonData, GeoJsonSource, Source},
        Style,
    },
};

/// Pre-parsed and spatially indexed inline GeoJSON payload ready for fast main-thread swap.
#[derive(Clone)]
pub struct PreparedGeoJson {
    pub(crate) document: Arc<Value>,
    pub(crate) index: Arc<GeoJsonIndex>,
    pub(crate) precomputed_reach: Option<(u64, Option<Vec<[f64; 4]>>)>,
}

/// Parses UTF-8 GeoJSON `bytes`, builds its [`GeoJsonIndex`] R-tree, and precomputes the bounds
/// changed relative to `snapshot`, so the caller can run this work completely off-thread.
pub fn prepare_geojson_bytes_against(
    bytes: &[u8],
    snapshot: &GeoJsonSource,
) -> Result<PreparedGeoJson, GeoJsonError> {
    let document: Value = serde_json::from_slice(bytes).map_err(GeoJsonError::Json)?;
    let document = Arc::new(document);
    let index = Arc::new(GeoJsonIndex::from_value(&document, snapshot)?);
    let after = GeoJsonSource {
        data: GeoJsonData::Inline(Arc::clone(&document)),
        generation: snapshot.generation.wrapping_add(1),
        ..snapshot.clone()
    };
    let precomputed = (!snapshot.cluster).then(|| refresh::reach(snapshot, &after));
    Ok(PreparedGeoJson {
        document,
        index,
        precomputed_reach: precomputed.map(|bounds| (snapshot.generation, bounds)),
    })
}

impl Style {
    /// Returns a cheap snapshot of the named GeoJSON source (`Inline` documents share `Arc`).
    pub fn geojson_source(&self, name: &str) -> Option<&GeoJsonSource> {
        match self.sources.get(name) {
            Some(Source::GeoJson(source)) => Some(source),
            _ => None,
        }
    }

    pub(super) fn set_prepared_geojson(
        &mut self,
        source_name: &str,
        document: Arc<Value>,
        index: Arc<GeoJsonIndex>,
    ) -> Result<(), SourceUpdateError> {
        let affects_drape = self.source_affects_drape(source_name);
        let source = self.geojson_source_mut(source_name)?;
        let next_gen = fresh_generation();
        super::super::store::prime_geojson_index(next_gen, index);
        super::super::store::evict_primed_geojson_index(source.generation);
        source.data = GeoJsonData::Inline(document);
        source.generation = next_gen;
        if affects_drape {
            self.bump_revision();
        } else {
            self.bump_non_drape_revision();
        }
        Ok(())
    }
}

impl MapContext {
    /// Swaps in a [`PreparedGeoJson`] built off-thread without re-parsing JSON or rebuilding the
    /// R-tree or diffing unchanged features on the main thread when the snapshot still matches.
    pub fn set_prepared_geojson(
        &mut self,
        source_name: &str,
        prepared: PreparedGeoJson,
    ) -> Result<(), SourceUpdateError> {
        if dynamic_points::try_apply_stationary_inline(
            &mut self.style,
            &mut self.world,
            source_name,
            &prepared.document,
        ) {
            return Ok(());
        }
        dynamic_points::flush_deferred_geojson_bytes(&mut self.style, &mut self.world);
        let before = GeoJsonVersions::of(&self.style);
        let PreparedGeoJson {
            document,
            index,
            precomputed_reach,
        } = prepared;
        self.style
            .set_prepared_geojson(source_name, document, index)?;
        dynamic_points::seed_from_inline(&self.style, &mut self.world, source_name);
        let precomputed = precomputed_reach
            .as_ref()
            .map(|(base_gen, bounds)| (source_name, *base_gen, bounds));
        before.refresh_changed_with_reach(&self.style, &mut self.world, precomputed);
        Ok(())
    }
}
