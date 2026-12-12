struct Output {
    @location(0) out_color: vec4<f32>,
};

struct ExtrusionElevationUniforms {
    stop_count: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
    elevations: array<vec4<f32>, 16>,
    colors: array<vec4<f32>, 64>,
};

@group(1) @binding(0)
var<uniform> ramp: ExtrusionElevationUniforms;

fn stop_elevation(stop: u32) -> f32 {
    return ramp.elevations[stop / 4u][stop % 4u];
}

fn sample_elevation_ramp(elevation: f32) -> vec4<f32> {
    let count = ramp.stop_count;
    if count == 0u {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    if count == 1u {
        return ramp.colors[0];
    }
    var low = 0u;
    var high = count - 1u;
    while high - low > 1u {
        let middle = (low + high) / 2u;
        if elevation < stop_elevation(middle) {
            high = middle;
        } else {
            low = middle;
        }
    }
    let span = stop_elevation(high) - stop_elevation(low);
    var t = 0.0;
    if span > 0.0 {
        t = clamp((elevation - stop_elevation(low)) / span, 0.0, 1.0);
    }
    return mix(ramp.colors[low], ramp.colors[high], t);
}

fn shade_elevation_fragment(
    elevation_meters: f32,
    lighting_params: vec4<f32>,
    light_rgb: vec3<f32>,
) -> vec4<f32> {
    let sampled = sample_elevation_ramp(elevation_meters);
    let surface = sampled.rgb;
    let colorvalue = dot(surface, vec3<f32>(0.2126, 0.7152, 0.0722));
    let lit = surface + vec3<f32>(0.03);
    let intensity = lighting_params.y;
    var directional = mix(
        1.0 - intensity,
        max(1.0 - colorvalue + intensity, 1.0),
        lighting_params.x,
    );
    directional *= lighting_params.z;
    let rgb = clamp(
        lit * directional * light_rgb,
        mix(vec3<f32>(0.0), vec3<f32>(0.3), vec3<f32>(1.0) - light_rgb),
        vec3<f32>(1.0),
    );
    let alpha = lighting_params.w;
    return vec4<f32>(rgb * alpha, alpha);
}

fn apply_extrusion_ao(color: vec4<f32>, v_ao: vec3<f32>) -> vec4<f32> {
    if v_ao.y <= 0.0 {
        return color;
    }
    let t = smoothstep(0.0, max(v_ao.z, 0.001), max(v_ao.x, 0.0));
    let factor = mix(1.0, 1.0 - 0.5 * v_ao.y, 1.0 - t);
    return vec4<f32>(color.rgb * factor, color.a);
}

@fragment
fn main(
    @location(0) elevation_meters: f32,
    @location(1) lighting_params: vec4<f32>,
    @location(2) light_rgb: vec3<f32>,
    @location(3) v_ao: vec3<f32>,
    @location(4) horizon_distance: f32,
) -> Output {
    if horizon_distance < 0.0 {
        discard;
    }
    return Output(apply_extrusion_ao(
        shade_elevation_fragment(elevation_meters, lighting_params, light_rgb),
        v_ao,
    ));
}

@fragment
fn main_flat(
    @location(0) elevation_meters: f32,
    @location(1) lighting_params: vec4<f32>,
    @location(2) light_rgb: vec3<f32>,
    @location(3) v_ao: vec3<f32>,
) -> Output {
    return Output(apply_extrusion_ao(
        shade_elevation_fragment(elevation_meters, lighting_params, light_rgb),
        v_ao,
    ));
}
