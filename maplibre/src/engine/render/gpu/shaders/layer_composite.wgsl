// Composites an isolated layer color target onto the frame using W3C blend modes.

struct CompositeUniforms {
    mode: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
};

@group(0) @binding(0)
var t_layer: texture_2d<f32>;
@group(0) @binding(1)
var t_backdrop: texture_2d<f32>;
@group(0) @binding(2)
var<uniform> composite: CompositeUniforms;

@vertex
fn vs(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vertex_index << 1u) & 2u);
    let y = f32(vertex_index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn clip_color(color: vec3<f32>) -> vec3<f32> {
    var c = color;
    let l = lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    if (n < 0.0) {
        c = l + (c - l) * l / max(l - n, 1e-6);
    }
    if (x > 1.0) {
        c = l + (c - l) * (1.0 - l) / max(x - l, 1e-6);
    }
    return c;
}

fn set_lum(c: vec3<f32>, l: f32) -> vec3<f32> {
    return clip_color(c + (l - lum(c)));
}

fn sat(c: vec3<f32>) -> f32 {
    return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b);
}

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    if (x > n) {
        return (c - n) * s / (x - n);
    }
    return vec3<f32>(0.0);
}

fn blend_straight(cs: vec3<f32>, cb: vec3<f32>, mode: u32) -> vec3<f32> {
    if (mode == 3u) {
        return set_lum(cs, lum(cb));
    }
    if (mode == 4u) {
        return set_lum(cb, lum(cs));
    }
    if (mode == 10u) {
        let d = mix(sqrt(cb), ((16.0 * cb - 12.0) * cb + 4.0) * cb, step(cb, vec3<f32>(0.25)));
        let darkened = cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb);
        let lightened = cb + (2.0 * cs - 1.0) * (d - cb);
        return mix(darkened, lightened, step(vec3<f32>(0.5), cs));
    }
    if (mode == 11u) {
        return min(vec3<f32>(1.0), cb / max(1.0 - cs, vec3<f32>(1e-6)));
    }
    if (mode == 12u) {
        return 1.0 - min(vec3<f32>(1.0), (1.0 - cb) / max(cs, vec3<f32>(1e-6)));
    }
    if (mode == 13u) {
        return set_lum(set_sat(cs, sat(cb)), lum(cb));
    }
    return set_lum(set_sat(cb, sat(cs)), lum(cb));
}

fn composite_premul(src: vec4<f32>, dst: vec4<f32>, mode: u32) -> vec4<f32> {
    let inv_dst_a = 1.0 - dst.a;
    let inv_src_a = 1.0 - src.a;
    var co: vec3<f32>;
    if (mode == 1u) {
        co = inv_dst_a * src.rgb + inv_src_a * dst.rgb + src.rgb * dst.rgb;
    } else if (mode == 2u || mode == 5u) {
        var screen = step(vec3<f32>(src.a), 2.0 * src.rgb);
        if (mode == 2u) {
            screen = step(vec3<f32>(dst.a), 2.0 * dst.rgb);
        }
        let multiplied = inv_dst_a * src.rgb + inv_src_a * dst.rgb + 2.0 * dst.rgb * src.rgb;
        let screened = src.rgb + dst.rgb + dst.a * src.rgb + src.a * dst.rgb
            - vec3<f32>(src.a * dst.a) - 2.0 * dst.rgb * src.rgb;
        co = mix(multiplied, screened, screen);
    } else if (mode == 6u) {
        co = src.rgb + dst.rgb - 2.0 * min(src.rgb * dst.a, dst.rgb * src.a);
    } else if (mode == 7u) {
        co = src.rgb + dst.rgb - 2.0 * src.rgb * dst.rgb;
    } else if (mode == 8u) {
        co = src.rgb + dst.rgb - max(src.rgb * dst.a, dst.rgb * src.a);
    } else if (mode == 9u) {
        co = src.rgb + dst.rgb - min(src.rgb * dst.a, dst.rgb * src.a);
    } else {
        var cs = vec3<f32>(0.0);
        if (src.a > 0.0) {
            cs = clamp(src.rgb / src.a, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        var cb = vec3<f32>(0.0);
        if (dst.a > 0.0) {
            cb = clamp(dst.rgb / dst.a, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        co = inv_dst_a * src.rgb + inv_src_a * dst.rgb + src.a * dst.a * blend_straight(cs, cb, mode);
    }
    return vec4<f32>(co, src.a + dst.a * inv_src_a);
}

@fragment
fn fs(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(position.xy);
    let src = textureLoad(t_layer, texel, 0);
    if (composite.mode == 0u) {
        return src;
    }
    let dst = textureLoad(t_backdrop, texel, 0);
    return composite_premul(src, dst, composite.mode);
}
