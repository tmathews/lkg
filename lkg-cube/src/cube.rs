//! The cube itself: 36 vertices, built once, never touched again.
//!
//! Six faces, each its own hue. That is not decoration - which faces are
//! visible is most of what changes between adjacent views, so colouring them
//! is what makes the parallax something you can see rather than something
//! you have to take on faith. Opposite faces are complementary, so a face
//! and the one behind it can never be confused.
//!
//! The hue is a scalar, not a colour: the fragment shader turns it into RGB
//! against a clock, so the whole cube cycles through the spectrum while the
//! faces stay as distinct from each other as they started.

/// One vertex. Position and normal are object-space; the normal is per-face,
/// so the cube is flat-shaded and its edges stay hard.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// Position on the colour wheel, 0..1. Resolved to RGB in the shader.
    pub hue: f32,
}

/// Half the cube's edge length, in world units.
///
/// Sized against the default framing rather than picked: at `--focal 6` and
/// `--fov 40` the panel's half-width is 1.23 world units, and a cube spun to
/// present a corner has a silhouette radius of `HALF * sqrt(3)` = 0.78. That
/// fills about 63% of the width and 36% of the height - room to turn without
/// ever touching the frustum wall, on a panel that is much taller than it is
/// wide.
pub const HALF: f32 = 0.45;

/// One face of the cube.
///
/// `u x v == normal` for every one of them, which is what makes the corner
/// order in [`vertices`] counter-clockwise seen from outside. Get a single
/// row's handedness wrong and that face alone is culled - a cube with a hole
/// in it, which looks like a depth bug and is not.
struct Face {
    normal: [f32; 3],
    u: [f32; 3],
    v: [f32; 3],
    hue: f32,
}

const fn face(normal: [f32; 3], u: [f32; 3], v: [f32; 3], hue: f32) -> Face {
    Face { normal, u, v, hue }
}

/// Three hues a third of the wheel apart, each paired with its complement on
/// the opposite face.
const FACES: [Face; 6] = [
    face([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 0.0),
    face([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], 0.5),
    face([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 1.0 / 6.0),
    face([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 4.0 / 6.0),
    face([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2.0 / 6.0),
    face([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], 5.0 / 6.0),
];

/// The cube as a triangle list: 6 faces x 2 triangles x 3 vertices.
///
/// Wound counter-clockwise seen from outside, which is the usual authoring
/// convention - and which arrives at the rasterizer *clockwise*, because a
/// Vulkan projection negates Y. See [`crate::scene`] for the front-face
/// setting that follows from it, and the test below that pins it down.
pub fn vertices() -> Vec<Vertex> {
    let mut out = Vec::with_capacity(36);
    for f in FACES {
        let corner = |su: f32, sv: f32| {
            let axis = |i: usize| (f.normal[i] + su * f.u[i] + sv * f.v[i]) * HALF;
            Vertex {
                pos: [axis(0), axis(1), axis(2)],
                normal: f.normal,
                hue: f.hue,
            }
        };
        let quad = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)];
        for &i in &[0usize, 1, 2, 0, 2, 3] {
            out.push(quad[i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Vec3, Vec4};

    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }

    /// Every face's (u, v, normal) must be right-handed, or that face is
    /// wound inside out and gets culled on its own.
    #[test]
    fn face_axes_are_right_handed() {
        for f in FACES {
            let n = cross(f.u, f.v);
            for (got, want) in n.iter().zip(f.normal.iter()) {
                assert!((got - want).abs() < 1e-6, "{:?} has u x v = {n:?}", f.normal);
            }
        }
    }

    #[test]
    fn every_corner_is_a_corner() {
        for v in vertices() {
            for c in v.pos {
                assert!((c.abs() - HALF).abs() < 1e-6, "{:?} is not a cube corner", v.pos);
            }
        }
    }

    /// Pins the sign the pipeline's front-face setting depends on.
    ///
    /// Camera-facing triangles come out of a Vulkan projection with a
    /// *negative* shoelace determinant in NDC, and the setting that keeps
    /// them is `VK_FRONT_FACE_COUNTER_CLOCKWISE`.
    ///
    /// That pairing was settled by rendering a quilt and reading the face
    /// colours back, after an earlier version of this test measured the same
    /// negative sign and then paired it with `CLOCKWISE` on a spec argument
    /// that was simply wrong. The cube rendered inside out: every visible
    /// face was the complement of the one that should have been there, which
    /// on a 2D dump looks like a perfectly ordinary cube and on the panel
    /// looks like a box you are inside. Reasoning about framebuffer
    /// handedness is how that mistake gets made; `--dump` is how it gets
    /// caught.
    #[test]
    fn camera_facing_triangles_have_negative_area() {
        let eye = Vec3::new(0.0, 0.0, 4.0);
        let proj = glam::camera::rh::proj::vulkan::perspective_infinite_reverse(
            0.7,
            1440.0 / 2560.0,
            0.05,
        );
        let vp = proj * glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let verts = vertices();
        let ndc = |v: &Vertex| {
            let c: Vec4 = vp * Vec4::new(v.pos[0], v.pos[1], v.pos[2], 1.0);
            (c.x / c.w, c.y / c.w)
        };

        let mut facing = 0;
        for tri in verts.chunks(3) {
            let n = Vec3::from_array(tri[0].normal);
            // Only the faces actually turned towards the camera are asserted
            // on; the far ones are the back faces culling is there to drop.
            if n.dot(eye.normalize()) < 0.5 {
                continue;
            }
            facing += 1;
            let (a, b, c) = (ndc(&tri[0]), ndc(&tri[1]), ndc(&tri[2]));
            let area = (b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1);
            assert!(area < 0.0, "camera-facing triangle has area {area}; the pipeline's\n                 FRONT_FACE_COUNTER_CLOCKWISE assumes this is negative");
        }
        assert_eq!(facing, 2, "exactly one face should be square-on to the camera");
    }
}
