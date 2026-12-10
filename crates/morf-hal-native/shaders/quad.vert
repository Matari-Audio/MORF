#version 450
// Instanced quad expansion: instance i reads GpuPrimitive i (binding 0) and emits 2 triangles
// (VertexIndex 0..6) padded 1 px for AA unless it is a glyph, a backdrop, a shape, a path tile or columns (those
// carry their own AA margin or cover whole pixels and must not overlap their neighbours). Push constants:
// [viewport_w, viewport_h, backdrop draw (fragment only), unused].
struct Prim { vec4 rect; uvec4 meta; };
layout(std430, set = 0, binding = 0) readonly buffer Prims { Prim prims[]; };
layout(push_constant) uniform Push { vec4 pc; };
layout(location = 0) out vec2 local_px;   // pixel offset from the quad centre
layout(location = 1) flat out uint inst;

void main() {
    uint v = uint(gl_VertexIndex), i = uint(gl_InstanceIndex);
    vec4 rect = prims[i].rect;
    uvec4 meta = prims[i].meta;
    // Corners for vertices 0..6 = (0,0) (1,0) (0,1) (1,0) (1,1) (0,1).
    vec2 e = vec2(float((26u >> v) & 1u), float((52u >> v) & 1u)) * 2.0 - 1.0;
    vec2 hs = rect.zw * 0.5;
    uint k = meta.x & 255u;
    float pad = (k == 2u || k == 3u || (k >= 6u && k <= 8u)) ? 0.0 : 1.0;
    vec2 lp = e * (hs + vec2(pad));
    vec2 px = rect.xy + hs + lp - (pc.z < -0.5 ? vec2(0.0) : pc.zw);
    gl_Position = vec4(px * 2.0 / pc.xy - 1.0, 0.0, 1.0);
    local_px = lp;
    inst = i;
}
