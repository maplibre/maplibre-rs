struct DashUniforms {
    params: vec4<f32>,
    fade: vec4<f32>,
    extra: vec4<f32>,
};

@group(1) @binding(0) var dash_texture: texture_2d<f32>;
@group(1) @binding(1) var dash_sampler: sampler;
@group(1) @binding(2) var<uniform> dash_period: DashUniforms;
@group(1) @binding(3) var ramp_texture: texture_2d<f32>;
@group(1) @binding(4) var ramp_sampler: sampler;

struct FragmentInput {
    @location(0) v_color: vec4<f32>,
    @location(1) v_normal: vec2<f32>,
    @location(2) v_width2: vec2<f32>,
    @location(3) v_gamma_scale: f32,
    @location(4) horizon_distance: f32,
    @location(5) tile_x: f32,
    @location(6) @interpolate(flat) clip_antimeridian: u32,
    @location(7) dash: vec2<f32>,
    @location(8) progress: f32,
    @location(9) across: f32,
    @location(10) blur: f32,
    @location(11) @interpolate(flat) floor_width: f32,
    @location(12) tile_bounds: vec4<f32>,
};

struct Output {
    @location(0) out_color: vec4<f32>,
};

fn eval_line_fragment(in: FragmentInput, check_bounds: bool) -> Output {
    // The distance from the line changes by this many nominal pixels per screen pixel, which
    // is how much the map-space line has narrowed or widened; the edge feather scales with it.
    let nominal_distance = length(in.v_normal) * in.v_width2.x;
    let gamma_scale = select(
        clamp(length(vec2<f32>(dpdx(nominal_distance), dpdy(nominal_distance))), 0.25, 64.0),
        in.v_gamma_scale,
        in.v_gamma_scale > 0.0,
    );

    let is_pattern = dash_period.params.y > 1.5;
    let is_gradient = dash_period.params.y > 0.5 && !is_pattern;

    // Uniform branch: solid lines and pattern lines skip dash_texture sampling completely.
    var dash_alpha = 1.0;
    let to_period = dash_period.params.x;
    let from_period = dash_period.fade.x;
    if !is_pattern && (to_period > 0.0 || from_period > 0.0) {
        let dash_scale = max(dash_period.params.w, 1e-6);
        let round_dash = dash_period.params.z > 0.5;
        let dual_rows = dash_period.extra.y > 0.5;
        let local_v = select(0.5, (7.5 - 7.0 * clamp(in.across, -1.0, 1.0)) / 15.0, round_dash);
        let from_v = select(local_v, local_v * 0.5, dual_rows);
        let to_v = select(local_v, local_v * 0.5 + 0.5, dual_rows);

        let from_scaled = max(from_period * dash_period.fade.y, 1e-6);
        let to_scaled = max(to_period * dash_period.fade.z, 1e-6);
        let mix_t = clamp(dash_period.fade.w, 0.0, 1.0);

        var distance_sample = 1.0;
        var active_period_scaled = to_scaled;
        if mix_t >= 1.0 {
            if to_period > 0.0 {
                distance_sample = textureSample(
                    dash_texture,
                    dash_sampler,
                    vec2<f32>(in.dash.x / (to_scaled * dash_scale), to_v),
                ).r;
            }
            active_period_scaled = to_scaled;
        } else if mix_t <= 0.0 {
            if from_period > 0.0 {
                distance_sample = textureSample(
                    dash_texture,
                    dash_sampler,
                    vec2<f32>(in.dash.x / (from_scaled * dash_scale), from_v),
                ).r;
            }
            active_period_scaled = from_scaled;
        } else {
            var dist_a = 1.0;
            if from_period > 0.0 {
                dist_a = textureSample(
                    dash_texture,
                    dash_sampler,
                    vec2<f32>(in.dash.x / (from_scaled * dash_scale), from_v),
                ).r;
            }
            var dist_b = 1.0;
            if to_period > 0.0 {
                dist_b = textureSample(
                    dash_texture,
                    dash_sampler,
                    vec2<f32>(in.dash.x / (to_scaled * dash_scale), to_v),
                ).r;
            }
            distance_sample = mix(dist_a, dist_b, mix_t);
            active_period_scaled = select(
                max(from_scaled, to_scaled),
                min(from_scaled, to_scaled),
                from_period > 0.0 && to_period > 0.0,
            );
        }

        // A gradient line's dash edge is a smoothstep over a thirtysecond of the pattern's width in
        // alpha units, as GL JS draws it; other dashes ramp over a pixel.
        let edge = 1.0 / max(active_period_scaled * in.floor_width, 1e-6);
        let gradient_alpha = smoothstep(0.5 - edge, 0.5 + edge, distance_sample);
        dash_alpha = select(
            clamp(
                0.5 + (distance_sample * 255.0 - 128.0) / 254.0 * active_period_scaled * dash_scale * in.dash.y,
                0.0,
                1.0,
            ),
            gradient_alpha,
            is_gradient,
        );
    }

    // A line on the terrain or an unmasked 2D flat line clips directly to its `[0, 4096)` tile bounds.
    let in_bounds = !check_bounds
        || (!any(in.tile_bounds < vec4<f32>(0.0)) && !any(in.tile_bounds >= vec4<f32>(4096.0)));
    let in_horizon = in.horizon_distance >= 0.0;
    let in_antimeridian = in.clip_antimeridian == 0u || (in.tile_x >= 0.0 && in.tile_x < 4096.0);
    let visible = in_bounds && in_horizon && in_antimeridian;

    // Calculate the antialiasing fade factor
    let blur2 = (in.blur + 1.0) * gamma_scale;
    let denom = max(blur2, 1e-6);
    let alpha = clamp(min(nominal_distance - (in.v_width2.y - blur2), in.v_width2.x - nominal_distance) / denom, 0.0, 1.0);

    // Uniform branch: plain lines skip ramp_texture sampling and log2 completely.
    var out_rgb = in.v_color.rgb;
    var coverage = in.v_color.a * alpha * dash_alpha;
    if is_pattern {
        // A pattern repeats along the line with its height fitted to the line's width.
        let along = fract(in.dash.x / dash_period.params.z * dash_period.params.w / (dash_period.params.y - 2.0));
        // The image spans the pattern less a texel of its own edge on every side, as GL JS
        // pads each image in its atlas.
        let dimensions = vec2<f32>(textureDimensions(ramp_texture));
        let uv = (vec2<f32>(along, 0.5 - 0.5 * in.across) * (dimensions + vec2<f32>(2.0)) - vec2<f32>(1.0)) / dimensions;
        let texel = textureSample(ramp_texture, ramp_sampler, uv);
        // The pattern is premultiplied, so filtering does not fringe its edges; blending
        // takes straight colours.
        out_rgb = texel.rgb / max(texel.a, 1e-4);
        coverage = texel.a * in.v_color.a * alpha;
    } else if is_gradient {
        // A stepped gradient's ramp covers the progress on a logarithmic scale.
        let stepped = dash_period.params.y > 1.2 && dash_period.params.y < 1.3;
        let clamped_progress = clamp(in.progress, 0.0, 1.0);
        let ramp_position = select(
            clamped_progress,
            log2(clamped_progress * 1048576.0 + 1.0) / 20.0,
            stepped,
        );
        let ramp_width = f32(textureDimensions(ramp_texture).x);
        let ramp_u = (ramp_position * (ramp_width - 1.0) + 0.5) / ramp_width;
        let ramp = textureSample(ramp_texture, ramp_sampler, vec2<f32>(ramp_u, 0.5));
        out_rgb = ramp.rgb / max(ramp.a, 1e-4);
        coverage *= ramp.a;
    }
    let final_alpha = select(0.0, coverage, visible && (is_gradient || coverage >= 0.01));
    return Output(vec4<f32>(out_rgb, final_alpha));
}

@fragment
fn main(in: FragmentInput) -> Output {
    return eval_line_fragment(in, false);
}

@fragment
fn main_clipped(in: FragmentInput) -> Output {
    return eval_line_fragment(in, true);
}
