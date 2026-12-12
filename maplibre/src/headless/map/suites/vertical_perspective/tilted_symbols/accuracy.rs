//! Where the tilted symbols land: as placement records them, and as the frame draws them.

use super::SYMS;
use crate::{
    coords::LatLon,
    headless::map::{readback::read_blocking, HeadlessMap},
    render::projection::globe_camera_for_view,
};

fn find_color_centroid(
    pixels: &[u8],
    width: u32,
    height: u32,
    target: [u8; 3],
) -> Option<(f64, f64, usize)> {
    let mut sx = 0.0_f64;
    let mut sy = 0.0_f64;
    let mut count = 0_usize;
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let (r, g, b) = (pixels[idx], pixels[idx + 1], pixels[idx + 2]);
            if r.abs_diff(target[0]) < 35
                && g.abs_diff(target[1]) < 35
                && b.abs_diff(target[2]) < 35
            {
                sx += f64::from(x) + 0.5;
                sy += f64::from(y) + 0.5;
                count = count.wrapping_add(1);
            }
        }
    }
    (count > 0).then(|| (sx / count as f64, sy / count as f64, count))
}

pub(super) fn assert_placed_symbols_accurate(
    label: &str,
    map: &HeadlessMap,
    expected_count: usize,
) {
    let cam = globe_camera_for_view(map.view_state()).expect("globe camera");
    let placed = map
        .context()
        .world
        .resources
        .get::<crate::sdf::query::PlacedSymbols>()
        .expect("PlacedSymbols");
    assert_eq!(
        placed.0.len(),
        expected_count,
        "{label}: expected {expected_count} placed symbols, got {}",
        placed.0.len()
    );
    for ps in &placed.0 {
        assert!(
            u8::from(ps.coords.z) >= 9,
            "{label}: symbol placed from coarse tile {:?} instead of fine tile",
            ps.coords
        );
        let rect = ps.rectangles.get(1).and_then(|r| *r);
        assert!(rect.is_some(), "{label}: missing icon rect in {ps:?}");
        let rect = rect.unwrap_or_default();
        let cx = 0.5 * (rect[0] + rect[2]);
        let cy = 0.5 * (rect[1] + rect[3]);
        let best_err = SYMS
            .iter()
            .map(|s| {
                let expected =
                    cam.location_to_screen(LatLon::new(s.lat, s.lon), f64::from(ps.ground));
                (cx - expected.x).hypot(cy - expected.y)
            })
            .fold(f64::INFINITY, f64::min);
        assert!(
            best_err <= 1.0,
            "{label}: placed rect center ({cx:.1},{cy:.1}) shifted by {best_err:.2} px from {ps:?}"
        );
    }
}

pub(super) fn assert_symbols_accurate(
    label: &str,
    map: &HeadlessMap,
    width: u32,
    height: u32,
    dpr: f64,
    required_idents: &[&str],
) {
    let tex = map.head_texture().expect("head texture");
    let pixels = read_blocking(map, tex, wgpu::TextureAspect::All).expect("read_blocking");
    let cam = globe_camera_for_view(map.view_state()).expect("globe camera");

    for s in SYMS
        .iter()
        .filter(|sym| required_idents.contains(&sym.ident))
    {
        let loc = LatLon::new(s.lat, s.lon);
        let elev = map
            .context()
            .drawn_ground_cached(loc)
            .expect("ground query")
            .unwrap_or(0.0);
        let expected = cam.location_to_screen(loc, elev);
        let centroid = find_color_centroid(&pixels, width, height, s.color);
        assert!(
            centroid.is_some(),
            "{label}: missing rendered icon for {}",
            s.ident
        );
        let (rx, ry, count) = centroid.unwrap_or_default();
        let (lx, ly) = (rx / dpr, ry / dpr);
        let err = (lx - expected.x).hypot(ly - expected.y);
        assert!(
            err <= 2.0,
            "{label}: {} shifted by {err:.2} px (expected=({:.1},{:.1}), rendered=({lx:.1},{ly:.1}), cnt={count})",
            s.ident,
            expected.x,
            expected.y,
        );
    }
}
