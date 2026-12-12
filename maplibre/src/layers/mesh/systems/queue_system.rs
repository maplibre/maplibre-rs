//! Queues unclipped 3D landmark mesh [`LayerItem`]s with fine-first ancestor quadrant culling.

use std::ops::Range;

use rustc_hash::FxHashSet;

use super::render_commands::{DrawMeshColor, DrawMeshDepth, DrawMeshOpaque, DrawMeshStencilClear};
use crate::{
    context::MapContext,
    coords::{WorldTileCoords, EXTENT},
    io::tile_sources::TileKind,
    mesh::{style_has_mesh_layers, MeshBufferPool, MeshLayerBucketComponent},
    render::{
        eventually::{Eventually, Eventually::Initialized},
        render_phase::{
            DrawState, LayerDrawKind, LayerItem, MaskGroup, ProjectionBinding, RenderPhase,
            SortedRun, UNSET_ENTRY_SLOT,
        },
        tile_view_pattern::WgpuTileViewPattern,
    },
    schedule::system::SystemResult,
    style::layer::LayerPaint,
    tcs::tiles::{Tile, Tiles},
};

const PASS_KEY_DEPTH: f32 = 0.0;
const PASS_KEY_COLOR: f32 = 1.0;
const PASS_KEY_CLEAR: f32 = 2.0;

pub(crate) fn queue_system(
    MapContext {
        style,
        view_state,
        world,
        renderer,
        ..
    }: &mut MapContext,
) -> SystemResult {
    if !style_has_mesh_layers(style) || renderer.settings.buffer_pools.is_empty() {
        return Ok(());
    }
    let Some((Initialized(tile_view_pattern), Initialized(mesh_pool), layer_phase)) =
        world.resources.query_mut::<(
            &Eventually<WgpuTileViewPattern>,
            &Eventually<MeshBufferPool>,
            &mut RenderPhase<LayerItem>,
        )>()
    else {
        return Ok(());
    };

    let style_zoom = view_state.style_zoom().value();
    let pool_index = mesh_pool.as_ref();
    let active_shapes = collect_active_mesh_shapes(tile_view_pattern, pool_index, style_zoom);
    if active_shapes.is_empty() {
        return Ok(());
    }

    let mut queued: FxHashSet<(i32, WorldTileCoords, u32)> = FxHashSet::default();
    let mut cleared_layers: FxHashSet<crate::style::StyleLayerId> = FxHashSet::default();
    let mut runs_scratch: Vec<Range<u32>> = Vec::new();
    let mut descendants_scratch: Vec<WorldTileCoords> = Vec::new();

    for view_tile in tile_view_pattern.iter() {
        let target_z = u8::from(view_tile.coords().z);
        view_tile.render_kind(TileKind::Vector, |source_shape| {
            let coords = source_shape.coords();
            let Some(entries) = pool_index.get_layers(coords) else {
                return;
            };
            let shape_data = source_shape.draw_data();
            for (slot_idx, entry) in entries.iter().enumerate() {
                if !is_mesh_entry_visible(entry, style_zoom, target_z) {
                    continue;
                }
                let shape_key = (source_shape.wrap, coords, entry.style_layer.index);
                if !queued.insert(shape_key) {
                    continue;
                }
                collect_active_descendants(&active_shapes, shape_key, &mut descendants_scratch);
                let use_runs = if descendants_scratch.is_empty() {
                    false
                } else {
                    uncovered_feature_runs(
                        &world.tiles,
                        coords,
                        &entry.style_layer.id,
                        &descendants_scratch,
                        &mut runs_scratch,
                    );
                    if runs_scratch.is_empty() {
                        continue;
                    }
                    true
                };
                let entry_slot = u16::try_from(slot_idx).unwrap_or(UNSET_ENTRY_SLOT);
                let is_translucent = mesh_entry_is_translucent(&entry.style_layer, style_zoom);
                emit_mesh_items(
                    layer_phase,
                    &mut cleared_layers,
                    MeshEmitTarget {
                        entry,
                        entry_slot,
                        source_shape: shape_data,
                        is_translucent,
                        runs: use_runs.then_some(runs_scratch.as_slice()),
                    },
                );
            }
        });
    }
    Ok(())
}

fn collect_active_mesh_shapes(
    tile_view_pattern: &WgpuTileViewPattern,
    pool_index: &crate::render::resource::buffer_pool::RingIndex,
    style_zoom: f64,
) -> FxHashSet<(i32, WorldTileCoords, u32)> {
    let mut active = FxHashSet::default();
    for view_tile in tile_view_pattern.iter() {
        let target_z = u8::from(view_tile.coords().z);
        view_tile.render_kind(TileKind::Vector, |shape| {
            let Some(entries) = pool_index.get_layers(shape.coords()) else {
                return;
            };
            for entry in entries {
                if is_mesh_entry_visible(entry, style_zoom, target_z) {
                    active.insert((shape.wrap, shape.coords(), entry.style_layer.index));
                }
            }
        });
    }
    active
}

fn is_mesh_entry_visible(
    entry: &crate::render::resource::buffer_pool::IndexEntry,
    style_zoom: f64,
    target_z: u8,
) -> bool {
    if !entry
        .style_layer
        .is_visible_for_tile(style_zoom, u8::from(entry.coords.z), target_z)
    {
        return false;
    }
    match entry.style_layer.paint.as_ref() {
        Some(LayerPaint::Mesh(paint)) => {
            paint.has_per_feature_opacity() || paint.layer_opacity_at(style_zoom) > 0.0
        }
        _ => true,
    }
}

fn mesh_entry_is_translucent(layer: &crate::style::layer::StyleLayer, style_zoom: f64) -> bool {
    match layer.paint.as_ref() {
        Some(LayerPaint::Mesh(paint)) => {
            paint.has_per_feature_opacity() || paint.layer_opacity_at(style_zoom) < 0.999
        }
        _ => false,
    }
}

fn collect_active_descendants(
    active: &FxHashSet<(i32, WorldTileCoords, u32)>,
    (wrap, parent, layer_idx): (i32, WorldTileCoords, u32),
    out: &mut Vec<WorldTileCoords>,
) {
    out.clear();
    let parent_z = u8::from(parent.z);
    for &(w, cand, idx) in active {
        if w == wrap && idx == layer_idx && u8::from(cand.z) > parent_z {
            let dz = u8::from(cand.z) - parent_z;
            if (cand.x >> dz) == parent.x && (cand.y >> dz) == parent.y {
                out.push(cand);
            }
        }
    }
}

/// Keeps only ancestor features whose `(x, y)` bbox midpoint does not fall inside any active
/// descendant tile, merging contiguous index ranges to minimize draw calls.
fn uncovered_feature_runs(
    tiles: &Tiles,
    parent: WorldTileCoords,
    style_layer_id: &str,
    descendants: &[WorldTileCoords],
    out: &mut Vec<Range<u32>>,
) {
    out.clear();
    let Some(bucket) = tiles
        .query::<&MeshLayerBucketComponent>(parent)
        .and_then(|comp| {
            comp.layers
                .iter()
                .find(|layer| layer.style_layer_id == style_layer_id)
        })
    else {
        return;
    };
    let parent_z = u8::from(parent.z);
    for span in &bucket.features {
        let u = (f64::from(span.bbox_center[0]) / EXTENT).clamp(0.0, 1.0 - 1e-9);
        let v = (f64::from(span.bbox_center[1]) / EXTENT).clamp(0.0, 1.0 - 1e-9);
        let covered = descendants.iter().any(|desc| {
            let dz = u8::from(desc.z).saturating_sub(parent_z);
            let scale = 1_i32.checked_shl(u32::from(dz)).unwrap_or(1);
            let sub_x = (u * f64::from(scale)).floor() as i32;
            let sub_y = (v * f64::from(scale)).floor() as i32;
            desc.x == (parent.x << dz) + sub_x && desc.y == (parent.y << dz) + sub_y
        });
        if covered || span.index_range.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(prev) if prev.end == span.index_range.start => prev.end = span.index_range.end,
            _ => out.push(span.index_range.clone()),
        }
    }
}

struct MeshEmitTarget<'a> {
    entry: &'a crate::render::resource::buffer_pool::IndexEntry,
    entry_slot: u16,
    source_shape: crate::render::tile_view_pattern::ShapeDrawData,
    is_translucent: bool,
    runs: Option<&'a [Range<u32>]>,
}

fn make_mesh_item(
    target: &MeshEmitTarget<'_>,
    draw_function: &'static dyn crate::render::render_phase::Draw<LayerItem>,
    draw_kind: LayerDrawKind,
    run: Option<SortedRun>,
) -> LayerItem {
    LayerItem {
        projection: ProjectionBinding::View,
        draw_function,
        index: target.entry.style_layer.index,
        generate_borders: false,
        style_layer: target.entry.style_layer_id,
        entry_slot: target.entry_slot,
        tile: Tile {
            coords: target.entry.coords,
        },
        source_shape: target.source_shape,
        mask_group: MaskGroup::Unmasked,
        draw_kind,
        run,
    }
}

fn emit_opaque_mesh_items(phase: &mut RenderPhase<LayerItem>, target: &MeshEmitTarget<'_>) {
    match target.runs {
        Some(ranges) => {
            for r in ranges {
                phase.add(make_mesh_item(
                    target,
                    &DrawState::<LayerItem, DrawMeshOpaque>::INSTANCE,
                    LayerDrawKind::MeshOpaque,
                    Some(SortedRun {
                        key: 0.0,
                        start: r.start,
                        end: r.end,
                    }),
                ));
            }
        }
        None => phase.add(make_mesh_item(
            target,
            &DrawState::<LayerItem, DrawMeshOpaque>::INSTANCE,
            LayerDrawKind::MeshOpaque,
            None,
        )),
    }
}

fn emit_translucent_mesh_items(
    phase: &mut RenderPhase<LayerItem>,
    cleared_layers: &mut FxHashSet<crate::style::StyleLayerId>,
    target: &MeshEmitTarget<'_>,
) {
    let push_pair = |phase: &mut RenderPhase<LayerItem>, start: u32, end: u32| {
        phase.add(make_mesh_item(
            target,
            &DrawState::<LayerItem, DrawMeshDepth>::INSTANCE,
            LayerDrawKind::MeshDepth,
            Some(SortedRun {
                key: PASS_KEY_DEPTH,
                start,
                end,
            }),
        ));
        phase.add(make_mesh_item(
            target,
            &DrawState::<LayerItem, DrawMeshColor>::INSTANCE,
            LayerDrawKind::MeshColor,
            Some(SortedRun {
                key: PASS_KEY_COLOR,
                start,
                end,
            }),
        ));
    };
    match target.runs {
        Some(ranges) => {
            for r in ranges {
                push_pair(phase, r.start, r.end);
            }
        }
        None => push_pair(phase, 0, u32::MAX),
    }
    if cleared_layers.insert(target.entry.style_layer_id) {
        let mut clear = make_mesh_item(
            target,
            &DrawState::<LayerItem, DrawMeshStencilClear>::INSTANCE,
            LayerDrawKind::MeshStencilClear,
            Some(SortedRun {
                key: PASS_KEY_CLEAR,
                start: 0,
                end: 0,
            }),
        );
        clear.entry_slot = UNSET_ENTRY_SLOT;
        phase.add(clear);
    }
}

fn emit_mesh_items(
    phase: &mut RenderPhase<LayerItem>,
    cleared_layers: &mut FxHashSet<crate::style::StyleLayerId>,
    target: MeshEmitTarget<'_>,
) {
    if target.is_translucent {
        emit_translucent_mesh_items(phase, cleared_layers, &target);
    } else {
        emit_opaque_mesh_items(phase, &target);
    }
}
