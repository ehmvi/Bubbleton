// Clear glass with a soap film. All lengths are in points, y down.
precision highp float;
in vec2 P;
flat in vec4 shape, motion, tint, strip, cell, reach, part0, part1, part2;
uniform vec2 u_screen;
uniform float u_ppp;
uniform float u_R;
uniform sampler2D u_behind;
out vec4 O;

vec3 behind(vec2 p) {
    p = clamp(p, reach.xy, reach.zw) * u_ppp;
    vec2 at = vec2(p.x, u_screen.y * u_ppp - p.y) + cell.xy;
    return texture(u_behind, at / vec2(textureSize(u_behind, 0))).rgb;
}

// Distance to the skin, negative inside.
float field(vec2 p) {
    vec2 D = (p - shape.xy) / shape.z;
    D *= vec2(1.0 + motion.x * 0.5, 1.0 / (1.0 + motion.x));
    float skin = 1.0;
    if (motion.y + motion.z > 0.0) {
        float a = atan(D.y, D.x), t = motion.w, f = shape.w;
        skin += motion.y * (0.6 * cos(2.0 * a + t * 15.0) + 0.4 * cos(3.0 * a - t * 19.0 + f));
        skin += motion.z * 0.011 * (cos(5.0 * a + t * 8.0 + f) + 0.7 * cos(4.0 * a - t * 11.0));
    }
    return (length(D) / skin - 1.0) * shape.z;
}

vec3 hear(vec3 T, vec4 part, float i) {
    float a = motion.w * 0.45 + i * 2.094;
    float near = smoothstep(1.35, 0.1, length((P - shape.xy) / shape.z - 0.6 * vec2(cos(a), sin(a))));
    return mix(T, part.rgb, clamp(1.7 * sqrt(part.a) * near, 0.0, 0.92));
}

void main() {
    if (tint.a > 0.5) {
        if (distance(P, shape.xy) > shape.z + 1.0) discard;
        O = vec4(behind(P), 1.0);
        return;
    }
    float sd = field(P);
    if (sd > 1.0) discard;
    float R = u_R, t = motion.w, heat = motion.z;
    vec2 e = vec2(0.75, 0.0);
    vec2 N = vec2(field(P + e.xy) - field(P - e.xy), field(P + e.yx) - field(P - e.yx));
    N /= max(length(N), 1e-4);
    float dp = clamp(-sd / (R * 0.5), 0.0, 1.0), k = 1.0 - dp;
    vec3 T = hear(hear(hear(tint.rgb, part0, 0.0), part1, 1.0), part2, 2.0);

    // A flat centre that magnifies a little, a bevel that pulls the surroundings in.
    vec2 Q = P - (P - shape.xy) * 0.15 * smoothstep(0.0, 0.8, dp) * step(sd, 0.0);
    Q += N * R * 0.72 * k * k * k;
    Q += heat * R * 0.02 * k * vec2(sin(P.y / R * 5.0 + t * 9.0), cos(P.x / R * 5.0 - t * 8.0));
    vec2 ds = N * R * 0.055 * k * k;
    vec3 v = vec3(behind(Q - ds).r, behind(Q).g, behind(Q + ds).b);

    // Light enters at the top left and gathers at the bottom right. The value keeps its colour.
    float lit = dot(N, vec2(-0.5523, -0.8336));
    float ink = smoothstep(0.35, 0.75, abs(v.g - strip.g));
    v = mix(v, T, clamp(0.50 + 0.24 * k * k - 0.20 * k * lit, 0.0, 0.85) * (1.0 - 0.85 * dp * ink));

    // Soap film: interference bands that drift in the skin.
    vec2 u = (P - shape.xy) / R;
    float s1 = sin(u.y * 2.6 + t * 0.55 + shape.w), s2 = sin(u.x * 2.3 - t * 0.42 + s1 * 1.5);
    float ph = 0.9 * k * k + 0.30 * u.y + 0.22 * s2 + 0.10 * sin(4.0 * u.y + 3.0 * s2);
    vec3 film = 0.5 + 0.5 * cos(6.2832 * (ph + vec3(0.0, 0.33, 0.67)));
    film = mix(vec3(0.85), film, 0.82);
    float skin = 0.09 + 0.05 * s1 + 0.62 * pow(k, 2.4) * (0.72 + 0.28 * s2);
    float rim = exp(-pow(-sd - 1.1, 2.0));
    float edge = 0.12 + 0.8 * pow(abs(lit), 3.0) * (lit > 0.0 ? 1.0 : 0.7);
    if (strip.a > 0.5) {
        // White light does not show on a light strip: the skin takes light away instead.
        v *= 1.0 - (1.0 - film) * skin;
        v = mix(v, T * 0.55, rim * (0.35 + 0.5 * edge));
    } else {
        v = 1.0 - (1.0 - v) * (1.0 - film * skin);
        v += rim * edge;
    }
    // A window reflected in the skin, and its echo.
    float dd = -sd / R, arc = smoothstep(0.10, 0.15, dd) * smoothstep(0.27, 0.20, dd);
    v += arc * (0.55 * smoothstep(0.86, 0.97, lit) + 0.22 * smoothstep(0.93, 0.99, -lit));
    O = vec4(mix(behind(P), clamp(v, 0.0, 1.0), clamp(0.5 - sd * u_ppp, 0.0, 1.0)), 1.0);
}
