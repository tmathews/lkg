#version 450
// Fullscreen triangle; v_uv covers 0..1 with y=0 at the TOP (Vulkan
// framebuffer convention). The fragment shader flips to bottom-origin.
layout(location = 0) out vec2 v_uv;
void main() {
    vec2 pos = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    v_uv = pos;
    gl_Position = vec4(pos * 2.0 - 1.0, 0.0, 1.0);
}
