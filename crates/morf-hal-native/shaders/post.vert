#version 450
// Fullscreen triangle for the bloom and present passes.
void main() {
    vec2 xy = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    gl_Position = vec4(xy * 2.0 - 1.0, 0.0, 1.0);
}
