#version 450
// The lenticular pass: GPU port of lkg-core's composite_rgba, kept
// operation-for-operation identical so the two can be diffed pixel-wise.
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;
layout(set = 0, binding = 0) uniform sampler2D u_quilt;

layout(push_constant) uniform PC {
    float tilt;
    float pitch;   // pre-scaled to normalized screen coords (pylightio convention)
    float subp;    // one RGB subpixel's step, already scaled by pitch
    float center;
    uint  flags;   // 1 invView | 2 flipX | 4 flipY | 8 flipSubp
    uint  cols;
    uint  rows;
    uint  total;
    uint  view_w;
    uint  view_h;
} pc;

vec4 sample_view(uint view, float u, float v) {
    view = min(view, pc.total - 1u);
    uint tx = view % pc.cols;
    uint ty = view / pc.cols; // 0 = bottom row of tiles
    uint px = uint(round(clamp(u, 0.0, 1.0) * float(pc.view_w - 1u)));
    uint py = uint(round(clamp(v, 0.0, 1.0) * float(pc.view_h - 1u)));
    // Tile row and in-view v both flip to image coordinates (row 0 = top).
    uint x = tx * pc.view_w + px;
    uint y = (pc.rows - 1u - ty) * pc.view_h + (pc.view_h - 1u - py);
    return texelFetch(u_quilt, ivec2(int(x), int(y)), 0);
}

void main() {
    float u = v_uv.x;
    float v = 1.0 - v_uv.y; // v = 0 at the bottom (GL convention)
    if ((pc.flags & 2u) != 0u) u = 1.0 - u;
    if ((pc.flags & 4u) != 0u) v = 1.0 - v;

    uint idx[3];
    for (int i = 0; i < 3; i++) {
        float z = (u + v * pc.tilt) * pc.pitch - pc.center + float(i) * pc.subp;
        z = fract(z); // == rem_euclid(1.0) for negative z too
        if ((pc.flags & 1u) != 0u) z = 1.0 - z;
        idx[i] = min(uint(z * float(pc.total)), pc.total - 1u);
    }
    uint ri = ((pc.flags & 8u) != 0u) ? 2u : 0u;
    uint bi = 2u - ri;
    o_color = vec4(sample_view(idx[ri], u, v).r,
                   sample_view(idx[1], u, v).g,
                   sample_view(idx[bi], u, v).b,
                   1.0);
}
