#version 450
// Some arithmetic per pixel.
layout(location = 0) in vec3 col;
layout(location = 0) out vec4 o;
void main() {
    vec3 c = col;
    for (int k = 0; k < 24; k++) c = fract(c * 1.0013 + sin(c.yzx * 3.1 + float(k)) * 0.01);
    o = vec4(c, 1.0);
}
