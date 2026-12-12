// @include projection.vertex.wgsl

struct DepthVertexOutput {
    @location(4) horizon_distance: f32,
    @builtin(position) @invariant position: vec4<f32>,
};

struct FlatDepthVertexOutput {
    @builtin(position) @invariant position: vec4<f32>,
};

struct ColorVertexOutput {
    @location(0) v_color: vec4<f32>,
    @location(1) v_normal: vec3<f32>,
    @location(2) @interpolate(flat) v_light_dir_intensity: vec4<f32>,
    @location(3) @interpolate(flat) v_light_rgb: vec3<f32>,
    @location(4) horizon_distance: f32,
    @builtin(position) @invariant position: vec4<f32>,
};

struct FlatColorVertexOutput {
    @location(0) v_color: vec4<f32>,
    @location(1) v_normal: vec3<f32>,
    @location(2) @interpolate(flat) v_light_dir_intensity: vec4<f32>,
    @location(3) @interpolate(flat) v_light_rgb: vec3<f32>,
    @builtin(position) @invariant position: vec4<f32>,
};

fn decode_octahedral_normal(oct: vec2<f32>) -> vec3<f32> {
    var n = vec3<f32>(oct.x, oct.y, 1.0 - abs(oct.x) - abs(oct.y));
    if n.z < 0.0 {
        let sx = select(-1.0, 1.0, n.x >= 0.0);
        let sy = select(-1.0, 1.0, n.y >= 0.0);
        let ox = (1.0 - abs(n.y)) * sx;
        let oy = (1.0 - abs(n.x)) * sy;
        n.x = ox;
        n.y = oy;
    }
    return normalize(n);
}

fn resolve_mesh_surface_color(
    color: vec4<f32>,
    light_color: vec4<f32>,
    paint: vec4<f32>,
) -> vec4<f32> {
    let per_feature_opacity = light_color.a < 0.5;
    let surface = select(color.rgb * color.a, color.rgb, per_feature_opacity);
    let alpha = select(paint.x, clamp(color.a * paint.x, 0.0, 1.0), per_feature_opacity);
    return vec4<f32>(surface, alpha);
}

@vertex
fn main(
    @location(0) v_pos: vec2<f32>,
    @location(1) v_elev: f32,
    @location(3) v_normal_oct: vec2<f32>,
    @location(2) tile_mercator_coords: vec4<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(12) light_color: vec4<f32>,
    @location(13) paint: vec4<f32>,
    @location(14) light_position: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> ColorVertexOutput {
    if light_color.a < 0.5 && color.a <= 0.001 {
        return ColorVertexOutput(
            vec4<f32>(0.0),
            vec3<f32>(0.0, 0.0, 1.0),
            vec4<f32>(0.0),
            vec3<f32>(0.0),
            -1.0,
            vec4<f32>(2.0, 2.0, 2.0, 1.0),
        );
    }
    let projected = project_tile_position_3d(
        vec3<f32>(v_pos + layer_translate, v_elev),
        mat4x4<f32>(translate1, translate2, translate3, translate4),
        tile_mercator_coords,
    );
    return ColorVertexOutput(
        resolve_mesh_surface_color(color, light_color, paint),
        decode_octahedral_normal(v_normal_oct),
        vec4<f32>(light_position.xyz, paint.z),
        light_color.rgb,
        projected.horizon_distance,
        projected.clip_position,
    );
}

@vertex
fn flat_main(
    @location(0) v_pos: vec2<f32>,
    @location(1) v_elev: f32,
    @location(3) v_normal_oct: vec2<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(12) light_color: vec4<f32>,
    @location(13) paint: vec4<f32>,
    @location(14) light_position: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> FlatColorVertexOutput {
    if light_color.a < 0.5 && color.a <= 0.001 {
        return FlatColorVertexOutput(
            vec4<f32>(0.0),
            vec3<f32>(0.0, 0.0, 1.0),
            vec4<f32>(0.0),
            vec3<f32>(0.0),
            vec4<f32>(2.0, 2.0, 2.0, 1.0),
        );
    }
    let clip = mat4x4<f32>(translate1, translate2, translate3, translate4)
        * vec4<f32>(v_pos + layer_translate, v_elev, 1.0);
    return FlatColorVertexOutput(
        resolve_mesh_surface_color(color, light_color, paint),
        decode_octahedral_normal(v_normal_oct),
        vec4<f32>(light_position.xyz, paint.z),
        light_color.rgb,
        clip,
    );
}

@vertex
fn depth_main(
    @location(0) v_pos: vec2<f32>,
    @location(1) v_elev: f32,
    @location(2) tile_mercator_coords: vec4<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(12) light_color: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> DepthVertexOutput {
    if light_color.a < 0.5 && color.a <= 0.001 {
        return DepthVertexOutput(-1.0, vec4<f32>(2.0, 2.0, 2.0, 1.0));
    }
    let projected = project_tile_position_3d(
        vec3<f32>(v_pos + layer_translate, v_elev),
        mat4x4<f32>(translate1, translate2, translate3, translate4),
        tile_mercator_coords,
    );
    return DepthVertexOutput(projected.horizon_distance, projected.clip_position);
}

@vertex
fn flat_depth_main(
    @location(0) v_pos: vec2<f32>,
    @location(1) v_elev: f32,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(12) light_color: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> FlatDepthVertexOutput {
    if light_color.a < 0.5 && color.a <= 0.001 {
        return FlatDepthVertexOutput(vec4<f32>(2.0, 2.0, 2.0, 1.0));
    }
    let clip = mat4x4<f32>(translate1, translate2, translate3, translate4)
        * vec4<f32>(v_pos + layer_translate, v_elev, 1.0);
    return FlatDepthVertexOutput(clip);
}
