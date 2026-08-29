//! Multi-view camera placement: where to put the N cameras whose renders
//! fill a quilt.
//!
//! Every other module here *consumes* a quilt somebody else produced. This
//! is the one piece a producer needs, and it is why `viewCone` exists in
//! the calibration at all - it is the only field [`Calibration::derive`]
//! does not carry through, because the lenticular pass has no use for it.
//!
//! [`Calibration::derive`]: crate::Calibration::derive
//!
//! The views are **sheared frusta, not rotated cameras**. Toeing the
//! cameras in at the focal point looks very nearly right in a still and
//! gives every view its own vertical keystone; on the panel that reads as
//! the image swimming as the head moves, which is easy to misdiagnose as a
//! calibration error. Sliding the camera sideways and shearing the
//! projection back leaves every view's image plane parallel, and that is
//! what makes the focal plane sit still.
//!
//! Applied to a right-handed, Y-up view space and a Vulkan projection
//! (`glam::camera::rh::proj::vulkan`):
//!
//! ```ignore
//! let o = view_offsets(view, total, cal.view_cone, focal, fov_y, aspect);
//! let eye = base_eye + right * o.shift;
//! let mut proj = perspective_reverse(fov_y, aspect, near);
//! proj.z_axis.x += o.shear;          // element [row 0][col 2]
//! let mvp = proj * look_at(eye, base_target + right * o.shift, up) * model;
//! ```
//!
//! Note the target slides with the eye: the camera translates, it does not
//! turn. Pointing every camera at a fixed target is exactly the toe-in
//! this module exists to avoid.

/// Where one view's camera goes, relative to the centre of the cone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewOffsets {
    /// How far to slide the camera along its own right vector, in world
    /// units. Negative for the left half of the cone, so view 0 - the
    /// leftmost camera, and the bottom-left tile of the quilt - is the
    /// most negative.
    pub shift: f32,
    /// What to add to the projection's `[0][2]` element (`m02`; in glam's
    /// column-major `Mat4` that is `z_axis.x`) to shear the frustum back
    /// onto the focal plane.
    pub shear: f32,
}

/// Offsets for `view` of `total`, spread across the panel's view cone.
///
/// `view_cone_deg` is the **full** cone from the calibration (54.0 on the
/// Go), so the outermost cameras sit at +/- half of it. `focal` is the
/// distance to the zero-parallax plane: geometry there is pin-sharp in
/// every view, nearer geometry appears in front of the panel and further
/// geometry behind it. `fov_y` is the vertical field of view in radians
/// and `aspect` is width/height - use [`Derived::aspect`], the panel's own
/// ratio, since the lenticular pass stretches each quilt tile to fill the
/// screen regardless of the tile's shape.
///
/// [`Derived::aspect`]: crate::Derived
pub fn view_offsets(
    view: u32,
    total: u32,
    view_cone_deg: f64,
    focal: f32,
    fov_y: f32,
    aspect: f32,
) -> ViewOffsets {
    // -0.5 at view 0, +0.5 at the last view. A single view sits dead
    // centre rather than dividing by zero.
    let t = if total <= 1 {
        0.0
    } else {
        view as f64 / (total - 1) as f64 - 0.5
    };
    let shift = focal as f64 * (t * view_cone_deg.to_radians()).tan();
    // Half-height of the focal plane, the same quantity the projection's
    // m11 is built from.
    let size = focal as f64 * (fov_y as f64 * 0.5).tan();
    ViewOffsets {
        shift: shift as f32,
        shear: -(shift / (size * aspect as f64)) as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONE: f64 = 54.0; // the Go
    const FOCAL: f32 = 4.0;
    const FOV: f32 = 0.7; // radians, ~40 degrees
    const ASPECT: f32 = 1440.0 / 2560.0; // the Go is portrait

    /// Project a point's x into NDC through one view's camera, by hand.
    ///
    /// A right-handed view space with -Z forward, and the same projection
    /// terms the doc comment describes: `x_clip = m00*x + m02*z`, `w = -z`.
    /// Deliberately not glam - this is the definition the offsets are
    /// derived from, and checking them against a matrix library would only
    /// prove the two agree about matrix multiplication.
    fn ndc_x(x: f32, z: f32, o: &ViewOffsets) -> f32 {
        let size = FOCAL * (FOV * 0.5).tan();
        let m00 = FOCAL / (size * ASPECT);
        let m02 = o.shear;
        // The camera slid by `shift`, so the point's view-space x drops by
        // the same amount.
        (m00 * (x - o.shift) + m02 * z) / -z
    }

    fn offsets(view: u32, total: u32) -> ViewOffsets {
        view_offsets(view, total, CONE, FOCAL, FOV, ASPECT)
    }

    /// The whole point of the shear: a point on the focal plane lands in
    /// the same place in every view. Get the sign wrong and this is the
    /// test that catches it - on the panel the same error reads as "the
    /// hologram is doubled" or "it only converges at one edge of the
    /// cone", which is a much longer walk back to the cause.
    #[test]
    fn the_focal_plane_holds_still() {
        let total = 45;
        for &x in &[-1.5f32, -0.4, 0.0, 0.9, 2.0] {
            let reference = ndc_x(x, -FOCAL, &offsets(0, total));
            for view in 1..total {
                let got = ndc_x(x, -FOCAL, &offsets(view, total));
                assert!(
                    (got - reference).abs() < 1e-5,
                    "view {view} moved x={x} from {reference} to {got}",
                );
            }
        }
    }

    /// Parallax runs the right way. Fixating on the focal plane and moving
    /// right, things nearer than it swing left and things beyond it swing
    /// right; reverse that and the scene turns inside out - depth reads as
    /// a hollow, and the cube looks like a room.
    #[test]
    fn parallax_has_the_right_sign() {
        let total = 45;
        let (left, right) = (offsets(0, total), offsets(total - 1, total));
        assert!(left.shift < 0.0, "view 0 must be the leftmost camera");
        assert!(right.shift > 0.0);

        let near = (ndc_x(0.0, -FOCAL * 0.5, &left), ndc_x(0.0, -FOCAL * 0.5, &right));
        assert!(near.0 > near.1, "near geometry must swing against the camera");

        let far = (ndc_x(0.0, -FOCAL * 8.0, &left), ndc_x(0.0, -FOCAL * 8.0, &right));
        assert!(far.0 < far.1, "far geometry must swing with the camera");
    }

    /// The cone is the full angle, not the half angle: the outermost pair
    /// is `view_cone` apart, not twice that. Halve it by mistake and the
    /// hologram has half the depth it should and never reaches the edges
    /// of the viewing zone.
    #[test]
    fn the_cone_is_the_full_angle() {
        let o = offsets(44, 45);
        let half = (CONE * 0.5).to_radians().tan() as f32 * FOCAL;
        assert!((o.shift - half).abs() < 1e-4, "{} vs {half}", o.shift);
    }

    #[test]
    fn a_single_view_sits_centred() {
        let o = offsets(0, 1);
        assert_eq!(o.shift, 0.0);
        assert_eq!(o.shear, 0.0);
    }

    /// The centre view of an odd count is the unsheared one, which is what
    /// makes "what the flat preview shows" and "what the panel shows at
    /// dead centre" the same image.
    #[test]
    fn the_middle_view_is_unsheared() {
        let o = offsets(22, 45);
        assert!(o.shift.abs() < 1e-6);
        assert!(o.shear.abs() < 1e-6);
    }
}
