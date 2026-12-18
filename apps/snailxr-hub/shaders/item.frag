#version 300 es
// What a plate is made of. The control liquid is the flat cousin of the big drops: body lit from
// above, light gathered below, a nacre rim and a window's glare. Output is premultiplied sRGB.
precision highp float;
in vec2 vAt;
in vec2 vPixel;
in vec2 vUv;
flat in vec2 vHalf;
flat in vec4 vClip;
flat in vec4 vColor;
flat in vec4 vKind;
uniform float uUnit;
uniform sampler2D uAtlas;
// Per palette: body ×3, rim ×3, outline (rgb) and glare (a), shadow. 0..3 are the looks, 4 is now.
uniform vec4 uPalette[40];
uniform vec4 uGo[4];      // body ×3, ink
uniform vec4 uAccent;     // switch channel
uniform vec4 uChannelLit; // light inside it
uniform vec4 uPool;
out vec4 outColor;

float box(vec2 p, vec2 h, float r) {
  r = min(r, min(h.x, h.y));
  vec2 q = abs(p) - (h - r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
vec3 over(vec3 under, vec3 top, float a) { return mix(under, top, clamp(a, 0.0, 1.0)); }
// CSS-like angle: 0 = up, clockwise.
float along(vec2 p, vec2 h, float degrees) {
  float a = radians(degrees);
  vec2 d = vec2(sin(a), -cos(a));
  return 0.5 + dot(p, d) / max(2.0 * (abs(h.x * d.x) + abs(h.y * d.y)), 1e-4);
}
vec3 ramp(vec3 a, vec3 b, vec3 c, float t, float middle) {
  return t < middle ? mix(a, b, clamp(t / middle, 0.0, 1.0))
                    : mix(b, c, clamp((t - middle) / (1.0 - middle), 0.0, 1.0));
}
// A soft ellipse of light; center and radii are fractions of the plate.
float bloom(vec2 p, vec2 h, vec2 center, vec2 radii, float reach) {
  vec2 uv = p / max(2.0 * h, vec2(1e-4)) + 0.5;
  return clamp(1.0 - length((uv - center) / radii) / reach, 0.0, 1.0);
}
// Premultiplied source-over.
void put(inout vec4 acc, vec3 color, float a) {
  a = clamp(a, 0.0, 1.0);
  acc = vec4(color * a, a) + acc * (1.0 - a);
}
float shadow(vec2 p, vec2 h, float r, float drop, float blur, float shrink) {
  float u = uUnit;
  vec2 hs = max(h - shrink * u, vec2(1.0));
  float d = box(p - vec2(0.0, drop * u), hs, max(r - shrink * u, 1.0));
  return 1.0 - smoothstep(-blur * 0.5 * u, blur * 0.5 * u, d);
}

vec4 liquid(vec2 p, vec2 h, float r, int palette, bool go) {
  float u = uUnit;
  int at = palette * 8;
  vec3 l1 = uPalette[at].rgb, l2 = uPalette[at + 1].rgb, l3 = uPalette[at + 2].rgb;
  vec3 r1 = uPalette[at + 3].rgb, r2 = uPalette[at + 4].rgb, r3 = uPalette[at + 5].rgb;
  vec4 outline = uPalette[at + 6], shade = uPalette[at + 7];
  float glare = outline.a;
  float d = box(p, h, r);
  vec4 acc = vec4(0.0);
  if (glare < 0.35) {
    put(acc, shade.rgb, shade.a * 0.65 * shadow(p, h, r, 6.0, 16.0, 4.0));
    float y_norm = clamp(0.5 - p.y / max(2.0 * h.y, 1.0), 0.0, 1.0);
    vec3 c = go
      ? mix(uGo[1].rgb, uGo[0].rgb, smoothstep(0.15, 0.95, y_norm))
      : mix(l3, l1, smoothstep(0.1, 0.95, y_norm));
    float top_rim = smoothstep(0.25, 0.98, y_norm);
    float rim = clamp(0.5 - (abs(d + 0.65 * u) - 0.65 * u), 0.0, 1.0);
    c = over(c, vec3(1.0), rim * (0.08 + (go ? 0.22 : 0.30) * top_rim));
    put(acc, c, clamp(0.5 - d, 0.0, 1.0));
    return acc;
  }
  put(acc, shade.rgb, shade.a * (go ? shadow(p, h, r, 14.0, 26.0, 10.0) : shadow(p, h, r, 9.0, 18.0, 8.0)));
  float ring = go ? 0.22 : 0.46;
  put(acc, go ? uGo[3].rgb : outline.rgb, ring * clamp(u + 0.5 - d, 0.0, 1.0));
  vec3 c = go ? ramp(uGo[0].rgb, uGo[1].rgb, uGo[2].rgb, along(p, h, 112.0), 0.52)
              : ramp(l1, l2, l3, along(p, h, 165.0), 0.55);
  c = over(c, vec3(1.0), (go ? 0.62 : glare) * bloom(p, h, vec2(0.34, -0.18), vec2(0.8, 0.6), 0.72));
  c = over(c, go ? vec3(1.0) : r1, (go ? 0.46 : 0.62) * bloom(p, h, vec2(0.62, 1.16), vec2(0.9, 0.7), 0.68));
  // Nacre, a little over a unit wide.
  float rim = clamp(0.5 - (abs(d + 0.8 * u) - 0.8 * u), 0.0, 1.0);
  c = over(c, ramp(r1, r2, r3, along(p, h, 118.0), 0.48), rim);
  // The window it reflects.
  vec2 size = min(h * vec2(0.4, 0.38), vec2(22.0, 8.0) * u);
  vec2 m = p + h - h * vec2(0.34, 0.28) - size * 0.5;
  float a = radians(-14.0);
  m = vec2(cos(a) * m.x + sin(a) * m.y, -sin(a) * m.x + cos(a) * m.y);
  m.x += m.y * 0.25;
  float spot = box(m, size * 0.5, min(size.x, size.y) * 0.48);
  c = over(c, vec3(1.0), (0.35 + glare * 0.6) * clamp(0.5 - spot, 0.0, 1.0));
  put(acc, c, clamp(0.5 - d, 0.0, 1.0));
  return acc;
}

void main() {
  vec2 edge = min(vPixel - vClip.xy, vClip.zw - vPixel);
  float inside = clamp(min(edge.x, edge.y) + 0.5, 0.0, 1.0);
  if (inside <= 0.0) discard;
  float alpha = vKind.z * inside;
  int kind = int(vKind.x + 0.5);
  if (kind == 7) {
    float a = texture(uAtlas, vUv / vec2(textureSize(uAtlas, 0))).r * vColor.a * alpha;
    outColor = vec4(vColor.rgb * a, a);
    return;
  }
  float u = uUnit;
  float d = box(vAt, vHalf, vKind.y);
  float body = clamp(0.5 - d, 0.0, 1.0);
  vec4 acc = vec4(0.0);
  if (kind == 0) {
    put(acc, vColor.rgb, vColor.a * body);
  } else if (kind == 1) {
    // Hollow: shaded under its upper lip.
    vec4 shade = uPalette[39];
    float lip = smoothstep(-5.0 * u, 1.0 * u, box(vAt - vec2(0.0, 2.0 * u), vHalf, vKind.y));
    put(acc, uPool.rgb, uPool.a * body);
    put(acc, shade.rgb, shade.a * lip * body);
  } else if (kind == 2) {
    acc = liquid(vAt, vHalf, vKind.y, int(vKind.w + 0.5), false);
  } else if (kind == 3) {
    acc = liquid(vAt, vHalf, vKind.y, 4, true);
  } else if (kind == 4) {
    vec3 c = ramp(mix(vec3(1.0), uAccent.rgb, 0.66), uAccent.rgb, uAccent.rgb, along(vAt, vHalf, 170.0), 0.62);
    c = over(c, uChannelLit.rgb, 0.7 * bloom(vAt, vHalf, vec2(0.4, 1.12), vec2(0.7, 0.6), 0.7));
    float rim = clamp(0.5 - (abs(d + 0.75 * u) - 0.75 * u), 0.0, 1.0);
    c = over(c, uPalette[35].rgb, 0.6 * rim);
    put(acc, c, body);
  } else if (kind == 5) {
    vec4 shade = uPalette[39];
    put(acc, shade.rgb, shade.a * shadow(vAt, vHalf, vKind.y, 3.0, 6.0, 1.0));
    vec3 c = mix(vec3(0.955), vec3(1.0), bloom(vAt, vHalf, vec2(0.34, 0.28), vec2(1.0), 0.72));
    float rim = clamp(0.5 - (abs(d + 0.5 * u) - 0.5 * u), 0.0, 1.0);
    c = over(c, uPalette[36].rgb, 0.6 * rim);
    put(acc, c, body);
  } else if (kind == 8) {
    vec4 shade = uPalette[39];
    put(acc, shade.rgb, shade.a * shadow(vAt, vHalf, vKind.y, 10.0, 26.0, 4.0));
    float y_norm = clamp(0.5 - vAt.y / max(2.0 * vHalf.y, 1.0), 0.0, 1.0);
    float top_wash = 0.030 * smoothstep(0.35, 1.0, y_norm);
    vec3 body_rgb = vColor.rgb + vec3(top_wash * 0.9, top_wash * 0.95, top_wash * 1.1);
    float rim_band = clamp(0.5 - (abs(d + 0.7 * u) - 0.7 * u), 0.0, 1.0);
    float rim_a = mix(0.04, 0.24, pow(y_norm, 1.55));
    put(acc, body_rgb, vColor.a * body);
    put(acc, vec3(1.0), rim_band * rim_a * body);
  } else if (kind == 9) {
    float y_norm = clamp(0.5 - vAt.y / max(2.0 * vHalf.y, 1.0), 0.0, 1.0);
    float rim_band = clamp(0.5 - (abs(d + 0.55 * u) - 0.55 * u), 0.0, 1.0);
    float rim_a = mix(0.035, 0.145, pow(y_norm, 1.6));
    put(acc, vColor.rgb, vColor.a * body);
    put(acc, vec3(1.0), rim_band * rim_a * body);
  } else {
    float ring = clamp(0.5 - (abs(d - 4.5 * u) - 1.5 * u), 0.0, 1.0);
    put(acc, vColor.rgb, vColor.a * ring);
  }
  outColor = acc * alpha;
}
