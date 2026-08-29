#version 450
// Port of Looking Glass Bridge's own lenticular shader, recovered from
// libbridge_inproc.so. Reproduced closely on purpose: the details that do
// not show up in a still capture - the half-view offset and, above all,
// blending between adjacent views - are what make the hologram glide as you
// move rather than step through views and snap at the edge.
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;
layout(set = 0, binding = 0) uniform sampler2D u_quilt;

layout(push_constant) uniform PC {
    float tilt;
    float pitch;         // pre-scaled to normalized screen coords
    float subp;          // one RGB subpixel step, already scaled by pitch
    float center;
    float slope;         // raw calibration slope, for --y-term raw
    uint  flags;         // 1 invView | 2 flipX | 4 flipY | 8 flipSubp
                         // 16 use raw slope for the y term | 32 no view blend
    uint  cols;
    uint  rows;
    uint  total;
    uint  view_w;
    uint  view_h;
} pc;

// Nearest-texel fetch of `view` at (u, v), v = 0 at the bottom of the view.
// The quilt is packed view 0 = bottom-left, filling right then up.
vec3 sample_view(uint view, float u, float v) {
    view = view % pc.total;
    uint tx = view % pc.cols;
    uint ty = view / pc.cols;                     // 0 = bottom row of tiles
    uint px = uint(clamp(u, 0.0, 1.0) * float(pc.view_w - 1u) + 0.5);
    uint py = uint(clamp(v, 0.0, 1.0) * float(pc.view_h - 1u) + 0.5);
    uint x = tx * pc.view_w + px;
    uint y = (pc.rows - 1u - ty) * pc.view_h + (pc.view_h - 1u - py);
    return texelFetch(u_quilt, ivec2(int(x), int(y)), 0).rgb;
}

void main() {
    vec2 size = vec2(textureSize(u_quilt, 0));    // only for the pixel snap below
    float u = v_uv.x;
    float v = v_uv.y;                             // 0 at the TOP, as Bridge uses
    if ((pc.flags & 2u) != 0u) u = 1.0 - u;
    if ((pc.flags & 4u) != 0u) v = 1.0 - v;

    // Bridge's subpixelSize is applied before the pitch multiply; our subp
    // push constant is already pitch-scaled, so divide it back out.
    float subpixel_size = pc.subp / pc.pitch;
    float total = float(pc.total);

    vec3 col;
    for (int i = 0; i < 3; i++) {
        float z = u + subpixel_size * float(i);
        z += v * (((pc.flags & 16u) != 0u) ? pc.slope : pc.tilt);
        z *= pc.pitch;
        z -= pc.center;
        z += 0.5 / total;                         // counteract the view-filter shift
        z = 1.0 - fract(z);                       // Bridge folds invView into this
        if ((pc.flags & 1u) == 0u) z = 1.0 - z;
        z = clamp(z, 0.00001, 0.99999);

        float scaled = z * total;
        float view1 = floor(scaled);
        float blend = scaled - view1;

        int channel = ((pc.flags & 8u) != 0u) ? 2 - i : i;
        float c1 = sample_view(uint(view1), u, 1.0 - v)[channel];
        if ((pc.flags & 32u) != 0u) {
            col[i] = c1;
        } else {
            float c2 = sample_view(uint(view1) + 1u, u, 1.0 - v)[channel];
            col[i] = mix(c1, c2, blend);
        }
    }
    o_color = vec4(col, 1.0);
}
