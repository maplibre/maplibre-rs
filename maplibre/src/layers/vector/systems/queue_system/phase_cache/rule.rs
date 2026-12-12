//! Compiled per-layer visibility, pattern, and source-zoom predicates for [`super::VectorQueueScratch`].

use crate::style::{
    layer::{LayerPaint, PatternName, StyleLayer},
    paint_transitions::PaintTransitionState,
    property::StyleProperty,
    source::Source,
    Style, StyleLayerId,
};

pub(super) struct CompiledLayerRule {
    pub(super) id: StyleLayerId,
    pub(super) index: u32,
    pub(super) minzoom: Option<f64>,
    pub(super) maxzoom: Option<f64>,
    pub(super) source_maxzoom: Option<u8>,
    pub(super) is_elevation_color_extrusion: bool,
    pub(super) is_translucent_extrusion: bool,
    pub(super) is_unclipped_3d: bool,
    pub(super) is_unclipped_fine_first: bool,
    pub(super) is_overlay_line: bool,
    pub(super) is_drapeable: bool,
    pub(super) is_heatmap: bool,
    pub(super) is_extrusion_handoff_base: bool,
    pattern_prop: Option<StyleProperty<PatternName>>,
    missing_pattern_prop: Option<StyleProperty<PatternName>>,
    opacity_prop: Option<StyleProperty<f32>>,
    width_prop: Option<StyleProperty<f32>>,
}

fn layer_source_maxzoom(layer: &StyleLayer, style: &Style) -> Option<u8> {
    let source = layer
        .source
        .as_deref()
        .and_then(|name| style.sources.get(name))?;
    match source {
        Source::Vector(v) => v.maxzoom,
        Source::GeoJson(g) => Some(
            g.maxzoom
                .unwrap_or(crate::style::source::GEOJSON_DEFAULT_MAXZOOM)
                .min(crate::style::source::GEOJSON_MAX_TILED_ZOOM),
        ),
        _ => None,
    }
}

impl CompiledLayerRule {
    pub(super) fn from_layer(layer: &StyleLayer, style: &Style) -> Self {
        let structure_kind = crate::vector::structures::kind(layer);
        let is_translucent_extrusion = matches!(
            &layer.paint,
            Some(LayerPaint::FillExtrusion(paint)) if paint.fill_extrusion_translucent == Some(true)
        );
        let is_elevation_color_extrusion = matches!(
            &layer.paint,
            Some(LayerPaint::FillExtrusion(paint)) if paint.uses_elevation_color()
        );
        let is_unclipped_fine_first = matches!(
            structure_kind,
            Some(
                crate::vector::structures::StructureKind::Marker
                    | crate::vector::structures::StructureKind::ElevatedLine
            )
        );
        let is_overlay_line = matches!(
            structure_kind,
            Some(crate::vector::structures::StructureKind::Overlay)
        );
        let is_unclipped_3d = is_translucent_extrusion || is_unclipped_fine_first;
        let is_drapeable = crate::terrain::is_drapeable(&layer.type_)
            && layer.layer_blend().is_normal()
            && structure_kind.is_none();
        let raw_pattern = match &layer.paint {
            Some(LayerPaint::Fill(fill)) => fill.fill_pattern.as_ref(),
            Some(LayerPaint::Line(line)) => line.line_pattern.as_ref(),
            Some(LayerPaint::FillExtrusion(extrusion)) => extrusion.fill_extrusion_pattern.as_ref(),
            Some(LayerPaint::Background(background)) => background.background_pattern.as_ref(),
            _ => None,
        };
        let pattern_prop = raw_pattern.map(StyleProperty::<PatternName>::parse);
        let missing_pattern_prop = pattern_prop
            .as_ref()
            .filter(|prop| prop.is_feature_constant())
            .cloned();
        let (raw_opacity, raw_width) = if layer.transitions.is_empty() {
            match &layer.paint {
                Some(LayerPaint::Fill(p)) => (p.fill_opacity.as_ref(), None),
                Some(LayerPaint::Line(p)) => (p.line_opacity.as_ref(), p.line_width.as_ref()),
                Some(LayerPaint::FillExtrusion(p)) => (p.fill_extrusion_opacity.as_ref(), None),
                _ => (None, None),
            }
        } else {
            (None, None)
        };

        Self {
            id: layer.layer_id(),
            index: layer.index,
            minzoom: layer.minzoom,
            maxzoom: layer.maxzoom,
            source_maxzoom: layer_source_maxzoom(layer, style),
            is_elevation_color_extrusion,
            is_translucent_extrusion,
            is_unclipped_3d,
            is_unclipped_fine_first,
            is_overlay_line,
            is_drapeable,
            is_heatmap: layer.type_ == "heatmap",
            is_extrusion_handoff_base: crate::style::layer::classify::is_extrusion_handoff_base(
                layer,
                &style.layers,
            ),
            pattern_prop,
            missing_pattern_prop,
            opacity_prop: raw_opacity.filter(|p| p.is_feature_constant()).cloned(),
            width_prop: raw_width.filter(|p| p.is_feature_constant()).cloned(),
        }
    }

    #[inline]
    pub(super) fn has_zoom_dependent_prop(&self) -> bool {
        let prop_var = |p: Option<&StyleProperty<f32>>| p.is_some_and(|v| !v.is_zoom_constant());
        let pat_var =
            |p: Option<&StyleProperty<PatternName>>| p.is_some_and(|v| !v.is_zoom_constant());
        pat_var(self.pattern_prop.as_ref())
            || pat_var(self.missing_pattern_prop.as_ref())
            || prop_var(self.opacity_prop.as_ref())
            || prop_var(self.width_prop.as_ref())
    }

    #[inline]
    pub(super) fn is_visible_at(&self, zoom: f64) -> bool {
        self.minzoom.is_none_or(|min| min <= 0.0 || zoom >= min)
            && self.maxzoom.is_none_or(|max| zoom < max)
    }

    pub(super) fn push_zoom_breakpoints(&self, out: &mut Vec<f64>) {
        if let Some(min) = self.minzoom.filter(|z| z.is_finite() && *z > 0.0) {
            out.push(min);
        }
        if let Some(max) = self.maxzoom.filter(|z| z.is_finite()) {
            out.push(max);
        }
    }

    #[inline]
    pub(super) fn is_zero_opacity(
        &self,
        zoom: f64,
        transitions: Option<&PaintTransitionState>,
    ) -> bool {
        let zero = |prop: Option<&StyleProperty<f32>>| {
            prop.is_some_and(|p| p.evaluate_at_zoom(zoom).is_some_and(|v| v <= 0.0))
        };
        let op_zero = transitions
            .and_then(|t| t.layer_opacity(self.id))
            .map_or_else(|| zero(self.opacity_prop.as_ref()), |op| op <= 0.0);
        op_zero || zero(self.width_prop.as_ref())
    }

    #[inline]
    pub(super) fn has_pattern(&self, has_per_feature: bool, zoom: f64) -> bool {
        has_per_feature
            || self.pattern_prop.as_ref().is_some_and(|prop| {
                prop.evaluate_at_zoom(zoom)
                    .is_some_and(|name| !name.0.is_empty())
            })
    }

    #[inline]
    pub(super) fn names_missing_image(&self, style: &Style, zoom: f64) -> bool {
        self.missing_pattern_prop.as_ref().is_some_and(|prop| {
            prop.evaluate_at_zoom(zoom)
                .is_none_or(|name| !style.images.contains_key(&name.0))
        })
    }
}
