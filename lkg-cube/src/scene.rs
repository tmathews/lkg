//! The cube's pipeline, and the per-view loop that fills the quilt.
//!
//! Deliberately the whole of what this demo owns. The instance, device,
//! swapchain, depth buffer and the lenticular pass all come from
//! [`lkg_display::vk::Renderer`] - the same split the mAId visualizer uses,
//! where the app owns its orb and the window library owns everything under
//! it. A game does the same: everything below is the display's problem, and
//! everything here is the game's.

use ash::vk;
use glam::{Mat4, Vec3, Vec4};
use lkg_core::{view_offsets, QuiltLayout};
use lkg_display::vk::Renderer;

use crate::cube::{self, Vertex};

/// 80 bytes, inside the 128 every Vulkan device guarantees, so the cube
/// needs no descriptor set at all.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Push {
    pub mvp: [f32; 16],
    /// Object-space light direction, `w` = elapsed seconds. Rotating the
    /// light backwards by the model matrix on the CPU is what lets the
    /// shader light the cube without a second matrix in the push block; the
    /// clock rides in the spare lane rather than growing the block.
    pub light: [f32; 4],
}

/// Distance to the zero-parallax plane, defaulted so the cube clears the
/// frustum walls at every angle - see
/// `tests::the_default_framing_keeps_the_cube_on_screen`.
pub const DEFAULT_FOCAL: f32 = 6.0;
/// Vertical field of view, degrees.
pub const DEFAULT_FOV_DEG: f32 = 40.0;

/// Where the cameras go. The only lightfield-aware part of the demo.
#[derive(Clone, Copy)]
pub struct Camera {
    /// Distance to the zero-parallax plane. Geometry here is pin-sharp in
    /// every view; nearer geometry stands in front of the panel, further
    /// geometry sits behind it. The main artistic knob.
    pub focal: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
    /// Panel aspect (`Derived::aspect`), not the tile's - the lenticular
    /// pass stretches each tile to fill the screen whatever shape it is.
    pub aspect: f32,
    /// The panel's full view cone, degrees, straight off the calibration.
    pub view_cone: f64,
}

pub struct Scene {
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    vbuf: vk::Buffer,
    vmem: vk::DeviceMemory,
    count: u32,
}

impl Scene {
    pub unsafe fn new(r: &Renderer) -> Result<Scene, String> {
        let d = r.device();
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .size(std::mem::size_of::<Push>() as u32)];
        let layout = d
            .create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&ranges),
                None,
            )
            .map_err(|e| e.to_string())?;

        let module = |code: &[u8]| -> Result<vk::ShaderModule, String> {
            let words: Vec<u32> = code
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                .map_err(|e| e.to_string())
        };
        let vert = module(include_bytes!("../shaders/cube.vert.spv"))?;
        let frag = module(include_bytes!("../shaders/cube.frag.spv"))?;
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vert)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(frag)
                .name(c"main"),
        ];

        let bindings = [vk::VertexInputBindingDescription::default()
            .binding(0)
            .stride(std::mem::size_of::<Vertex>() as u32)
            .input_rate(vk::VertexInputRate::VERTEX)];
        let attrs = [
            vk::VertexInputAttributeDescription::default()
                .location(0)
                .format(vk::Format::R32G32B32_SFLOAT)
                .offset(0),
            vk::VertexInputAttributeDescription::default()
                .location(1)
                .format(vk::Format::R32G32B32_SFLOAT)
                .offset(12),
            vk::VertexInputAttributeDescription::default()
                .location(2)
                .format(vk::Format::R32_SFLOAT)
                .offset(24),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attrs);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::BACK)
            // Established by rendering a quilt and reading the face colours
            // back, not by reasoning about the spec - the reasoning got it
            // backwards. See `cube::tests::camera_facing_triangles_have_negative_area`.
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let msaa = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        // Reverse-Z: the projection puts the near plane at 1.0, so nearer
        // fragments are the greater ones. Pairs with the 0.0 depth clear
        // begin_quilt_pass does.
        let depth = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(true)
            .depth_write_enable(true)
            .depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL);
        let blend_attach = [vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attach);
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let formats = [Renderer::QUILT_FORMAT];
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&formats)
            .depth_attachment_format(Renderer::DEPTH_FORMAT);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&msaa)
            .depth_stencil_state(&depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        let pipeline = d
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
            .map_err(|(_, e)| e.to_string())?[0];
        d.destroy_shader_module(vert, None);
        d.destroy_shader_module(frag, None);

        let verts = cube::vertices();
        let (vbuf, vmem) =
            r.upload_buffer(bytemuck::cast_slice(&verts), vk::BufferUsageFlags::VERTEX_BUFFER)?;
        Ok(Scene { layout, pipeline, vbuf, vmem, count: verts.len() as u32 })
    }

    /// The matrices for one view of the cone.
    ///
    /// The camera *slides* and the frustum shears; it never turns. Aiming
    /// each camera at the origin instead is the toe-in that
    /// [`lkg_core::camera`] exists to warn about - it survives a screenshot
    /// and falls apart in the hand.
    pub fn push(&self, cam: &Camera, model: Mat4, t: f32, view: u32, total: u32) -> Push {
        let o = view_offsets(view, total, cam.view_cone, cam.focal, cam.fov_y, cam.aspect);
        let eye = Vec3::new(o.shift, 0.0, cam.focal);
        let target = Vec3::new(o.shift, 0.0, 0.0);
        let mut proj =
            glam::camera::rh::proj::vulkan::perspective_infinite_reverse(cam.fov_y, cam.aspect, 0.05);
        // Element [row 0][col 2]; glam's Mat4 is column-major, so the
        // third column's x.
        proj.z_axis.x += o.shear;
        let mvp = proj * glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y) * model;

        let inv = model.inverse();
        let l = inv * Vec4::new(-0.35, 0.75, 0.56, 0.0);
        let light = Vec3::new(l.x, l.y, l.z).normalize();
        Push { mvp: mvp.to_cols_array(), light: [light.x, light.y, light.z, t] }
    }

    /// Draw every view into its tile of the quilt.
    ///
    /// One pass, one viewport change and one draw per view - the tiles do
    /// not overlap, so nothing has to be cleared or synchronised between
    /// them. Tile addressing follows [`lkg_core::quilt`]: view 0 is the
    /// leftmost camera and the bottom-left tile, and image row 0 is the top,
    /// which is where the row flip comes from.
    pub unsafe fn record(
        &self,
        r: &Renderer,
        cmd: vk::CommandBuffer,
        l: &QuiltLayout,
        cam: &Camera,
        model: Mat4,
        t: f32,
    ) {
        let d = r.device();
        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
        d.cmd_bind_vertex_buffers(cmd, 0, &[self.vbuf], &[0]);
        let total = l.total_views();
        for view in 0..total {
            let x = (view % l.columns) * l.view_width;
            let y = (l.rows - 1 - view / l.columns) * l.view_height;
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: x as f32,
                    y: y as f32,
                    width: l.view_width as f32,
                    height: l.view_height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            d.cmd_set_scissor(
                cmd,
                0,
                &[vk::Rect2D {
                    offset: vk::Offset2D { x: x as i32, y: y as i32 },
                    extent: vk::Extent2D { width: l.view_width, height: l.view_height },
                }],
            );
            let push = self.push(cam, model, t, view, total);
            d.cmd_push_constants(
                cmd,
                self.layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                bytemuck::bytes_of(&push),
            );
            d.cmd_draw(cmd, self.count, 1, 0, 0);
        }
    }

    pub unsafe fn destroy(&self, r: &Renderer) {
        let d = r.device();
        d.device_wait_idle().ok();
        d.destroy_buffer(self.vbuf, None);
        d.free_memory(self.vmem, None);
        d.destroy_pipeline(self.pipeline, None);
        d.destroy_pipeline_layout(self.layout, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam() -> Camera {
        Camera {
            focal: DEFAULT_FOCAL,
            fov_y: DEFAULT_FOV_DEG.to_radians(),
            aspect: 1440.0 / 2560.0,
            view_cone: 54.0,
        }
    }

    fn scene() -> Scene {
        Scene {
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            vbuf: vk::Buffer::null(),
            vmem: vk::DeviceMemory::null(),
            count: 0,
        }
    }

    /// The cube has to fit, at every angle it turns through and in every
    /// view of the cone. It did not, once: at the first framing a corner
    /// reached past the frustum wall of a panel far taller than it is wide,
    /// and a cube clipped on both sides and filling the frame reads as a
    /// box being looked into rather than an object being looked at.
    ///
    /// The upper bound is the bug. The lower one is there so the fix cannot
    /// be "shrink it until the problem goes away".
    #[test]
    fn the_default_framing_keeps_the_cube_on_screen() {
        let (scene, cam, total) = (scene(), cam(), 66u32);
        let verts = crate::cube::vertices();
        let mut worst: f32 = 0.0;
        // Enough of the spin to catch a corner leading, and both ends of the
        // cone, where the shear pushes the image furthest sideways.
        for step in 0..24 {
            let t = step as f32 * 0.37;
            let model = Mat4::from_rotation_y(t * 0.62) * Mat4::from_rotation_x(t * 0.27);
            for view in [0, total / 2, total - 1] {
                let mvp = Mat4::from_cols_array(&scene.push(&cam, model, t, view, total).mvp);
                for v in &verts {
                    let c = mvp * Vec4::new(v.pos[0], v.pos[1], v.pos[2], 1.0);
                    let (x, y) = (c.x / c.w, c.y / c.w);
                    assert!(c.w > 0.0, "a corner landed behind the camera");
                    worst = worst.max(x.abs()).max(y.abs());
                }
            }
        }
        assert!(worst < 0.9, "the cube reaches {worst} of the frame - too large");
        assert!(worst > 0.4, "the cube only reaches {worst} of the frame - too small");
    }

    /// The same invariant `lkg_core::camera` proves scalar-wise, checked
    /// once through the real glam matrices - so a glam upgrade that changed
    /// a projection convention would fail here rather than on the panel.
    #[test]
    fn the_focal_plane_holds_still_through_real_matrices() {
        let (scene, cam, total) = (scene(), cam(), 45u32);
        // A point sitting on the zero-parallax plane, off to one side.
        let p = Vec4::new(0.8, -0.3, 0.0, 1.0);
        let ndc = |view: u32| {
            let m = Mat4::from_cols_array(&scene.push(&cam, Mat4::IDENTITY, 0.0, view, total).mvp);
            let c = m * p;
            c.x / c.w
        };
        let reference = ndc(0);
        for view in 1..total {
            assert!(
                (ndc(view) - reference).abs() < 1e-4,
                "view {view} moved the focal plane to {}",
                ndc(view),
            );
        }
    }
}
