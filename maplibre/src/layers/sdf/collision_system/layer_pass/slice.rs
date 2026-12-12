//! Resumable feature-level slicing over a single symbol style layer's sorted features.

use super::{
    super::{policy::rules, temporal},
    anchors::{ordered_features, tile_culled_on_flat_mercator},
    empty_metadata, write_feature_metadata, LayerFrame,
};
use crate::{
    render::{camera::ViewProjection, shaders::SDFShaderFeatureMetadata},
    sdf::{
        collision_grid::CollisionGrid,
        paint::SymbolUniforms,
        placement::{LinePoses, TileProjector},
        query::PlacedSymbols,
    },
    style::StyleLayerId,
};

#[cfg(target_arch = "wasm32")]
const FEATURE_BATCH_CHECK: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const FEATURE_BATCH_CHECK: usize = 32;

/// In-progress placement state across a style layer's visible tiles.
pub(in crate::layers::sdf::collision_system) struct LayerSliceProgress {
    ordered: Vec<(usize, usize, bool)>,
    projectors: Vec<Option<TileProjector>>,
    cursor: usize,
    pub(in crate::layers::sdf::collision_system) metadata: Vec<Vec<SDFShaderFeatureMetadata>>,
    pub(in crate::layers::sdf::collision_system) outcomes: super::family::Outcomes,
}

/// Shared read-only frame and layer inputs for stepping a symbol slice.
pub(in crate::layers::sdf::collision_system) struct SliceStepContext<'a> {
    pub(in crate::layers::sdf::collision_system) world: &'a crate::tcs::world::World,
    pub(in crate::layers::sdf::collision_system) view_state:
        &'a crate::render::view_state::ViewState,
    pub(in crate::layers::sdf::collision_system) projection:
        &'a crate::render::projection::ShaderProjectionData,
    pub(in crate::layers::sdf::collision_system) layers:
        &'a [Option<&'a crate::sdf::SymbolLayerData>],
    pub(in crate::layers::sdf::collision_system) style_layer_id: StyleLayerId,
    pub(in crate::layers::sdf::collision_system) paint: &'a crate::style::layer::SymbolPaint,
    pub(in crate::layers::sdf::collision_system) zoom_limits: [f64; 2],
    pub(in crate::layers::sdf::collision_system) in_zoom_range: bool,
    pub(in crate::layers::sdf::collision_system) perspective_density: bool,
    pub(in crate::layers::sdf::collision_system) camera_filter:
        Option<&'a crate::style::filter::Filter>,
    pub(in crate::layers::sdf::collision_system) promote_id_key: Option<&'a str>,
}

/// Mutable placement outputs updated across sliced symbol steps.
pub(in crate::layers::sdf::collision_system) struct SlicePlacementState<'a> {
    pub(in crate::layers::sdf::collision_system) boxes: &'a mut CollisionGrid,
    pub(in crate::layers::sdf::collision_system) placed: &'a mut PlacedSymbols,
    pub(in crate::layers::sdf::collision_system) history: &'a mut temporal::PlacementHistory,
    pub(in crate::layers::sdf::collision_system) scratch:
        &'a mut super::super::upload_diff::MetadataScratchPool,
}

impl LayerSliceProgress {
    pub(in crate::layers::sdf::collision_system) fn start(
        world: &crate::tcs::world::World,
        (view_state, gpu_vp, projection): (
            &crate::render::view_state::ViewState,
            ViewProjection,
            &crate::render::projection::ShaderProjectionData,
        ),
        (layers, layer_id, perspective_density): (
            &[&crate::sdf::SymbolLayerData],
            StyleLayerId,
            bool,
        ),
        paint: &crate::style::layer::SymbolPaint,
        history: &temporal::PlacementHistory,
    ) -> Self {
        let metadata: Vec<_> = layers.iter().map(|layer| empty_metadata(layer)).collect();
        let outcomes: super::family::Outcomes = (0..layers.len()).map(|_| Vec::new()).collect();
        let style_zoom = view_state.style_zoom().value();
        let view_zoom = view_state.zoom();
        let uniforms = SymbolUniforms::new(paint, style_zoom, [1, 1]);
        let has_terrain_or_height = world
            .resources
            .get::<crate::terrain::coverage::TerrainCoverageIndex>()
            .is_some()
            || paint.uses_shared_height();
        let projectors: Vec<_> = layers
            .iter()
            .map(|layer| TileProjector::new(layer.coords, gpu_vp, view_zoom, projection))
            .collect();
        let has_data_driven_icon_alignment =
            crate::sdf::paint::has_data_driven_icon_alignment(paint);
        let culled: Vec<bool> = layers
            .iter()
            .zip(projectors.iter())
            .map(|(layer, projector)| {
                tile_culled_on_flat_mercator(
                    layer,
                    layer_id,
                    (view_state, projection, projector.as_ref()),
                    &uniforms,
                    (has_terrain_or_height, has_data_driven_icon_alignment),
                    history,
                )
            })
            .collect();
        if culled.iter().all(|&c| c) {
            return Self {
                ordered: Vec::new(),
                projectors,
                cursor: 0,
                metadata,
                outcomes,
            };
        }
        let ordered = ordered_features(
            layers,
            layer_id,
            &culled,
            history,
            perspective_density.then_some((view_state, projection, &projectors)),
        )
        .into_iter()
        .filter_map(|(pos, feat_idx, feature, was_visible)| {
            (!feature.fallback).then_some((pos, feat_idx, was_visible))
        })
        .collect();
        Self {
            ordered,
            projectors,
            cursor: 0,
            metadata,
            outcomes,
        }
    }

    /// Advances feature placement until complete (`true`) or `should_yield()` triggers (`false`).
    pub(in crate::layers::sdf::collision_system) fn step(
        &mut self,
        ctx: SliceStepContext<'_>,
        mut state: SlicePlacementState<'_>,
        mut should_yield: impl FnMut() -> bool,
    ) -> bool {
        if self.cursor >= self.ordered.len() {
            return true;
        }
        let frame = build_layer_frame(&ctx);
        let opacity_overrides = ctx
            .world
            .resources
            .get::<crate::style::paint_transitions::PaintTransitionState>()
            .map_or([None, None], |t| {
                [
                    t.get(
                        ctx.style_layer_id,
                        crate::style::paint_transitions::TrackedPaintProp::TextOpacity,
                    ),
                    t.get(
                        ctx.style_layer_id,
                        crate::style::paint_transitions::TrackedPaintProp::IconOpacity,
                    ),
                ]
            });
        let mut processed_in_step = 0_usize;
        while self.cursor < self.ordered.len() {
            if processed_in_step > 0
                && processed_in_step.is_multiple_of(FEATURE_BATCH_CHECK)
                && should_yield()
            {
                return false;
            }
            let Some(&(position, feature_index, was_visible)) = self.ordered.get(self.cursor)
            else {
                break;
            };
            self.cursor += 1;
            processed_in_step += 1;

            let Some(layer) = ctx.layers.get(position).copied().flatten() else {
                continue;
            };
            let filter_suppressed = ctx
                .camera_filter
                .zip(layer.features.get(feature_index))
                .is_some_and(|(filter, feature)| {
                    let pitch_deg = ctx.view_state.camera().get_pitch().0.to_degrees();
                    let bearing_deg = ctx.view_state.camera().get_bearing().0.to_degrees();
                    let id = crate::style::feature_state::resolve_effective_expr_id(
                        feature.data.id,
                        &feature.data.properties,
                        ctx.promote_id_key,
                    );
                    !filter.evaluate_with_camera(
                        &crate::style::filter::FeatureContext {
                            properties: &feature.data.properties,
                            geometry_type: feature.data.geometry_type,
                            id,
                            zoom: f64::from(u8::from(layer.coords.z)),
                        },
                        pitch_deg,
                        bearing_deg,
                    )
                });
            self.place_fallback_chain(
                (&frame, opacity_overrides),
                (
                    position,
                    layer,
                    feature_index,
                    was_visible,
                    filter_suppressed,
                ),
                &mut state,
            );
        }
        true
    }

    fn place_fallback_chain(
        &mut self,
        (frame, opacity_overrides): (&LayerFrame<'_>, [Option<f32>; 2]),
        (position, layer, feature_index, was_visible, initial_suppressed): (
            usize,
            &crate::sdf::SymbolLayerData,
            usize,
            bool,
            bool,
        ),
        state: &mut SlicePlacementState<'_>,
    ) {
        let zoom = frame.view_state.style_zoom().value();
        let Some(initial_feature) = layer.features.get(feature_index) else {
            return;
        };
        let mut next = Some((
            feature_index,
            initial_feature,
            was_visible,
            initial_suppressed,
        ));
        while let Some((index, feature, was_visible, suppressed)) = next.take() {
            let projector = self.projectors.get(position).and_then(Option::as_ref);
            let feat_frame = LayerFrame {
                projector,
                uniforms: if frame.has_data_driven_sizes {
                    frame
                        .uniforms
                        .with_feature_sizes(frame.paint, &feature.data.properties, zoom)
                } else {
                    frame.uniforms
                },
                ..*frame
            };
            let outcome = feat_frame.place_feature(
                (layer, feature, index, was_visible, suppressed),
                (&mut *state.boxes, &mut *state.placed, &mut *state.history),
            );
            let poses = match &outcome.line {
                Some(LinePoses::Poses(poses)) => Some(poses.clone()),
                _ => None,
            };
            record_feature_outcome(
                (&mut self.metadata, &mut self.outcomes),
                FeatureOutcomeRecord {
                    position,
                    index,
                    layer,
                    feature,
                    zoom,
                    outcome: &outcome,
                    poses,
                    paint: frame.paint,
                    constant: frame.constant_styles,
                    opacity_overrides,
                },
                state.scratch,
            );
            next = layer
                .features
                .get(index + 1)
                .filter(|other| other.fallback)
                .map(|other| {
                    (
                        index + 1,
                        other,
                        state
                            .history
                            .was_visible(frame.style_layer_id, layer.coords, other),
                        suppressed || outcome.placed,
                    )
                });
        }
    }

    pub(in crate::layers::sdf::collision_system) fn recycle(
        self,
        scratch: &mut super::super::upload_diff::MetadataScratchPool,
    ) {
        for buf in self.metadata {
            scratch.recycle(buf);
        }
    }
}

fn record_feature_outcome(
    (tile_metadata, tile_outcomes): (
        &mut [Vec<SDFShaderFeatureMetadata>],
        &mut super::family::Outcomes,
    ),
    record: FeatureOutcomeRecord<'_>,
    scratch: &mut super::super::upload_diff::MetadataScratchPool,
) {
    let FeatureOutcomeRecord {
        position,
        index,
        layer,
        feature,
        zoom,
        outcome,
        poses,
        paint,
        constant,
        opacity_overrides,
    } = record;
    if let Some(meta) = tile_metadata.get_mut(position) {
        if (!outcome.ramps[0].is_hidden() || !outcome.ramps[1].is_hidden()) && meta.capacity() == 0
        {
            *meta = scratch.acquire();
        }
        write_feature_metadata(
            layer,
            feature,
            (outcome.ramps, outcome.text_shift, outcome.anchor),
            outcome.ground,
            poses.as_deref(),
            (paint, zoom, constant, opacity_overrides, meta),
        );
    }
    if !outcome.ramps[0].is_hidden() || !outcome.ramps[1].is_hidden() {
        if let Some(outcomes) = tile_outcomes.get_mut(position) {
            if outcomes.is_empty() {
                outcomes.resize_with(layer.features.len(), || None);
            }
            if let Some(slot) = outcomes.get_mut(index) {
                *slot = Some(super::family::Outcome {
                    ramps: outcome.ramps,
                    text_shift: outcome.text_shift,
                    anchor: outcome.anchor,
                    ground: outcome.ground,
                    poses,
                });
            }
        }
    }
}

struct FeatureOutcomeRecord<'a> {
    position: usize,
    index: usize,
    layer: &'a crate::sdf::SymbolLayerData,
    feature: &'a crate::sdf::Feature,
    zoom: f64,
    outcome: &'a super::FeaturePlacement,
    poses: Option<Vec<crate::sdf::line_glyphs::GlyphPose>>,
    paint: &'a crate::style::layer::SymbolPaint,
    constant: super::metadata::ConstantFeatureStyles,
    opacity_overrides: [Option<f32>; 2],
}

fn build_layer_frame<'a>(ctx: &'a SliceStepContext<'a>) -> LayerFrame<'a> {
    let zoom = ctx.view_state.style_zoom().value();
    let has_data_driven_icon_alignment =
        crate::sdf::paint::has_data_driven_icon_alignment(ctx.paint);
    let has_data_driven_sizes = ctx
        .paint
        .text_size
        .as_ref()
        .is_some_and(|s| !s.is_feature_constant())
        || ctx
            .paint
            .compiled_property::<f32>("icon-size")
            .is_some_and(|s| !s.is_feature_constant())
        || has_data_driven_icon_alignment;
    let has_terrain_or_height = ctx
        .world
        .resources
        .get::<crate::terrain::coverage::TerrainCoverageIndex>()
        .is_some()
        || ctx.paint.uses_shared_height();
    let repeat_distance = f64::from(ctx.paint.number(
        "symbol-spacing",
        &crate::style::expression::FeatureProperties::default(),
        zoom,
        super::super::temporal::repeat_spacing::MIN_REPEAT_DISTANCE as f32,
    ))
    .clamp(
        1.0,
        super::super::temporal::repeat_spacing::MIN_REPEAT_DISTANCE,
    );
    LayerFrame {
        world: ctx.world,
        view_state: ctx.view_state,
        projection: ctx.projection,
        projector: None,
        style_layer_id: ctx.style_layer_id,
        paint: ctx.paint,
        uniforms: SymbolUniforms::new(ctx.paint, zoom, [1, 1]),
        constant_styles: super::metadata::ConstantFeatureStyles::for_layer(ctx.paint, zoom),
        zoom_limits: ctx.zoom_limits,
        in_zoom_range: ctx.in_zoom_range,
        perspective_density: ctx.perspective_density,
        glyphs_stay_upright: crate::sdf::paint::glyphs_stay_upright(ctx.paint, zoom),
        has_data_driven_sizes,
        has_data_driven_icon_alignment,
        has_terrain_or_height,
        has_icon_text_fit: ctx.paint.properties.contains_key("icon-text-fit"),
        constant_rules: rules::PlacementRules::constant_for_layer(ctx.paint, zoom),
        visibility_policy: ctx
            .world
            .resources
            .get::<crate::sdf::visibility::SymbolVisibility>(),
        repeat_distance,
    }
}
