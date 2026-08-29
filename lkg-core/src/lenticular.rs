//! The lenticular pass: map each screen subpixel to a view and sample the
//! quilt.
//!
//! This is a port of Looking Glass Bridge's own fragment shader, recovered
//! from `libbridge_inproc.so`. Reproducing it exactly matters: an
//! independently derived version can look plausible on a still capture and
//! still be wrong in the hand - the sweep rate and where the view wraps are
//! set by details like the half-view offset and the two-view blend.
//!
//! The vendor shader, in full:
//!
//! ```glsl
//! vec2 view_uv = vec2(VSUV.x, 1.0 - VSUV.y);
//! view_uv.x = (floor(view_uv.x * screenW) + 0.5) / screenW;
//! float viewLerp = view_uv.x + subpixelSize * float(subpixel);
//! viewLerp += view_uv.y * slope;
//! viewLerp *= pitch;
//! viewLerp -= center;
//! viewLerp += 0.5 / tile.z;              // counteract the view-filter shift
//! viewLerp = 1.0 - mod(viewLerp + ceil(abs(viewLerp)), 1.0);
//! viewLerp = clamp(viewLerp, 0.00001, 0.99999);
//! float view1 = floor(viewLerp * tile.z);
//! float view2 = view1 + 1.0;             // wraps at tile.z
//! float viewFilter = viewLerp * tile.z - view1;
//! col[subpixel] = mix(quilt(view1), quilt(view2), viewFilter);
//! ```
//!
//! Note `1.0 - mod(...)` is unconditional there; Bridge folds `invView`
//! into the uniforms it uploads rather than branching in the shader.
//! Measured against Bridge's real Go output (`testdata/bridge-reference-4x4.png`),
//! that fold nets out to **no reflection at all**: reflecting z for
//! invView=1 reverses the physical view progression (every center offset of
//! the reflected family stays at the ~21-MAE zero-overlap plateau), while
//! the forward order plus [`INV_VIEW_PHASE`] drops to MAE ~9.9 with a
//! monotone tone map - the residual is the capture's tone curve, not
//! geometry. In the hand the reflected order is "sweeps the wrong way, too
//! fast, snaps through other angles".

use crate::calibration::Derived;
use crate::quilt::Quilt;

/// The constant view-phase Bridge's invView=1 uniform fold leaves behind,
/// in fractions of a lenticular cycle.
///
/// Applied as `z -= INV_VIEW_PHASE` (equivalently `center + 75/256`).
/// Fitted by sweeping center offsets of the forward (non-reflected) mapping
/// against `testdata/bridge-reference-4x4.png`: minimum at 75/256 (MAE 9.90; broad
/// minimum over 74..77/256; one view of a 4x4 quilt is 16/256). A constant
/// phase only sets where the view sequence wraps inside the cone - get it
/// wrong and the wrap snap sits off-axis instead of at the cone edge - and
/// per-unit `center` calibration absorbs small errors. Measured on the Go,
/// the only panel that sets `inv_view` today.
pub const INV_VIEW_PHASE: f64 = 75.0 / 256.0;

/// Which value Bridge puts in the shader's `slope` uniform.
///
/// The uniform is *named* `slope`, but the canonical HoloPlay formulation
/// puts `tilt = screenH / (screenW * slope)` in that position. The two give
/// visibly different results, and the binary does not say which it uploads,
/// so this is resolved by comparing against Bridge's own output rather than
/// by reading the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YTerm {
    /// `tilt`, i.e. `screenH / (screenW * slope)`.
    Tilt,
    /// The raw calibration `slope`.
    RawSlope,
}

/// Options for matching Bridge's output exactly.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub y_term: YTerm,
    /// Blend the two adjacent views (Bridge does; nearest-view sampling
    /// makes stills look similar but motion look stepped).
    pub view_blend: bool,
    /// Bridge's `viewLerp += 0.5 / total_views`.
    pub half_view_offset: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options { y_term: YTerm::Tilt, view_blend: true, half_view_offset: false }
    }
}

/// Composite `quilt` through the lenticular mapping into an RGBA8 buffer of
/// the panel's native size (`d.screen_w` x `d.screen_h`, row 0 at the top).
pub fn composite_rgba(d: &Derived, quilt: &Quilt, out: &mut [u8]) {
    composite_rgba_with(d, quilt, &Options::default(), out)
}

pub fn composite_rgba_with(d: &Derived, quilt: &Quilt, opt: &Options, out: &mut [u8]) {
    let w = d.screen_w as usize;
    let h = d.screen_h as usize;
    assert_eq!(out.len(), w * h * 4, "output buffer size");

    let total = quilt.layout.total_views() as f64;
    let y_coeff = match opt.y_term {
        YTerm::Tilt => d.tilt,
        YTerm::RawSlope => d.slope,
    };

    for y in 0..h {
        // v = 0 at the bottom - the M0-validated convention. Bridge's own
        // shader phrases the same geometry top-origin with its own
        // precomputed uniforms; transplanting its lines into this
        // convention mirrors the stripe diagonal (lkg-verify stripe catches
        // that; a still-image MAE does not).
        let mut v = 1.0 - (y as f64 + 0.5) / h as f64;
        if d.flip_y {
            v = 1.0 - v;
        }
        for x in 0..w {
            let mut u = (x as f64 + 0.5) / w as f64;
            if d.flip_x {
                u = 1.0 - u;
            }

            let mut rgb = [0u8; 3];
            for (i, out_c) in rgb.iter_mut().enumerate() {
                let mut z = (u + v * y_coeff) * d.pitch - d.center + i as f64 * d.subp;
                if opt.half_view_offset {
                    z += 0.5 / total;
                }
                if d.inv_view {
                    // NOT a reflection - see INV_VIEW_PHASE. Subtracted:
                    // the fit shifted `center`, which enters z negatively.
                    z -= INV_VIEW_PHASE;
                }
                z = z.rem_euclid(1.0);

                let scaled = z * total;
                let view1 = scaled.floor();
                let blend = scaled - view1;
                let v1 = (view1 as u32) % total as u32;
                let channel = if d.ri == 2 { 2 - i } else { i };
                let c1 = quilt.sample(v1, u, v)[channel] as f64;
                *out_c = if opt.view_blend {
                    let v2 = (v1 + 1) % total as u32;
                    let c2 = quilt.sample(v2, u, v)[channel] as f64;
                    (c1 + (c2 - c1) * blend).round().clamp(0.0, 255.0) as u8
                } else {
                    c1 as u8
                };
            }

            let o = (y * w + x) * 4;
            out[o] = rgb[0];
            out[o + 1] = rgb[1];
            out[o + 2] = rgb[2];
            out[o + 3] = 255;
        }
    }
}
