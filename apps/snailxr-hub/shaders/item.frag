#version 300 es
// What a plate is made of. Output is premultiplied sRGB.
precision highp float;
in vec2 vAt;
in vec2 vPixel;
in vec2 vUv;
flat in vec2 vHalf;
flat in vec4 vClip;
flat in vec4 vMore;
flat in vec4 vColor;
flat in vec4 vKind;
uniform float uUnit;
uniform vec4 uPanel;      // center and half size: nothing but shadows leaves it
uniform float uRound;     // its corners
uniform float uNight;       // which headset: 0 for a light panel, 1 for a dark one
uniform sampler2D uAtlas;
uniform sampler2D uDay;     // both premultiplied
uniform sampler2D uDark;
out vec4 outColor;

float box(vec2 p, vec2 h, float r) {
  r = min(r, min(h.x, h.y));
  vec2 q = abs(p) - (h - r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
  vec2 edge = min(vPixel - vClip.xy, vClip.zw - vPixel);
  float alpha = vKind.z * clamp(min(edge.x, edge.y) + 0.5, 0.0, 1.0);
  if (alpha <= 0.0) discard;
  int kind = int(vKind.x + 0.5);
  if (kind != 2) {
    // A pixel wide of the mark, or the panel's own edge would be smoothed twice.
    alpha *= clamp(1.0 - box(vPixel - uPanel.xy, uPanel.zw, uRound), 0.0, 1.0);
  }
  if (kind == 6) {
    outColor = mix(texture(uDay, vUv), texture(uDark, vUv), uNight) * alpha;
    return;
  }
  if (kind == 5) {
    float a = texture(uAtlas, vUv / vec2(textureSize(uAtlas, 0))).r * vColor.a * alpha;
    outColor = vec4(vColor.rgb * a, a);
    return;
  }
  float d = box(vAt, vHalf, vKind.y);
  float down = clamp(vAt.y / max(2.0 * vHalf.y, 1.0) + 0.5, 0.0, 1.0);
  vec4 color = vColor;
  float cover;
  if (kind == 0) {
    cover = clamp(0.5 - d, 0.0, 1.0);
  } else if (kind == 1) {
    color = mix(vColor, vMore, down);
    cover = clamp(0.5 - d, 0.0, 1.0);
  } else if (kind == 2) {
    // Close to a blurred rectangle: an S from inside the edge to outside.
    float t = 1.0 - smoothstep(-vKind.w, vKind.w, d);
    cover = t * t;
  } else if (kind == 3) {
    color = mix(vColor, vMore, down);
    float half_line = 0.5 * max(uUnit, 1.0);
    cover = clamp(half_line + 0.5 - abs(d + half_line), 0.0, 1.0);
  } else {
    cover = clamp(uUnit + 0.5 - abs(d - 3.0 * uUnit), 0.0, 1.0);
  }
  float a = color.a * cover * alpha;
  outColor = vec4(color.rgb * a, a);
}
