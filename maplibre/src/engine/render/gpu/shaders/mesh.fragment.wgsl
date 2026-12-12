struct Output {
    @location(0) out_color: vec4<f32>,
};

fn shade_mesh_fragment(
    v_color: vec4<f32>,
    v_normal: vec3<f32>,
    v_light_dir_intensity: vec4<f32>,
    v_light_rgb: vec3<f32>,
    front_facing: bool,
) -> vec4<f32> {
    let raw_n = normalize(v_normal);
    let n = select(-raw_n, raw_n, front_facing);
    let intensity = v_light_dir_intensity.w;
    let surface = v_color.rgb;
    let colorvalue = dot(surface, vec3<f32>(0.2126, 0.7152, 0.0722));
    let lit = surface + vec3<f32>(0.03);
    let ndotl = clamp(dot(n, v_light_dir_intensity.xyz), 0.0, 1.0);
    let directional = mix(1.0 - intensity, max(1.0 - colorvalue + intensity, 1.0), ndotl);
    let rgb = clamp(
        lit * directional * v_light_rgb,
        mix(vec3<f32>(0.0), vec3<f32>(0.3), vec3<f32>(1.0) - v_light_rgb),
        vec3<f32>(1.0),
    );
    return vec4<f32>(rgb * v_color.a, v_color.a);
}

@fragment
fn main(
    @builtin(front_facing) front_facing: bool,
    @location(0) v_color: vec4<f32>,
    @location(1) v_normal: vec3<f32>,
    @location(2) @interpolate(flat) v_light_dir_intensity: vec4<f32>,
    @location(3) @interpolate(flat) v_light_rgb: vec3<f32>,
    @location(4) horizon_distance: f32,
) -> Output {
    if horizon_distance < 0.0 {
        discard;
    }
    return Output(shade_mesh_fragment(
        v_color,
        v_normal,
        v_light_dir_intensity,
        v_light_rgb,
        front_facing,
    ));
}

@fragment
fn main_flat(
    @builtin(front_facing) front_facing: bool,
    @location(0) v_color: vec4<f32>,
    @location(1) v_normal: vec3<f32>,
    @location(2) @interpolate(flat) v_light_dir_intensity: vec4<f32>,
    @location(3) @interpolate(flat) v_light_rgb: vec3<f32>,
) -> Output {
    return Output(shade_mesh_fragment(
        v_color,
        v_normal,
        v_light_dir_intensity,
        v_light_rgb,
        front_facing,
    ));
}

@fragment
fn depth_flat() -> Output {
    return Output(vec4<f32>(0.0));
}

@fragment
fn depth_globe(
    @location(4) horizon_distance: f32,
) -> Output {
    if horizon_distance < 0.0 {
        discard;
    }
    return Output(vec4<f32>(0.0));
}
