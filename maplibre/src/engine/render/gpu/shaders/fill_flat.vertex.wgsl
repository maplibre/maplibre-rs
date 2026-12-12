struct VertexOutput {
    @location(0) v_color: vec4<f32>,
    @location(1) v_tile_pos: vec2<f32>,
    @builtin(position) position: vec4<f32>,
};

@vertex
fn main(
    @location(0) position: vec2<f32>,
    @location(1) normal: vec2<f32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(9) zoom_factor: f32,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    let pos = position + layer_translate + normal * (3.0 * zoom_factor);
    let is_pole = abs(pos.y + 32768.0) < 0.5 || abs(pos.y - 32767.0) < 0.5;
    let clip = mat4x4<f32>(translate1, translate2, translate3, translate4) * vec4<f32>(pos, 0.0, 1.0);
    return VertexOutput(color, pos, vec4<f32>(clip.xy, select(0.5, -0.5, is_pole) * clip.w, clip.w));
}

@vertex
fn main_compact(
    @location(0) position_i16: vec2<i32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    let pos = vec2<f32>(position_i16) + layer_translate;
    let is_pole = abs(pos.y + 32768.0) < 0.5 || abs(pos.y - 32767.0) < 0.5;
    let clip = mat4x4<f32>(translate1, translate2, translate3, translate4) * vec4<f32>(pos, 0.0, 1.0);
    return VertexOutput(color, pos, vec4<f32>(clip.xy, select(0.5, -0.5, is_pole) * clip.w, clip.w));
}

@vertex
fn main_compact_outlined(
    @location(0) pos_normal_i16: vec4<i32>,
    @location(4) translate1: vec4<f32>,
    @location(5) translate2: vec4<f32>,
    @location(6) translate3: vec4<f32>,
    @location(7) translate4: vec4<f32>,
    @location(8) color: vec4<f32>,
    @location(9) zoom_factor: f32,
    @location(15) layer_translate: vec2<f32>,
) -> VertexOutput {
    let normal = vec2<f32>(pos_normal_i16.zw) * (1.0 / 2048.0);
    let pos = vec2<f32>(pos_normal_i16.xy) + layer_translate + normal * (3.0 * zoom_factor);
    let is_pole = abs(pos.y + 32768.0) < 0.5 || abs(pos.y - 32767.0) < 0.5;
    let clip = mat4x4<f32>(translate1, translate2, translate3, translate4) * vec4<f32>(pos, 0.0, 1.0);
    return VertexOutput(color, pos, vec4<f32>(clip.xy, select(0.5, -0.5, is_pole) * clip.w, clip.w));
}
