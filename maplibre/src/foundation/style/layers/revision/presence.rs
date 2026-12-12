//! Cached checks for which layer and source kinds a style holds, cleared with its revision.

use std::sync::Arc;

use crate::{style::Style, util::sync::lock_unpoisoned};

impl Style {
    /// Cached check for whether the style declares any `"symbol"` layer.
    pub(crate) fn cached_has_symbol_layers(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_symbol_layers {
            return has;
        }
        let has = self.layers.iter().any(|layer| layer.type_ == "symbol");
        guard.has_symbol_layers = Some(has);
        has
    }

    /// Cached check for whether the style declares any `"raster"` layer.
    #[cfg(feature = "raster")]
    pub(crate) fn cached_has_raster_layer(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_raster_layer {
            return has;
        }
        let has = self.layers.iter().any(|layer| layer.type_ == "raster");
        guard.has_raster_layer = Some(has);
        has
    }

    /// Cached check for whether the style declares any `"raster"` layer.
    #[cfg(not(feature = "raster"))]
    pub(crate) fn cached_has_raster_layer(&self) -> bool {
        false
    }

    /// Cached check for whether the style declares any layer whose type is in `types`.
    pub(crate) fn cached_has_any_raster_type(&self, types: &[&str]) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_any_raster_type {
            return has;
        }
        let has = self
            .layers
            .iter()
            .any(|layer| types.contains(&layer.type_.as_str()));
        guard.has_any_raster_type = Some(has);
        has
    }

    /// Cached check for whether the style declares any `"heatmap"` layer.
    pub(crate) fn cached_has_heatmap_layers(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_heatmap_layer {
            return has;
        }
        let has = self.layers.iter().any(|layer| {
            matches!(
                layer.paint,
                Some(crate::style::layer::LayerPaint::Heatmap(_))
            )
        });
        guard.has_heatmap_layer = Some(has);
        has
    }

    /// Cached check for whether the style declares any `"hillshade"` or `"color-relief"` layer.
    #[cfg(feature = "raster")]
    pub(crate) fn cached_has_dem_layers(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_dem_layer {
            return has;
        }
        let has = self
            .layers
            .iter()
            .any(|layer| matches!(layer.type_.as_str(), "hillshade" | "color-relief"));
        guard.has_dem_layer = Some(has);
        has
    }

    /// Cached check for whether the style declares any `image`, `video`, or `canvas` source.
    #[cfg(feature = "raster")]
    pub(crate) fn cached_has_media_sources(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_media_source {
            return has;
        }
        let has = self.sources.values().any(|s| {
            matches!(
                s,
                crate::style::source::Source::Image(_)
                    | crate::style::source::Source::Video(_)
                    | crate::style::source::Source::Canvas(_)
            )
        });
        guard.has_media_source = Some(has);
        has
    }

    /// Cached check for whether any layer in the style reads vector tile geometry.
    pub(crate) fn cached_has_vector_source_layers(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_vector_source_layers {
            return has;
        }
        let has = self.layers.iter().any(|layer| {
            !matches!(
                layer.type_.as_str(),
                "raster" | "hillshade" | "color-relief" | "background"
            )
        });
        guard.has_vector_source_layers = Some(has);
        has
    }

    /// Cached layer indices of all `"symbol"` layers in this style revision.
    pub(crate) fn cached_symbol_layer_indices(&self) -> Arc<[usize]> {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(indices) = &guard.symbol_layer_indices {
            return indices.clone();
        }
        let indices: Arc<[usize]> = self
            .layers
            .iter()
            .enumerate()
            .filter_map(|(idx, layer)| (layer.type_ == "symbol").then_some(idx))
            .collect::<Vec<_>>()
            .into();
        guard.symbol_layer_indices = Some(indices.clone());
        indices
    }

    /// Cached check for whether any non-hidden layer has a type in `types`.
    pub(crate) fn cached_has_visible_raster_type(&self, types: &[&str]) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_visible_raster_type {
            return has;
        }
        let has = self
            .layers
            .iter()
            .any(|layer| types.contains(&layer.type_.as_str()) && !layer.is_hidden());
        guard.has_visible_raster_type = Some(has);
        has
    }

    /// Cached check for whether the style declares any raster, DEM, image, video, or canvas source.
    #[cfg(feature = "raster")]
    pub(crate) fn cached_has_raster_or_media_sources(&self) -> bool {
        let mut guard = lock_unpoisoned(&self.revision_state.snapshots);
        if let Some(has) = guard.has_raster_or_media_sources {
            return has;
        }
        let has = self.sources.values().any(|s| {
            matches!(
                s,
                crate::style::source::Source::Raster(_)
                    | crate::style::source::Source::RasterDem(_)
                    | crate::style::source::Source::Image(_)
                    | crate::style::source::Source::Video(_)
                    | crate::style::source::Source::Canvas(_)
            )
        });
        guard.has_raster_or_media_sources = Some(has);
        has
    }
}
