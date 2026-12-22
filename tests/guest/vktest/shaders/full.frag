#version 450
// The check: a gradient by pixel position (upper-left origin, as in D3D).
layout(location = 0) out vec4 o;
void main() { o = vec4(gl_FragCoord.x / 256.0, gl_FragCoord.y / 256.0, 0.5, 1.0); }
