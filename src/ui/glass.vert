in vec2 a_pos;
in vec4 a_shape;  // centre, radius, seed
in vec4 a_motion; // stretch, wobble, heat, phase
in vec4 a_tint;   // colour, 1 when the cell already holds the finished picture
in vec4 a_strip;  // colour of the strip, 1 on a light strip
in vec4 a_cell;   // from pixels of the screen to pixels of the texture, then unused
in vec4 a_reach;  // the part of the screen the cell holds
in vec4 a_part0;  // Main: a colour it hears, and its share
in vec4 a_part1;
in vec4 a_part2;
uniform vec2 u_screen;
out vec2 P;
flat out vec4 shape, motion, tint, strip, cell, reach, part0, part1, part2;
void main() {
    P = a_pos;
    shape = a_shape;
    motion = a_motion;
    tint = a_tint;
    strip = a_strip;
    cell = a_cell;
    reach = a_reach;
    part0 = a_part0;
    part1 = a_part1;
    part2 = a_part2;
    gl_Position = vec4(P.x / u_screen.x * 2.0 - 1.0, 1.0 - P.y / u_screen.y * 2.0, 0.0, 1.0);
}
