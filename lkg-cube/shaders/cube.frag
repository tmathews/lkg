#version 450
// Flat-shaded lambert over a hue that walks the colour wheel.
//
// The light stays put in the world while the cube turns under it, so faces
// brighten and dim as they come round - which is the cue that says "solid
// object" rather than "six coloured quads". Parallax alone does not give you
// that; a lit surface and a flat one are equally three-dimensional to the
// panel, and only one of them looks it.
//
// The colour cycle is on top of that, not instead of it: it is the part that
// says the frame is live, since a cube spinning at a constant rate looks the
// same whether it is being rendered now or was rendered once and looped.
layout(location = 0) in vec3 v_normal;
layout(location = 1) in float v_hue;
layout(location = 0) out vec4 o_color;

layout(push_constant) uniform PC {
    mat4 mvp;
    vec4 light;
} pc;

// Cheap cosine palette. Evenly spaced hues stay evenly spaced through it, so
// the complementary face pairs stay complementary all the way round.
vec3 palette(float h) {
    return 0.5 + 0.5 * cos(6.28318530718 * (h + vec3(0.0, 0.33, 0.67)));
}

void main() {
    // ~16 seconds for a full turn of the wheel: slow enough to read as a
    // drift rather than a flicker, which on a lenticular panel matters more
    // than on a flat one - fast colour change across views reads as noise.
    vec3 base = palette(v_hue + pc.light.w * 0.06);
    vec3 n = normalize(v_normal);
    float lambert = max(dot(n, normalize(pc.light.xyz)), 0.0);
    // Enough ambient that an unlit face keeps its hue, little enough that the
    // cube still has a silhouette against an emissive panel's black.
    o_color = vec4(base * (0.20 + 0.80 * lambert), 1.0);
}
