#version 300 es
// Plates and texts over the liquid: one instanced quad each, in painter's order.
layout(location = 0) in vec4 aRect;   // x, y, width, height in physical pixels
layout(location = 1) in vec4 aClip;   // x0, y0, x1, y1
layout(location = 2) in vec4 aUv;     // atlas pixels of a text: x, y, width, height
layout(location = 3) in vec4 aColor;  // straight alpha
layout(location = 4) in vec4 aKind;   // kind, corner radius, alpha, palette
uniform vec2 uView;   // window in physical pixels
uniform float uUnit;  // physical pixels per design unit
out vec2 vAt;         // from the plate's center
out vec2 vPixel;
out vec2 vUv;
flat out vec2 vHalf;
flat out vec4 vClip;
flat out vec4 vColor;
flat out vec4 vKind;

void main() {
  vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  // Room for shadows and rings; a text is exactly its mask.
  float grow = aKind.x > 6.5 ? 0.0 : (aKind.x < 1.5 ? 1.0 : 30.0 * uUnit);
  vec2 pixel = aRect.xy - grow + corner * (aRect.zw + 2.0 * grow);
  vHalf = aRect.zw * 0.5;
  vAt = pixel - aRect.xy - vHalf;
  vPixel = pixel;
  vUv = aUv.xy + corner * aUv.zw;
  vClip = aClip;
  vColor = aColor;
  vKind = aKind;
  gl_Position = vec4(pixel.x / uView.x * 2.0 - 1.0, 1.0 - pixel.y / uView.y * 2.0, 0.0, 1.0);
}
