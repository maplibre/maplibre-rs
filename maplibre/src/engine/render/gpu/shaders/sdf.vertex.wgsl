// @include projection.vertex.wgsl
// @include symbol_uniforms.wgsl

struct VertexOutput {
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) kind: u32,
    @location(2) size: f32,
    @location(3) opacity: f32,
    @location(4) horizon_distance: f32,
    @location(5) @interpolate(flat) fill: vec4<f32>,
    @location(6) @interpolate(flat) halo: vec4<f32>,
    @location(7) @interpolate(flat) metrics: vec4<f32>,
    @builtin(position) position: vec4<f32>,
};

struct SymbolTileUniform {
    transform: mat4x4<f32>,
    tile_mercator_coords: vec4<f32>,
    viewport_and_zoom: vec4<f32>,
};

@group(2) @binding(0) var scene_depth: texture_2d<f32>;
@group(2) @binding(1) var<uniform> symbol_fade: vec4<f32>;
@group(3) @binding(0) var<uniform> tile: SymbolTileUniform;

fn quad_corner_offset_uv(
    vertex_idx: u32,
    a_anchor_c0: vec4<i32>,
    a_c1_c2: vec4<i32>,
    a_uv_rect: vec4<u32>,
    c3_packed: i32,
) -> vec4<f32> {
    if vertex_idx == 1u {
        return vec4<f32>(vec2<f32>(a_c1_c2.xy), f32(a_uv_rect.z), f32(a_uv_rect.y));
    }
    if vertex_idx == 2u || vertex_idx == 4u {
        return vec4<f32>(vec2<f32>(a_c1_c2.zw), vec2<f32>(a_uv_rect.zw));
    }
    if vertex_idx == 5u {
        let c3_x = (c3_packed << 16u) >> 16u;
        let c3_y = c3_packed >> 16u;
        return vec4<f32>(f32(c3_x), f32(c3_y), f32(a_uv_rect.x), f32(a_uv_rect.w));
    }
    return vec4<f32>(vec2<f32>(a_anchor_c0.zw), vec2<f32>(a_uv_rect.xy));
}

fn anchor_visibility(clip: vec4<f32>) -> f32 {
    if clip.w <= 0.0 || clip.z < 0.0 || clip.z > clip.w { return 0.0; }
    let bypass = clamp(symbol_fade.z, 0.0, 1.0);
    if bypass >= 0.999 { return 1.0; }
    let size = vec2<i32>(textureDimensions(scene_depth));
    let screen = (clip.xy / clip.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * vec2<f32>(size);
    let pixel = vec2<i32>(floor(screen));
    if any(pixel < vec2<i32>(0)) || any(pixel >= size) { return 1.0; }
    var surface = textureLoad(scene_depth, pixel, 0).r;
    let limit = size - vec2<i32>(1);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            surface = min(surface, textureLoad(scene_depth, clamp(pixel + vec2<i32>(x, y), vec2<i32>(0), limit), 0).r);
        }
    }
    let anchor = clip.z / clip.w;
    let tolerance = max(abs(anchor) * 4e-3, 1e-8);
    let occ = smoothstep(-tolerance, tolerance, anchor + tolerance - surface);
    return mix(occ, 1.0, bypass);
}

@vertex
fn main(
    @builtin(vertex_index) vertex_idx: u32,
    @location(0) a_anchor_c0: vec4<i32>,
    @location(1) a_c1_c2: vec4<i32>,
    @location(2) a_uv_rect: vec4<u32>,
    @location(3) a_c3_px_off: vec2<i32>,
    @location(4) a_meta_height: vec2<u32>,
    @location(5) packed: vec4<u32>,
    @location(6) pose_xy: vec2<f32>,
    @location(7) style_fill: vec4<f32>,
    @location(8) style_halo: vec4<f32>,
) -> VertexOutput {
    let kind_rad = a_meta_height.x & 0xffffu;
    let kind = kind_rad & 3u;
    let target_opacity = f32(packed.w & 0xffu) / 255.0;
    let start_opacity = f32((packed.w >> 8u) & 0xffu) / 255.0;
    let style_opacity = f32((packed.w >> 16u) & 0xffu) / 255.0;
    let start_ticks = (packed.z >> 16u) | ((packed.x >> 29u) << 16u);
    let start_time_ms = f32(start_ticks) * 4.0;
    let fade_alpha = select(
        clamp((symbol_fade.x - start_time_ms) / max(symbol_fade.y, 0.001), 0.0, 1.0),
        1.0,
        symbol_fade.y <= 0.0,
    );
    let fade_opacity = mix(start_opacity, target_opacity, fade_alpha);
    if fade_opacity <= 0.001 || style_opacity <= 0.0 {
        return VertexOutput(
            vec2<f32>(0.0),
            kind,
            0.0,
            0.0,
            -1.0,
            vec4<f32>(0.0),
            vec4<f32>(0.0),
            vec4<f32>(0.0),
            vec4<f32>(2.0, 2.0, 2.0, 1.0),
        );
    }
    let corner_data = quad_corner_offset_uv(vertex_idx, a_anchor_c0, a_c1_c2, a_uv_rect, a_c3_px_off.x);
    let corner_offset_q5 = corner_data.xy;
    let corner_uv = corner_data.zw;
    let viewport_width = tile.viewport_and_zoom.x;
    let viewport_height = tile.viewport_and_zoom.y;
    let zoom_factor = tile.viewport_and_zoom.z;
    let tile_mercator_coords = tile.tile_mercator_coords;
    let transform = tile.transform;

    let has_pose = ((packed.x >> 28u) & 1u) != 0u;
    let is_text = kind == 0u || kind == 3u;
    let size_and_rise = unpack2x16float(packed.y);
    let metrics = vec4<f32>(
        size_and_rise.x,
        f32((packed.x >> 20u) & 0xffu) * 0.0625,
        f32(packed.w >> 24u) * 0.0625,
        style_opacity,
    );
    let ground_elev = f32((i32(packed.x) << 12u) >> 12u) * 0.0625;
    let pose_angle = f32(packed.z & 0xffffu) * (PROJECTION_TWO_PI / 65536.0);
    let pose_rise = size_and_rise.y;
    let px_off_x = (a_c3_px_off.y << 16u) >> 16u;
    let px_off_y = a_c3_px_off.y >> 16u;
    let height_offset = bitcast<f32>(a_meta_height.y);
    var alignment = select(symbol.icon_layout, symbol.text_layout, is_text);
    if !is_text && !has_pose && (packed.z & 1u) != 0u {
        alignment.x = select(0.0, 1.0, (packed.z & 2u) != 0u);
        alignment.y = select(0.0, 1.0, (packed.z & 4u) != 0u);
    }
    let anchor = vec2<f32>(a_anchor_c0.xy) + select(vec2<f32>(0.0), pose_xy, has_pose);
    let label_elevation = ground_elev * alignment.w + height_offset;
    let elevation = label_elevation + select(0.0, pose_rise, has_pose) * alignment.w;
    let sp = tile_surface_point(anchor, tile_mercator_coords);
    let sym_scale = project_symbol_scale_from_cos_lat(sp.cos_lat);
    let projected = project_tile_position_3d_from_surface(
        sp,
        vec3<f32>(anchor, elevation),
        transform,
        tile_mercator_coords,
    );
    var label_clip = projected.clip_position;
    if has_pose {
        label_clip = project_tile_position_3d(
            vec3<f32>(vec2<f32>(a_anchor_c0.xy), label_elevation), transform, tile_mercator_coords).clip_position;
    }
    let label_w = label_clip.w;
    let distance_ratio = select(projection.transition_and_padding.y / max(label_w, 1e-6),
        label_w / max(projection.transition_and_padding.y, 1e-6), alignment.x > 0.5);
    let perspective_ratio = select(clamp(0.5 + 0.5 * distance_ratio, 0.0, 4.0),
        1.0, projection.globe_circle.z > 0.5 || projection.transition_and_padding.w > 0.5);
    let size = metrics.x * perspective_ratio;
    let scale = select(size, size / 24.0, is_text);
    var world_angle = 0.0;
    if projection.transition_and_padding.w > 0.5 {
        let c = projected.clip_position;
        let transition = projection.transition_and_padding.x;
        var d_top = projection.main_matrix
            * vec4<f32>(sp.surface * (100.0 / max(projection.transition_and_padding.z, 1.0)), 0.0);
        if transition <= 0.0 {
            d_top = transform * vec4<f32>(0.0, 0.0, 100.0, 0.0);
        } else if transition < 1.0 {
            d_top = mix(transform * vec4<f32>(0.0, 0.0, 100.0, 0.0), d_top, transition);
        }
        let c_w2 = max(c.w * c.w, 1e-12);
        var up = (d_top.xy * c.w - c.xy * d_top.w) / c_w2
            * vec2<f32>(viewport_width, -viewport_height);
        if length(up) < 0.01 {
            let d_north = project_tile_tangent_from_surface(
                sp,
                elevation,
                vec2<f32>(0.0, -16.0),
                transform,
                tile_mercator_coords,
            );
            up = (d_north.xy * c.w - c.xy * d_north.w) / c_w2
                * vec2<f32>(viewport_width, -viewport_height);
        }
        world_angle = atan2(up.y, up.x) + PROJECTION_PI * 0.5;
    }
    let anchor_angle = select(0.0, f32(a_meta_height.x >> 16u) * (PROJECTION_TWO_PI / 65536.0), alignment.y > 0.5);
    var angle = alignment.z + select(anchor_angle, pose_angle, has_pose);
    if alignment.y > 0.5 {
        let clip = projected.clip_position;
        let tangent = project_tile_tangent_from_surface(
            sp,
            elevation,
            vec2<f32>(cos(angle), sin(angle)),
            transform,
            tile_mercator_coords,
        );
        let delta = (tangent.xy * clip.w - clip.xy * tangent.w) / max(clip.w * clip.w, 1e-12)
            * vec2<f32>(viewport_width, -viewport_height);
        if alignment.x < 0.5 { angle = atan2(delta.y, delta.x); }
        let keep_upright = select(symbol.placement.w, symbol.placement.z, is_text);
        if keep_upright > 0.5 && !has_pose && dot(delta, vec2<f32>(cos(world_angle), sin(world_angle))) < 0.0 { angle += PROJECTION_PI; }
    }
    if alignment.x < 0.5 && alignment.y < 0.5 { angle += world_angle; }
    let rotation = mat2x2<f32>(cos(angle), sin(angle), -sin(angle), cos(angle));
    let centre = vec2<f32>(f32(px_off_x) / 32.0, 0.0);
    let anchor_shift = select(vec2<f32>(0.0), pose_xy * scale, !has_pose);
    let local = select(
        corner_offset_q5 / 32.0 * scale + vec2<f32>(f32(px_off_x), f32(px_off_y)) / 16.0 + anchor_shift,
        (corner_offset_q5 / 32.0 - centre) * scale,
        has_pose);
    let offset = rotation * local;
    var position = projected.clip_position;
    if alignment.x > 0.5 {
        let tile_offset = offset * 8.0 * zoom_factor * sym_scale;
        position = project_tile_position_3d(vec3<f32>(anchor + tile_offset, elevation), transform, tile_mercator_coords).clip_position;
    } else {
        position.x += offset.x * 2.0 / viewport_width * position.w;
        position.y -= offset.y * 2.0 / viewport_height * position.w;
    }
    let shift = select(symbol.translate.zw, symbol.translate.xy, is_text);
    position.x += shift.x * 2.0 / viewport_width * position.w;
    position.y -= shift.y * 2.0 / viewport_height * position.w;
    let depth_clipped = alignment.x < 0.5 && (position.z < 0.0 || position.z > position.w);
    position.z += max(abs(position.z) * 2e-5, 1e-10);
    var near_visibility = 1.0;
    if alignment.x > 0.5 {
        let radius = (f32(kind_rad >> 2u) / 16.0) * scale * 8.0 * zoom_factor * sym_scale;
        let dx = project_tile_tangent_from_surface(
            sp,
            elevation,
            vec2<f32>(radius, 0.0),
            transform,
            tile_mercator_coords,
        );
        let dy = project_tile_tangent_from_surface(
            sp,
            elevation,
            vec2<f32>(0.0, radius),
            transform,
            tile_mercator_coords,
        );
        let depth_radius = abs(dx.w) + abs(dy.w);
        near_visibility = select(0.0, 1.0, projected.clip_position.w - depth_radius > 0.0);
    }
    let visibility = fade_opacity * metrics.w * near_visibility * anchor_visibility(label_clip);
    if visibility <= 0.001 || projected.clip_position.w <= 0.0 || projected.horizon_distance < 0.0 || depth_clipped {
        position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return VertexOutput(corner_uv / symbol.atlas.xy, kind, size,
        visibility, projected.horizon_distance, style_fill, style_halo, metrics, position);
}

@vertex
fn flat_main(
    @builtin(vertex_index) vertex_idx: u32,
    @location(0) a_anchor_c0: vec4<i32>,
    @location(1) a_c1_c2: vec4<i32>,
    @location(2) a_uv_rect: vec4<u32>,
    @location(3) a_c3_px_off: vec2<i32>,
    @location(4) a_meta_height: vec2<u32>,
    @location(5) packed: vec4<u32>,
    @location(6) pose_xy: vec2<f32>,
    @location(7) style_fill: vec4<f32>,
    @location(8) style_halo: vec4<f32>,
) -> VertexOutput {
    let kind_rad = a_meta_height.x & 0xffffu;
    let kind = kind_rad & 3u;
    let target_opacity = f32(packed.w & 0xffu) / 255.0;
    let start_opacity = f32((packed.w >> 8u) & 0xffu) / 255.0;
    let style_opacity = f32((packed.w >> 16u) & 0xffu) / 255.0;
    let start_ticks = (packed.z >> 16u) | ((packed.x >> 29u) << 16u);
    let start_time_ms = f32(start_ticks) * 4.0;
    let fade_alpha = select(
        clamp((symbol_fade.x - start_time_ms) / max(symbol_fade.y, 0.001), 0.0, 1.0),
        1.0,
        symbol_fade.y <= 0.0,
    );
    let fade_opacity = mix(start_opacity, target_opacity, fade_alpha);
    if fade_opacity <= 0.001 || style_opacity <= 0.0 {
        return VertexOutput(
            vec2<f32>(0.0),
            kind,
            0.0,
            0.0,
            -1.0,
            vec4<f32>(0.0),
            vec4<f32>(0.0),
            vec4<f32>(0.0),
            vec4<f32>(2.0, 2.0, 2.0, 1.0),
        );
    }
    let corner_data = quad_corner_offset_uv(vertex_idx, a_anchor_c0, a_c1_c2, a_uv_rect, a_c3_px_off.x);
    let corner_offset_q5 = corner_data.xy;
    let corner_uv = corner_data.zw;
    let viewport_width = tile.viewport_and_zoom.x;
    let viewport_height = tile.viewport_and_zoom.y;
    let zoom_factor = tile.viewport_and_zoom.z;
    let transform = tile.transform;

    let has_pose = ((packed.x >> 28u) & 1u) != 0u;
    let is_text = kind == 0u || kind == 3u;
    let size_and_rise = unpack2x16float(packed.y);
    let metrics = vec4<f32>(
        size_and_rise.x,
        f32((packed.x >> 20u) & 0xffu) * 0.0625,
        f32(packed.w >> 24u) * 0.0625,
        style_opacity,
    );
    let ground_elev = f32((i32(packed.x) << 12u) >> 12u) * 0.0625;
    let pose_angle = f32(packed.z & 0xffffu) * (PROJECTION_TWO_PI / 65536.0);
    let pose_rise = size_and_rise.y;
    let px_off_x = (a_c3_px_off.y << 16u) >> 16u;
    let px_off_y = a_c3_px_off.y >> 16u;
    let height_offset = bitcast<f32>(a_meta_height.y);
    var alignment = select(symbol.icon_layout, symbol.text_layout, is_text);
    if !is_text && !has_pose && (packed.z & 1u) != 0u {
        alignment.x = select(0.0, 1.0, (packed.z & 2u) != 0u);
        alignment.y = select(0.0, 1.0, (packed.z & 4u) != 0u);
    }
    let anchor = vec2<f32>(a_anchor_c0.xy) + select(vec2<f32>(0.0), pose_xy, has_pose);
    let label_elevation = ground_elev * alignment.w + height_offset;
    let elevation = label_elevation + select(0.0, pose_rise, has_pose) * alignment.w;
    let projected_clip = transform * vec4<f32>(anchor, elevation, 1.0);
    var label_clip = projected_clip;
    if has_pose {
        label_clip = transform * vec4<f32>(vec2<f32>(a_anchor_c0.xy), label_elevation, 1.0);
    }
    let label_w = label_clip.w;
    let distance_ratio = select(projection.transition_and_padding.y / max(label_w, 1e-6),
        label_w / max(projection.transition_and_padding.y, 1e-6), alignment.x > 0.5);
    let perspective_ratio = select(clamp(0.5 + 0.5 * distance_ratio, 0.0, 4.0),
        1.0, projection.globe_circle.z > 0.5 || projection.transition_and_padding.w > 0.5);
    let size = metrics.x * perspective_ratio;
    let scale = select(size, size / 24.0, is_text);
    var world_angle = 0.0;
    if projection.transition_and_padding.w > 0.5 {
        let top = transform * vec4<f32>(anchor, elevation + 100.0, 1.0);
        let proj_w2 = max(projected_clip.w * projected_clip.w, 1e-12);
        var up = (top.xy * projected_clip.w - projected_clip.xy * top.w) / proj_w2
            * vec2<f32>(viewport_width, -viewport_height);
        if length(up) < 0.01 {
            let north = transform * vec4<f32>(anchor + vec2<f32>(0.0, -16.0), elevation, 1.0);
            up = (north.xy * projected_clip.w - projected_clip.xy * north.w) / proj_w2
                * vec2<f32>(viewport_width, -viewport_height);
        }
        world_angle = atan2(up.y, up.x) + PROJECTION_PI * 0.5;
    }
    let anchor_angle = select(0.0, f32(a_meta_height.x >> 16u) * (PROJECTION_TWO_PI / 65536.0), alignment.y > 0.5);
    var angle = alignment.z + select(anchor_angle, pose_angle, has_pose);
    if alignment.y > 0.5 {
        let clip = projected_clip;
        let tangent = transform * vec4<f32>(cos(angle), sin(angle), 0.0, 0.0);
        let delta = (tangent.xy * clip.w - clip.xy * tangent.w) / max(clip.w * clip.w, 1e-12)
            * vec2<f32>(viewport_width, -viewport_height);
        if alignment.x < 0.5 { angle = atan2(delta.y, delta.x); }
        let keep_upright = select(symbol.placement.w, symbol.placement.z, is_text);
        if keep_upright > 0.5 && !has_pose && dot(delta, vec2<f32>(cos(world_angle), sin(world_angle))) < 0.0 { angle += PROJECTION_PI; }
    }
    if alignment.x < 0.5 && alignment.y < 0.5 { angle += world_angle; }
    let rotation = mat2x2<f32>(cos(angle), sin(angle), -sin(angle), cos(angle));
    let centre = vec2<f32>(f32(px_off_x) / 32.0, 0.0);
    let anchor_shift = select(vec2<f32>(0.0), pose_xy * scale, !has_pose);
    let local = select(
        corner_offset_q5 / 32.0 * scale + vec2<f32>(f32(px_off_x), f32(px_off_y)) / 16.0 + anchor_shift,
        (corner_offset_q5 / 32.0 - centre) * scale,
        has_pose);
    let offset = rotation * local;
    var position = projected_clip;
    if alignment.x > 0.5 {
        let tile_offset = offset * 8.0 * zoom_factor;
        position = transform * vec4<f32>(anchor + tile_offset, elevation, 1.0);
    } else {
        position.x += offset.x * 2.0 / viewport_width * position.w;
        position.y -= offset.y * 2.0 / viewport_height * position.w;
    }
    let shift = select(symbol.translate.zw, symbol.translate.xy, is_text);
    position.x += shift.x * 2.0 / viewport_width * position.w;
    position.y -= shift.y * 2.0 / viewport_height * position.w;
    let depth_clipped = alignment.x < 0.5 && (position.z < 0.0 || position.z > position.w);
    position.z += max(abs(position.z) * 2e-5, 1e-10);
    var near_visibility = 1.0;
    if alignment.x > 0.5 {
        let radius = (f32(kind_rad >> 2u) / 16.0) * scale * 8.0 * zoom_factor;
        let x = transform * vec4<f32>(anchor + vec2<f32>(radius, 0.0), elevation, 1.0);
        let y = transform * vec4<f32>(anchor + vec2<f32>(0.0, radius), elevation, 1.0);
        let depth_radius = abs(x.w - projected_clip.w) + abs(y.w - projected_clip.w);
        near_visibility = select(0.0, 1.0, projected_clip.w - depth_radius > 0.0);
    }
    let visibility = fade_opacity * metrics.w * near_visibility * anchor_visibility(label_clip);
    if visibility <= 0.001 || projected_clip.w <= 0.0 || depth_clipped {
        position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return VertexOutput(corner_uv / symbol.atlas.xy, kind, size,
        visibility, 1.0, style_fill, style_halo, metrics, position);
}
