#version 450
/* The lower left half of the picture. */
void main() {
    vec2 at[3] = vec2[](vec2(-1, -1), vec2(1, 1), vec2(-1, 1));
    gl_Position = vec4(at[gl_VertexIndex], 0, 1);
}
