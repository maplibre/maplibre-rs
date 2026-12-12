//! Premultiplied mipmap pyramid and Jacobian-filtered sampling for `image` sources.

use image::RgbaImage;

struct PremulLevel {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 4]>,
}

/// Premultiplied sRGB RGBA mipmap pyramid built once per decoded `image` source.
pub(super) struct ImagePyramid {
    levels: Vec<PremulLevel>,
}

impl ImagePyramid {
    /// Builds a full premultiplied mipmap chain down to `1×1` from `image`.
    pub(super) fn from_image(image: &RgbaImage) -> Self {
        let (width, height) = image.dimensions();
        let w = width.max(1);
        let h = height.max(1);
        let mut pixels = Vec::with_capacity((w as usize).saturating_mul(h as usize));
        for pixel in image.pixels() {
            pixels.push(premultiply_pixel(pixel.0));
        }
        if pixels.is_empty() {
            pixels.push([0, 0, 0, 0]);
        }
        let mut levels = vec![PremulLevel {
            width: w,
            height: h,
            pixels,
        }];
        while let Some(prev) = levels.last() {
            if prev.width <= 1 && prev.height <= 1 {
                break;
            }
            levels.push(downsample_area(prev));
        }
        Self { levels }
    }

    /// Total heap byte footprint of all mip levels for asset-cache accounting.
    pub(super) fn byte_size(&self) -> usize {
        self.levels
            .iter()
            .map(|level| {
                level
                    .pixels
                    .len()
                    .saturating_mul(std::mem::size_of::<[u8; 4]>())
            })
            .sum()
    }

    /// Samples the image with Jacobian-aware trilinear filtering (and 4-tap supersampling on minification).
    pub(super) fn sample_filtered(
        &self,
        u: f64,
        v: f64,
        du_dx: f64,
        dv_dx: f64,
        du_dy: f64,
        dv_dy: f64,
    ) -> [f32; 4] {
        let Some(base) = self.levels.first() else {
            return [0.0; 4];
        };
        let w0 = f64::from(base.width);
        let h0 = f64::from(base.height);
        let jx = (du_dx * w0).hypot(dv_dx * h0);
        let jy = (du_dy * w0).hypot(dv_dy * h0);
        let rho = jx.max(jy);
        if !rho.is_finite() || rho <= 1.0 {
            return self.sample_level(0, u, v);
        }
        let lod = (rho.log2() - 1.0).max(0.0);
        const OFFSETS: [(f64, f64); 4] =
            [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)];
        let mut acc = [0.0_f32; 4];
        for (ox, oy) in OFFSETS {
            let su = (u + ox * du_dx + oy * du_dy).clamp(0.0, 1.0);
            let sv = (v + ox * dv_dx + oy * dv_dy).clamp(0.0, 1.0);
            let tap = self.sample_trilinear(su, sv, lod);
            for (dst, src) in acc.iter_mut().zip(tap) {
                *dst += src * 0.25;
            }
        }
        acc
    }

    fn sample_trilinear(&self, u: f64, v: f64, lod: f64) -> [f32; 4] {
        let max_level = self.levels.len().saturating_sub(1);
        let clamped = lod.clamp(0.0, max_level as f64);
        let lo = clamped.floor() as usize;
        let hi = (lo.saturating_add(1)).min(max_level);
        if lo == hi {
            return self.sample_level(lo, u, v);
        }
        let frac = (clamped - lo as f64) as f32;
        let c0 = self.sample_level(lo, u, v);
        let c1 = self.sample_level(hi, u, v);
        [
            c0[0] + (c1[0] - c0[0]) * frac,
            c0[1] + (c1[1] - c0[1]) * frac,
            c0[2] + (c1[2] - c0[2]) * frac,
            c0[3] + (c1[3] - c0[3]) * frac,
        ]
    }

    fn sample_level(&self, level_idx: usize, u: f64, v: f64) -> [f32; 4] {
        let clamped_idx = level_idx.min(self.levels.len().saturating_sub(1));
        let Some(level) = self.levels.get(clamped_idx) else {
            return [0.0; 4];
        };
        let (width, height) = (level.width, level.height);
        let x = (u * f64::from(width) - 0.5).clamp(0.0, f64::from(width - 1));
        let y = (v * f64::from(height) - 0.5).clamp(0.0, f64::from(height - 1));
        let (x0, y0) = (x.floor() as u32, y.floor() as u32);
        let (x1, y1) = (
            (x0.saturating_add(1)).min(width - 1),
            (y0.saturating_add(1)).min(height - 1),
        );
        let (fx, fy) = ((x - f64::from(x0)) as f32, (y - f64::from(y0)) as f32);
        let mut premultiplied = [0.0_f32; 4];
        for ((px, py), weight) in [
            ((x0, y0), (1.0 - fx) * (1.0 - fy)),
            ((x1, y0), fx * (1.0 - fy)),
            ((x0, y1), (1.0 - fx) * fy),
            ((x1, y1), fx * fy),
        ] {
            let idx = (py as usize)
                .saturating_mul(width as usize)
                .saturating_add(px as usize);
            let texel = level.pixels.get(idx).copied().unwrap_or([0, 0, 0, 0]);
            for (out, channel) in premultiplied.iter_mut().zip(texel) {
                *out += (f32::from(channel) / 255.0) * weight;
            }
        }
        premultiplied
    }
}

fn premultiply_pixel([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 255 {
        return [r, g, b, a];
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    let alpha = f32::from(a) / 255.0;
    [
        (f32::from(r) * alpha).round().clamp(0.0, 255.0) as u8,
        (f32::from(g) * alpha).round().clamp(0.0, 255.0) as u8,
        (f32::from(b) * alpha).round().clamp(0.0, 255.0) as u8,
        a,
    ]
}

fn downsample_area(src: &PremulLevel) -> PremulLevel {
    let dst_w = (src.width / 2).max(1);
    let dst_h = (src.height / 2).max(1);
    let sx_scale = f64::from(src.width) / f64::from(dst_w);
    let sy_scale = f64::from(src.height) / f64::from(dst_h);
    let mut pixels = Vec::with_capacity((dst_w as usize).saturating_mul(dst_h as usize));

    for dy in 0..dst_h {
        let y0 = f64::from(dy) * sy_scale;
        let y1 = f64::from(dy.saturating_add(1)) * sy_scale;
        let sy_start = (y0.floor() as u32).min(src.height - 1);
        let sy_end = ((y1.ceil() as u32).saturating_sub(1)).min(src.height - 1);
        for dx in 0..dst_w {
            let x0 = f64::from(dx) * sx_scale;
            let x1 = f64::from(dx.saturating_add(1)) * sx_scale;
            let sx_start = (x0.floor() as u32).min(src.width - 1);
            let sx_end = ((x1.ceil() as u32).saturating_sub(1)).min(src.width - 1);
            pixels.push(average_box(
                src,
                (sx_start, sx_end, x0, x1),
                (sy_start, sy_end, y0, y1),
            ));
        }
    }

    PremulLevel {
        width: dst_w,
        height: dst_h,
        pixels,
    }
}

fn average_box(
    src: &PremulLevel,
    (sx_start, sx_end, x0, x1): (u32, u32, f64, f64),
    (sy_start, sy_end, y0, y1): (u32, u32, f64, f64),
) -> [u8; 4] {
    let mut acc = [0.0_f64; 4];
    let mut total_w = 0.0_f64;
    for sy in sy_start..=sy_end {
        let wy = (f64::from(sy.saturating_add(1)).min(y1) - f64::from(sy).max(y0)).max(0.0);
        let row_base = (sy as usize).saturating_mul(src.width as usize);
        for sx in sx_start..=sx_end {
            let wx = (f64::from(sx.saturating_add(1)).min(x1) - f64::from(sx).max(x0)).max(0.0);
            let w = wx * wy;
            if w <= 0.0 {
                continue;
            }
            let idx = row_base.saturating_add(sx as usize);
            let texel = src.pixels.get(idx).copied().unwrap_or([0, 0, 0, 0]);
            for (dst, ch) in acc.iter_mut().zip(texel) {
                *dst += f64::from(ch) * w;
            }
            total_w += w;
        }
    }
    if total_w <= 0.0 {
        return [0, 0, 0, 0];
    }
    acc.map(|ch| (ch / total_w).round().clamp(0.0, 255.0) as u8)
}
