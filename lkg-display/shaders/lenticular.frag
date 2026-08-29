#version 450
// The lenticular pass. Geometry is the M0-validated mapping (bottom-origin
// v, canonical pitch/tilt from pylightio's derivation) - its stripe
// diagonal was verified identical to Bridge's real output. On top of that,
// Bridge's view filtering: sample the two adjacent views and mix by the
// fractional view index, which is what makes the hologram glide between
// views instead of stepping.
//
// Bridge's own shader phrases the same geometry in a top-origin convention
// with its own precomputed uniforms. Do NOT transplant lines from it into
// this convention - that mirrors the stripe diagonal and collapses the
// stereo (verified with lkg-m0 stripe: drift -7/+5/+10 here and in
// Bridge's output, +7/-5/-10 when mixed).
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;
layout(set = 0, binding = 0) uniform sampler2D u_quilt;

layout(push_constant) uniform PC {
    float tilt;
    float pitch;         // pre-scaled to normalized screen coords
    float subp;          // one RGB subpixel step, already scaled by pitch
    float center;
    float slope;         // raw calibration slope, for --y-term raw
    uint  flags;         // 1 invView (forward order + phase, NOT a
                         //   reflection - see INV_VIEW_PHASE)
                         // 2 flipX | 4 flipY | 8 flipSubp
                         // 16 raw slope as y term | 32 no view blend
                         // 64 half-view offset
                         // 128 reflect view order (client quilt invert)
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

// Bridge folds invView=1 into its uniforms; measured against its real Go
// output that nets to the FORWARD view order plus this constant phase.
// Reflecting z here instead reverses the physical view progression
// ("sweeps the wrong way / too fast, snaps through other angles").
// Keep in sync with lkg_core::lenticular::INV_VIEW_PHASE.
const float INV_VIEW_PHASE = 0.29296875; // 75/256

void main() {
    float u = v_uv.x;
    float v = 1.0 - v_uv.y;                       // v = 0 at the bottom
    if ((pc.flags & 2u) != 0u) u = 1.0 - u;
    if ((pc.flags & 4u) != 0u) v = 1.0 - v;

    float y_coeff = ((pc.flags & 16u) != 0u) ? pc.slope : pc.tilt;
    float total = float(pc.total);

    vec3 col;
    for (int i = 0; i < 3; i++) {
        float z = (u + v * y_coeff) * pc.pitch - pc.center + float(i) * pc.subp;
        if ((pc.flags & 64u) != 0u) z += 0.5 / total;
        if ((pc.flags & 1u) != 0u) z -= INV_VIEW_PHASE;
        z = fract(z);
        if ((pc.flags & 128u) != 0u) z = 1.0 - z;

        float scaled = z * total;
        float view1 = floor(scaled);
        float blend = scaled - view1;

        int channel = ((pc.flags & 8u) != 0u) ? 2 - i : i;
        float c1 = sample_view(uint(view1), u, v)[channel];
        if ((pc.flags & 32u) != 0u) {
            col[i] = c1;
        } else {
            float c2 = sample_view(uint(view1) + 1u, u, v)[channel];
            col[i] = mix(c1, c2, blend);
        }
    }
    o_color = vec4(col, 1.0);
}
