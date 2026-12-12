//! Per-frame advancement of active style paint transitions.

use std::time::Duration;

use rustc_hash::FxHashSet;

use crate::{
    context::MapContext,
    io::{
        tile_retry::{self, RequestKind},
        tile_sources::TileKind,
    },
    render::{
        eventually::{Eventually, Eventually::Initialized},
        frame_signals,
        tile_view_pattern::WgpuTileViewPattern,
    },
    schedule::system::SystemResult,
    style::{layer::LayerPaint, Style, StyleLayerId},
    tcs::world::World,
    vector::{upload_system::style_refresh::DirtyVectorStyle, VectorBufferPool},
};

#[derive(Default)]
struct TransitionClock {
    last_frame_time: Option<Duration>,
}

/// Advances any in-flight [`crate::style::Style`] paint transitions by the elapsed frame time
/// and keeps the frame loop animating until every active transition has settled.
pub(crate) fn style_transition_system(context: &mut MapContext) -> SystemResult {
    let now = context.frame_time();
    let fade_enabled = !context
        .world
        .resources
        .get::<crate::sdf::PlacementConfig>()
        .is_some_and(|cfg| cfg.fade_duration.is_zero());
    let style_zoom = context.view_state.style_zoom().value();
    let resident_extrusions = resident_extrusion_layers(&context.world, &context.style);
    let paint_changed = context
        .world
        .resources
        .get_or_init_mut::<crate::style::paint_transitions::PaintTransitionState>()
        .update_with_resident(&context.style, style_zoom, now, fade_enabled, |id| {
            resident_extrusions.contains(&id)
        });
    let paint_active = context
        .world
        .resources
        .get::<crate::style::paint_transitions::PaintTransitionState>()
        .is_some_and(crate::style::paint_transitions::PaintTransitionState::is_active);

    if !context.style.has_active_transitions() {
        context
            .world
            .resources
            .get_or_init_mut::<TransitionClock>()
            .last_frame_time = Some(now);
        if paint_active {
            frame_signals::keep_animating(&mut context.world);
        } else if paint_changed {
            frame_signals::mark_dirty(&mut context.world);
        }
        return Ok(());
    }

    let previous = {
        let clock = context.world.resources.get_or_init_mut::<TransitionClock>();
        clock.last_frame_time.replace(now)
    };
    let delta_ms = previous
        .map(|prev| now.saturating_sub(prev).as_secs_f64() * 1000.0)
        .unwrap_or(0.0);

    if delta_ms > 0.0 {
        let change = context.style.advance_transitions(delta_ms);
        if !change.layers.is_empty() || !change.removed_layers.is_empty() {
            DirtyVectorStyle::mark_style_edit(&mut context.world, change.layers.iter().cloned());
        }
        if change.redraw_tiles {
            tile_retry::refresh(&mut context.world, RequestKind::Vector);
        }
    }

    if context.style.has_active_transitions() || paint_active {
        frame_signals::keep_animating(&mut context.world);
    } else {
        frame_signals::mark_dirty(&mut context.world);
    }
    Ok(())
}

fn resident_extrusion_layers(world: &World, style: &Style) -> FxHashSet<StyleLayerId> {
    let mut resident = FxHashSet::default();
    if !style
        .layers
        .iter()
        .any(|l| !l.is_hidden() && matches!(l.paint, Some(LayerPaint::FillExtrusion(_))))
    {
        return resident;
    }
    let Some(Initialized(tile_view_pattern)) =
        world.resources.get::<Eventually<WgpuTileViewPattern>>()
    else {
        return resident;
    };
    let Some(Initialized(buffer_pool)) = world.resources.get::<Eventually<VectorBufferPool>>()
    else {
        return resident;
    };
    let pool_index = buffer_pool.as_ref();
    for view_tile in tile_view_pattern.iter() {
        view_tile.render_kind(TileKind::Vector, |shape| {
            if let Some(entries) = pool_index.get_layers(shape.coords()) {
                for entry in entries {
                    if matches!(entry.style_layer.paint, Some(LayerPaint::FillExtrusion(_))) {
                        resident.insert(entry.style_layer_id);
                    }
                }
            }
        });
    }
    resident
}
