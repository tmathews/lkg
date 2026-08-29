//! The lenticular shader, and the push block that is its ABI.
//!
//! The SPIR-V lives here rather than beside a renderer because there is one
//! lenticular mapping and it is this crate's. [`lenticular`] is the CPU
//! reference for it, [`INV_VIEW_PHASE`] is a constant the two must agree on,
//! and a second copy of the shader somewhere else is a second thing to keep
//! in step. Shipping compiled bytes costs this crate nothing it was avoiding:
//! the "no GPU dependencies" rule is about not linking Vulkan, and a byte
//! array links nothing.
//!
//! Both stages are committed as SPIR-V, so nothing here needs a shader
//! compiler. Rebuild them with:
//!
//! ```sh
//! glslc lkg-core/shaders/lenticular.vert -o lkg-core/shaders/lenticular.vert.spv
//! glslc lkg-core/shaders/lenticular.frag -o lkg-core/shaders/lenticular.frag.spv
//! ```
//!
//! [`lenticular`]: crate::lenticular
//! [`INV_VIEW_PHASE`]: crate::INV_VIEW_PHASE

use crate::QuiltLayout;

/// Fullscreen triangle, emitting 0..1 uv at `location 0` with y=0 at the top.
/// Draw with three vertices and no vertex buffer.
///
/// A renderer whose own framework supplies a fullscreen vertex stage can use
/// that one instead -- this is the same three-vertex trick everybody writes,
/// and [`LENTICULAR_FRAG_SPV`] only asks for `vec2` uv at `location 0`.
pub const LENTICULAR_VERT_SPV: &[u8] = include_bytes!("../shaders/lenticular.vert.spv");

/// The lenticular pass. Samples the quilt as `sampler2D` at `set 0,
/// binding 0` and reads [`Pc`] as its push block; nothing else is bound.
/// Filtering is never used -- it fetches texels -- so the sampler's modes do
/// not matter.
pub const LENTICULAR_FRAG_SPV: &[u8] = include_bytes!("../shaders/lenticular.frag.spv");

/// Push constants must match lenticular.frag's PC block field-for-field.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Pc {
    pub tilt: f32,
    pub pitch: f32,
    pub subp: f32,
    pub center: f32,
    /// Raw calibration slope; used when the caller selects the raw y-term.
    pub slope: f32,
    /// 1 invView (forward-order phase, not a reflection) | 2 flipX
    /// | 4 flipY | 8 flipSubp | 128 reflect view order (client invert);
    /// 16/32/64 are the A/B flags, see lenticular.frag.
    pub flags: u32,
    pub cols: u32,
    pub rows: u32,
    pub total: u32,
    pub view_w: u32,
    pub view_h: u32,
}

pub fn push_constants(d: &crate::Derived, l: &QuiltLayout) -> Pc {
    let mut flags = 0u32;
    if d.inv_view { flags |= 1 }
    if d.flip_x { flags |= 2 }
    if d.flip_y { flags |= 4 }
    if d.ri == 2 { flags |= 8 }
    Pc {
        tilt: d.tilt as f32,
        pitch: d.pitch as f32,
        subp: d.subp as f32,
        center: d.center as f32,
        slope: d.slope as f32,
        flags,
        cols: l.columns,
        rows: l.rows,
        total: l.total_views(),
        view_w: l.view_width,
        view_h: l.view_height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both stages are committed compiled, so a rebuild that failed halfway
    /// -- or a move that left one behind -- is a wrong-looking panel rather
    /// than a build error. SPIR-V starts with the magic number 0x07230203
    /// and is a whole number of words.
    #[test]
    fn the_committed_spirv_is_spirv() {
        for (name, spv) in [("vert", LENTICULAR_VERT_SPV), ("frag", LENTICULAR_FRAG_SPV)] {
            assert!(spv.len() >= 20 && spv.len() % 4 == 0, "{name} is {} bytes", spv.len());
            let magic = u32::from_le_bytes([spv[0], spv[1], spv[2], spv[3]]);
            assert_eq!(magic, 0x0723_0203, "{name} does not start with the SPIR-V magic");
        }
    }

    /// The phase the shader hard-codes and the one `lenticular` composites
    /// with have to be the same number. They are in two languages and cannot
    /// share a constant, so the shader source is checked for the literal --
    /// which is the whole reason the two now live in one crate.
    #[test]
    fn the_shader_and_the_cpu_reference_share_the_phase() {
        let src = include_str!("../shaders/lenticular.frag");
        let want = format!("{:.8}", crate::INV_VIEW_PHASE);
        assert!(
            src.contains(want.trim_end_matches('0')),
            "lenticular.frag does not carry INV_VIEW_PHASE = {want}",
        );
    }
}
