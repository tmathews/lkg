//! The lenticular pass: map each screen subpixel to a view and sample the
//! quilt.
//!
//! Structure follows the canonical Looking Glass quilt shader: for each output
//! pixel, each of the three RGB subpixels lands under a slightly different
//! part of the lens, so each gets its own view index:
//!
//! ```text
//! z(i) = (x + i*subp/pitch + y*tilt) * pitch - center      i = 0,1,2
//! z    = wrap to [0,1),  optionally inverted (invView)
//! view = floor(z * total_views)
//! ```
//!
//! with `tilt`, `pitch`, `subp`, `center` from [`crate::Derived`]. The exact
//! sign conventions are pylightio's; the whole mapping is validated against
//! Bridge's own composited output (milestone M0).

use crate::calibration::Derived;
use crate::quilt::Quilt;

/// Composite `quilt` through the lenticular mapping into an RGBA8 buffer of
/// the panel's native size (`d.screen_w` x `d.screen_h`, row 0 at the top).
pub fn composite_rgba(d: &Derived, quilt: &Quilt, out: &mut [u8]) {
    let w = d.screen_w as usize;
    let h = d.screen_h as usize;
    assert_eq!(out.len(), w * h * 4, "output buffer size");

    let total = quilt.layout.total_views() as f64;
    // subp in Derived is pre-multiplied by pitch (pylightio convention), so
    // the per-subpixel term is added after the pitch multiply.
    for y in 0..h {
        // Normalized coords, v = 0 at the bottom (GL convention).
        let mut v = 1.0 - (y as f64 + 0.5) / h as f64;
        if d.flip_y {
            v = 1.0 - v;
        }
        for x in 0..w {
            let mut u = (x as f64 + 0.5) / w as f64;
            if d.flip_x {
                u = 1.0 - u;
            }

            let mut rgb_views = [0u32; 3];
            for (i, view_slot) in rgb_views.iter_mut().enumerate() {
                let mut z = (u + v * d.tilt) * d.pitch - d.center + i as f64 * d.subp;
                // Wrap into [0, 1).
                z = z.rem_euclid(1.0);
                if d.inv_view {
                    z = 1.0 - z;
                }
                *view_slot = ((z * total) as u32).min(total as u32 - 1);
            }

            let r = quilt.sample(rgb_views[d.ri], u, v);
            let g = quilt.sample(rgb_views[1], u, v);
            let b = quilt.sample(rgb_views[d.bi], u, v);

            let o = (y * w + x) * 4;
            out[o] = r[0];
            out[o + 1] = g[1];
            out[o + 2] = b[2];
            out[o + 3] = 255;
        }
    }
}
