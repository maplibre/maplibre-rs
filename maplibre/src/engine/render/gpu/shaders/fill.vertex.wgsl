// @include projection.vertex.wgsl

struct VertexOutput {
    @location(0)  v_color: vec4<f32>,
    @builtin(position) position: vec4<f32>,
};

@vertex
fn main(
    @location(0) position: vec2<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) tile_mercator_coords: vec4<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(9) zoom_factor: f32,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    // Tile-space z is elevation in metres; fills clip against the globe horizon via Z.
    let z = 0.0;
    let width = 3.0 * zoom_factor;

    let projected = project_tile_position(
        vec3<f32>(position + layer_translate + normal * width, z),
        mat4x4<f32>(translate1, translate2, translate3, translate4),
        tile_mercator_coords,
    );
    var final_position = projected.clip_position;
    final_position.z = globe_clip_z(projected.horizon_distance, final_position.w);

    return VertexOutput(color, final_position);
}

@vertex
fn main_compact(
    @location(0) position_i16: vec2<i32>,
    @location(2) tile_mercator_coords: vec4<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    let projected = project_tile_position(
        vec3<f32>(vec2<f32>(position_i16) + layer_translate, 0.0),
        mat4x4<f32>(translate1, translate2, translate3, translate4),
        tile_mercator_coords,
    );
    var final_position = projected.clip_position;
    final_position.z = globe_clip_z(projected.horizon_distance, final_position.w);

    return VertexOutput(color, final_position);
}

@vertex
fn main_compact_outlined(
    @location(0) pos_normal_i16: vec4<i32>,
    @location(2) tile_mercator_coords: vec4<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(9) zoom_factor: f32,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    let position = vec2<f32>(pos_normal_i16.xy);
    let normal = vec2<f32>(pos_normal_i16.zw) * (1.0 / 2048.0);
    let projected = project_tile_position(
        vec3<f32>(position + layer_translate + normal * (3.0 * zoom_factor), 0.0),
        mat4x4<f32>(translate1, translate2, translate3, translate4),
        tile_mercator_coords,
    );
    var final_position = projected.clip_position;
    final_position.z = globe_clip_z(projected.horizon_distance, final_position.w);

    return VertexOutput(color, final_position);
}
