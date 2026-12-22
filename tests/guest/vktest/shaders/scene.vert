#version 450
// 64x64 spinning quads, one per instance: the same scene as lyon-d3dtest's.
layout(push_constant) uniform C { float t; float aspect; } k;
layout(location = 0) out vec3 col;
const vec2 c[6] = vec2[](vec2(-1, -1), vec2(1, -1), vec2(-1, 1), vec2(-1, 1), vec2(1, -1), vec2(1, 1));
void main() {
    vec2 cell = vec2(gl_InstanceIndex % 64, gl_InstanceIndex / 64);
    float a = k.t * 2.0 + (cell.x + cell.y) * 0.15;
    float s = sin(a), co = cos(a);
    vec2 p = c[gl_VertexIndex] * 0.012;
    p = vec2(p.x * co - p.y * s, p.x * s + p.y * co);
    vec2 at = (cell + 0.5) / 64.0 * 2.0 - 1.0;
    gl_Position = vec4(at.x + p.x / k.aspect, at.y + p.y, 0.0, 1.0);
    col = 0.5 + 0.5 * vec3(sin(a), sin(a + 2.1), sin(a + 4.2));
}
