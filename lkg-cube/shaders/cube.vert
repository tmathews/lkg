#version 450
// One view of the cube. Nothing here knows about the lightfield: the whole
// of the multi-view work is in which mvp the CPU hands over and which tile
// of the quilt the viewport points at, so this is the same vertex shader a
// flat renderer would use.
layout(location = 0) in vec3 in_pos;
layout(location = 1) in vec3 in_normal;
layout(location = 2) in float in_hue;

layout(location = 0) out vec3 v_normal;
layout(location = 1) out float v_hue;

layout(push_constant) uniform PC {
    mat4 mvp;
    vec4 light;   // object-space light direction, w = elapsed seconds
} pc;

void main() {
    gl_Position = pc.mvp * vec4(in_pos, 1.0);
    v_normal = in_normal;
    v_hue = in_hue;
}
