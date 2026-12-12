struct Output {
    @location(0) out_color: vec4<f32>,
};

@fragment
fn main(
    @location(0) v_color: vec4<f32>,
) -> Output {
    return Output(vec4<f32>(v_color.rgb * v_color.a, v_color.a));
}

@fragment
fn main_clipped(
    @location(0) v_color: vec4<f32>,
    @location(1) v_tile_pos: vec2<f32>,
) -> Output {
    if v_tile_pos.x < 0.0 || v_tile_pos.x >= 4096.0 || v_tile_pos.y < 0.0 || v_tile_pos.y >= 4096.0 {
        discard;
    }
    return Output(vec4<f32>(v_color.rgb * v_color.a, v_color.a));
}
