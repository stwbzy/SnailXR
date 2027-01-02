/* SnailXR home page: scrolling puts the headset on.
 *
 * The glass layer is as large as the window and is clipped to the outline of
 * the headset's glass. Scrolling makes the outline grow past the window, and
 * the same layer then shows the world, the menu, the dark room and the night.
 * With reduced motion the scenes fade in place and nothing grows. */

// Outline of the glass, as fractions of the headset picture.
const OUTLINE = [[0.0325, 0.5646], [0.0338, 0.5555], [0.0375, 0.5208], [0.0438, 0.4916], [0.0525, 0.4666], [0.0637, 0.4445], [0.0773, 0.4262], [0.0931, 0.4087], [0.1111, 0.3948], [0.131, 0.3825], [0.1529, 0.3716], [0.1767, 0.3629], [0.2021, 0.3557], [0.2291, 0.3499], [0.2574, 0.3456], [0.2871, 0.342], [0.3179, 0.3398], [0.3496, 0.3376], [0.3822, 0.3369], [0.4153, 0.3362], [0.4489, 0.3362], [0.4828, 0.3362], [0.5167, 0.3362], [0.5505, 0.3362], [0.5841, 0.3362], [0.6173, 0.3369], [0.6498, 0.3376], [0.6816, 0.3398], [0.7124, 0.342], [0.742, 0.3456], [0.7704, 0.3499], [0.7974, 0.3557], [0.8228, 0.3629], [0.8466, 0.3716], [0.8685, 0.3825], [0.8884, 0.3948], [0.9064, 0.4087], [0.9222, 0.4262], [0.9357, 0.4445], [0.9469, 0.4666], [0.9557, 0.4916], [0.962, 0.5208], [0.9657, 0.5555], [0.967, 0.5646], [0.967, 0.6861], [0.9657, 0.7022], [0.962, 0.7513], [0.9558, 0.7884], [0.947, 0.817], [0.9358, 0.8426], [0.9223, 0.8638], [0.9066, 0.8842], [0.8886, 0.9017], [0.8687, 0.917], [0.8468, 0.9308], [0.823, 0.9424], [0.7976, 0.9518], [0.7706, 0.9604], [0.7421, 0.9669], [0.7123, 0.9705], [0.6813, 0.9713], [0.6492, 0.9662], [0.6163, 0.9531], [0.583, 0.9336], [0.5496, 0.9121], [0.5163, 0.8987], [0.4832, 0.8987], [0.4499, 0.9121], [0.4164, 0.9336], [0.3831, 0.9531], [0.3503, 0.9654], [0.3182, 0.9713], [0.2872, 0.9705], [0.2574, 0.9669], [0.2289, 0.9604], [0.2019, 0.9518], [0.1765, 0.9424], [0.1527, 0.9308], [0.1308, 0.917], [0.1108, 0.9017], [0.0929, 0.8842], [0.0771, 0.8638], [0.0636, 0.8426], [0.0525, 0.817], [0.0437, 0.7877], [0.0375, 0.7506], [0.0337, 0.7022], [0.0325, 0.6861]];
const ASPECT = 1392 / 1878;
const GLASS = { x: 0.5, y: 0.61 };

const stage = document.querySelector("[data-stage]");
const $ = (name) => stage.querySelector(`[data-${name}]`);
const view = $("view");
const glass = $("glass");
const headset = $("headset");
const eyes = $("eyes");
const awake = $("eyes-awake");
const happy = $("eyes-happy");
const world = $("world");
const night = $("night");
const menu = $("menu");
const alarm = $("alarm");
const scrim = $("scrim");
const canvas = $("room");
const header = document.querySelector("[data-header]");
const steps = Object.fromEntries(
  [...stage.querySelectorAll("[data-step]")].map((el) => [el.dataset.step, el]),
);
const order = Object.keys(steps);
const captions = order.map((name, i) => ({
  name,
  el: steps[name].querySelector(".caption"),
  next: order[i + 1],
}));
const reduced = matchMedia("(prefers-reduced-motion: reduce)");

const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const ramp = (t, a, b) => clamp((t - a) / (b - a));
const smooth = (t) => t * t * (3 - 2 * t);
const mix = (a, b, t) => a + (b - a) * t;

let vw = 0;
let vh = 0;
let width = 0;
let full = 1;
let pace = 1;
let at = {};
let pointer = { x: 0, y: 0 };
let look = { x: 0, y: 0 };
let blink = 0;
let queued = false;

function measure() {
  vw = view.clientWidth;
  vh = view.clientHeight;
  pace = parseFloat(getComputedStyle(stage).getPropertyValue("--pace")) || 1;
  const tall = vh > vw;
  width = tall ? Math.min(vw * 0.98, vh * 0.6) : Math.min(vw * 0.58, vh * 0.66, 1040);
  stage.style.setProperty("--w", `${width}px`);
  // Scale at which the glass, corners and nose included, covers the window.
  full = Math.max(vw / (width * 0.62), vh / (width * ASPECT * 0.4));
  const top = stage.getBoundingClientRect().top;
  for (const [name, el] of Object.entries(steps)) {
    // Moment, in scrolled pixels, at which the step enters from below.
    at[name] = el.getBoundingClientRect().top - top - vh;
  }
  const dpr = Math.min(devicePixelRatio || 1, 2);
  canvas.width = Math.round(vw * dpr);
  canvas.height = Math.round(vh * dpr);
  queue();
}

function queue() {
  if (!queued) {
    queued = true;
    requestAnimationFrame(frame);
  }
}

function show(el, opacity, transform) {
  el.style.opacity = opacity;
  el.style.visibility = opacity > 0 ? "visible" : "hidden";
  if (transform !== undefined) el.style.transform = transform;
}

function frame() {
  queued = false;
  const y = -stage.getBoundingClientRect().top;
  if (y > stage.offsetHeight - 80) {
    header.removeAttribute("data-over");
    header.style.opacity = 1;
    header.toggleAttribute("data-solid", true);
    return;
  }
  const calm = reduced.matches;
  // Times below are in screens of scroll at pace 1.
  const since = (name) => (y - at[name]) / (vh * pace);

  look.x += (pointer.x - look.x) * 0.12;
  look.y += (pointer.y - look.y) * 0.12;
  const moving = Math.abs(pointer.x - look.x) + Math.abs(pointer.y - look.y) > 0.002;

  // 0: headset in front of you. 1: you are wearing it.
  const on = ramp(y / (vh * pace), 0.04, 0.95);
  const off = ramp(since("off"), 0.06, 0.94);
  const worn = off > 0 ? 1 - off : on;
  const grow = smooth(worn);
  const s = calm ? 1 : Math.exp(Math.log(full) * grow);
  // Where the glass rests: between the name and the buttons on the first
  // screen, and above "Good morning" on the last.
  const rest = off > 0 ? (vh > vw ? 0.34 : 0.38) : vh > vw ? 0.46 : 0.5;
  const cx = vw / 2;
  const cy = vh * mix(rest, 0.5, calm ? 0 : grow);
  const w = width * s;
  const h = w * ASPECT;
  const inside = calm ? worn > 0.5 : worn >= 1;

  headset.style.transform = `translate(${cx - GLASS.x * w}px, ${cy - GLASS.y * h}px) scale(${s})`;
  headset.style.visibility = inside ? "hidden" : "visible";
  if (inside) {
    glass.style.clipPath = "none";
  } else {
    let d = "";
    for (const [px, py] of OUTLINE) {
      d += `${d ? "L" : "M"}${(cx + (px - GLASS.x) * w).toFixed(1)} ${(cy + (py - GLASS.y) * h).toFixed(1)}`;
    }
    glass.style.clipPath = `path("${d}Z")`;
  }

  // Eyes
  const eyesOn = 1 - ramp(worn, 0.12, 0.42);
  const ew = width * 0.86 * s;
  const ex = cx - ew / 2 + (calm ? 0 : look.x * ew * 0.075);
  const ey = cy - ew / 4 + (calm ? 0 : look.y * ew * 0.05);
  show(eyes, eyesOn, `translate(${ex}px, ${ey}px) scale(${s})`);
  const morning = off > 0;
  awake.setAttribute("opacity", morning ? 0 : 1);
  happy.setAttribute("opacity", morning ? 1 : 0);
  awake.setAttribute("transform", `scale(1 ${mix(1, 0.06, blink)})`);

  // Scenes
  const drift = calm ? "" : `translate(${-look.x * 14}px, ${-look.y * 9}px) `;
  const dark = ramp(since("room"), 0, 0.4);
  const sleep = ramp(since("night"), 0, 0.4);
  const dim = ramp(since("night"), 0.35, 0.95);
  const wake = ramp(since("night"), 1.02, 1.14);
  const lit = calm ? (worn > 0.5 ? 1 : 0) : ramp(on, 0.14, 0.5);
  show(world, dark < 1 ? lit : 0, `${drift}scale(${calm ? 1 : mix(1.32, 1.05, smooth(on))})`);
  const room = ramp(since("room"), 0, 0.28) * (sleep < 1 ? 1 : 0);
  show(canvas, room);
  if (room > 0) drawRoom(calm ? 1 : ramp(since("room"), 0.24, 0.95), since("room"), calm);
  show(night, sleep * (calm ? (inside ? 1 : 0) : 1 - ramp(off, 0.5, 0.86)), `${drift}scale(1.05)`);
  night.style.filter = `brightness(${mix(0.95, 0.3, dim).toFixed(3)})`;

  const opened = ramp(since("menu"), 0.1, 0.34) * (1 - ramp(since("room"), -0.04, 0.16));
  show(menu, opened, calm ? "" : `translate(${look.x * 10}px, ${look.y * 6}px) scale(${mix(0.94, 1, smooth(opened))})`);
  const ringing = wake * (1 - ramp(off, 0.02, 0.2));
  show(alarm, ringing, calm ? "" : `translate(${look.x * 10}px, ${look.y * 6}px) scale(${mix(0.94, 1, smooth(ringing))})`);
  show(scrim, inside ? 1 : ramp(worn, 0.7, 1));

  // Captions leave before the next scene needs the room.
  captions.forEach(({ name, el, next }) => {
    const entering = name === "hero" ? 1 : name === "off" ? ramp(off, 0.72, 0.95) : ramp(since(name), name === "world" ? 0.86 : 0.04, name === "world" ? 1 : 0.22);
    const leaving = next ? ramp(since(next), next === "world" ? 0.05 : 0, next === "world" ? 0.32 : 0.16) : 0;
    const opacity = entering * (1 - leaving);
    el.style.opacity = opacity;
    el.style.visibility = opacity > 0 ? "visible" : "hidden";
  });
  // The header changes ink while the edge of the glass passes behind it.
  header.style.opacity = calm ? 1 : 1 - ramp(worn, 0.4, 0.5) * (1 - ramp(worn, 0.84, 0.96));
  header.toggleAttribute("data-over", worn > 0.66);
  header.toggleAttribute("data-solid", false);

  if (moving || blink > 0) queue();
}

/* ── The room, drawn the way the headset draws it: 25 cm squares on walls,
 *    floor and ceiling, and a brighter line along every edge. ──────────── */

const ROOM = { x0: -2.25, x1: 2.25, y0: 0, y1: 2.5, z0: -1, z1: 4.25 };
// Boxes as [x0, y0, z0, x1, y1, z1], from the far end to the near one.
const BOXES = [
  [-0.05, 0, 3.75, 0.4, 0.5, 4.2],
  [0.08, 0.5, 3.9, 0.26, 0.86, 4.06],
  [0.5, 0, 4.13, 2.2, 1.05, 4.25],
  [0.5, 0.12, 2.2, 2.2, 0.52, 4.13],
  [0.62, 0.52, 3.65, 1.28, 0.66, 4.08],
  [1.42, 0.52, 3.65, 2.08, 0.66, 4.08],
  [-2.2, 0, 2.95, -2.14, 0.7, 3.01],
  [-1.56, 0, 2.95, -1.5, 0.7, 3.01],
  [-2.2, 0, 1.45, -2.14, 0.7, 1.51],
  [-1.56, 0, 1.45, -1.5, 0.7, 1.51],
  [-2.25, 0.7, 1.4, -1.48, 0.75, 3.06],
  [-2.06, 0.75, 2.1, -1.9, 0.88, 2.36],
  [-2.02, 0.86, 1.78, -1.96, 1.32, 2.68],
  [-1.2, 0.06, 1.95, -1.14, 0.45, 2.01],
  [-1.42, 0.45, 1.75, -0.94, 0.53, 2.23],
  [-0.98, 0.53, 1.78, -0.92, 1.08, 2.2],
];
const QUADS = [
  // Door on the far wall, window on the right one.
  [[-1.45, 0, 4.25], [-1.45, 2.05, 4.25], [-0.55, 2.05, 4.25], [-0.55, 0, 4.25]],
  [[2.25, 0.95, 1.2], [2.25, 2.1, 1.2], [2.25, 2.1, 2.7], [2.25, 0.95, 2.7]],
];

const GRID = [];
{
  const { x0, x1, y0, y1, z0, z1 } = ROOM;
  const span = (a, b) => Array.from({ length: Math.round((b - a) / 0.25) + 1 }, (_, i) => a + i * 0.25);
  const xs = span(x0, x1);
  const ys = span(y0, y1);
  const zs = span(z0, z1);
  for (const y of [y0, y1]) {
    for (const x of xs) for (const z of zs.slice(0, -1)) GRID.push([x, y, z, x, y, z + 0.25]);
    for (const z of zs) for (const x of xs.slice(0, -1)) GRID.push([x, y, z, x + 0.25, y, z]);
  }
  for (const x of [x0, x1]) {
    for (const y of ys) for (const z of zs.slice(0, -1)) GRID.push([x, y, z, x, y, z + 0.25]);
    for (const z of zs) for (const y of ys.slice(0, -1)) GRID.push([x, y, z, x, y + 0.25, z]);
  }
  for (const y of ys) for (const x of xs.slice(0, -1)) GRID.push([x, y, z1, x + 0.25, y, z1]);
  for (const x of xs) for (const y of ys.slice(0, -1)) GRID.push([x, y, z1, x, y + 0.25, z1]);
}

const ink = canvas.getContext("2d");

function drawRoom(reach, t, calm) {
  const W = canvas.width;
  const H = canvas.height;
  const yaw = calm ? 0 : look.x * 0.09 + (t - 0.8) * 0.07;
  const pitch = -0.11 + (calm ? 0 : -look.y * 0.04);
  const eye = [calm ? 0 : look.x * 0.12, 1.55, -0.35];
  const focal = Math.max(W * 0.62, H * 0.74);
  const [sy, cyaw, sp, cp] = [Math.sin(yaw), Math.cos(yaw), Math.sin(pitch), Math.cos(pitch)];
  const far = reach * 7;
  const px = Math.max(1, H / 900);

  const turn = (x, y, z) => {
    const dx = x - eye[0];
    const dy = y - eye[1];
    const dz = z - eye[2];
    const rx = dx * cyaw - dz * sy;
    const rz = dx * sy + dz * cyaw;
    return [rx, dy * cp - rz * sp, dy * sp + rz * cp];
  };
  const put = ([x, y, z]) => [W / 2 + (x / z) * focal, H * 0.45 - (y / z) * focal];
  const NEAR = 0.12;
  const cut = (a, b) => {
    if (a[2] < NEAR && b[2] < NEAR) return null;
    const at = (p, q) => {
      const k = (NEAR - p[2]) / (q[2] - p[2]);
      return [mix(p[0], q[0], k), mix(p[1], q[1], k), NEAR];
    };
    return [put(a[2] < NEAR ? at(a, b) : a), put(b[2] < NEAR ? at(b, a) : b)];
  };

  ink.fillStyle = "#000";
  ink.fillRect(0, 0, W, H);
  ink.lineCap = "round";

  // Grid, grouped by brightness so each group is a single stroke.
  const groups = Array.from({ length: 10 }, () => new Path2D());
  for (const g of GRID) {
    const a = turn(g[0], g[1], g[2]);
    const b = turn(g[3], g[4], g[5]);
    const distance = Math.hypot(a[0], a[1], a[2]);
    const light = ramp(far - distance, 0, 1.1) * mix(1, 0.5, ramp(distance, 1.5, 5));
    const line = light > 0.03 && cut(a, b);
    if (!line) continue;
    const path = groups[Math.min(9, Math.floor(light * 10))];
    path.moveTo(...line[0]);
    path.lineTo(...line[1]);
  }
  ink.lineWidth = px;
  groups.forEach((path, i) => {
    ink.strokeStyle = `rgb(176 206 255 / ${(((i + 0.5) / 10) * 0.62).toFixed(3)})`;
    ink.stroke(path);
  });

  const { x0, x1, y0, y1, z0, z1 } = ROOM;
  const bright = (points, close, depth) => {
    const light = ramp(far - depth, 0, 1.1);
    if (light <= 0) return;
    ink.strokeStyle = `rgb(226 238 255 / ${(light * 0.92).toFixed(3)})`;
    ink.lineWidth = px * 1.7;
    ink.beginPath();
    for (let i = 0; i < points.length - (close ? 0 : 1); i += 1) {
      const line = cut(points[i], points[(i + 1) % points.length]);
      if (!line) continue;
      ink.moveTo(...line[0]);
      ink.lineTo(...line[1]);
    }
    ink.stroke();
  };
  // Where walls, floor and ceiling meet.
  bright([[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]].map((p) => turn(...p)), true, 4.6);
  for (const [x, y] of [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]) {
    bright([turn(x, y, z0), turn(x, y, z1)], false, 3);
  }
  for (const quad of QUADS) bright(quad.map((p) => turn(...p)), true, 4);

  for (const [a0, b0, c0, a1, b1, c1] of BOXES) {
    const faces = [
      [eye[2] < c0, [[a0, b0, c0], [a1, b0, c0], [a1, b1, c0], [a0, b1, c0]]],
      [eye[0] < a0, [[a0, b0, c0], [a0, b0, c1], [a0, b1, c1], [a0, b1, c0]]],
      [eye[0] > a1, [[a1, b0, c0], [a1, b0, c1], [a1, b1, c1], [a1, b1, c0]]],
      [eye[1] > b1, [[a0, b1, c0], [a1, b1, c0], [a1, b1, c1], [a0, b1, c1]]],
      [eye[1] < b0, [[a0, b0, c0], [a1, b0, c0], [a1, b0, c1], [a0, b0, c1]]],
    ];
    for (const [seen, face] of faces) {
      if (!seen) continue;
      const turned = face.map((p) => turn(...p));
      const depth = Math.hypot(...turned[0]);
      if (far < depth || turned.some((p) => p[2] < NEAR)) continue;
      ink.fillStyle = "#000";
      ink.beginPath();
      turned.forEach((p, i) => (i ? ink.lineTo(...put(p)) : ink.moveTo(...put(p))));
      ink.closePath();
      ink.fill();
      bright(turned, true, depth);
    }
  }
}

/* ── Looking around ────────────────────────────────────────────────────── */

function wink() {
  if (reduced.matches || blink > 0) return;
  const start = performance.now();
  const tick = (now) => {
    const t = (now - start) / 190;
    blink = t < 1 ? Math.sin(Math.PI * t) : 0;
    queue();
    if (t < 1) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

// Lag blinks when greeted and now and then while the pointer moves, so
// nothing on the page keeps moving on its own.
let lastBlink = performance.now();
addEventListener(
  "pointermove",
  (event) => {
    if (event.pointerType === "touch") return;
    pointer = { x: (event.clientX / vw) * 2 - 1, y: (event.clientY / vh) * 2 - 1 };
    if (event.timeStamp - lastBlink > 4200) {
      lastBlink = event.timeStamp;
      wink();
    }
    queue();
  },
  { passive: true },
);

addEventListener("scroll", queue, { passive: true });
addEventListener("resize", measure);
reduced.addEventListener("change", queue);

measure();
frame();
stage.classList.add("ready");
document.fonts?.ready.then(measure);
setTimeout(wink, 900);
setTimeout(wink, 2600);

/* ── Highlights gallery ────────────────────────────────────────────────── */

const gallery = document.querySelector("[data-gallery]");
if (gallery) {
  const track = gallery.querySelector("[data-track]");
  const slides = [...track.children];
  const status = gallery.querySelector("[data-status]");
  const dotsBox = gallery.querySelector("[data-dots]");
  const prev = gallery.querySelector('[data-direction="previous"]');
  const next = gallery.querySelector('[data-direction="next"]');
  const dots = slides.map((slide, i) => {
    const dot = document.createElement("button");
    dot.type = "button";
    dot.className = "dot";
    dot.setAttribute("aria-label", slide.dataset.markerName);
    dot.addEventListener("click", () => go(i));
    dotsBox.append(dot);
    return dot;
  });

  let pending = null;
  let settled = -1;
  let shown = -1;
  let framed = false;

  const centre = (slide) => slide.offsetLeft + slide.offsetWidth / 2 - track.clientWidth / 2;
  const nearest = () => {
    let best = 0;
    slides.forEach((slide, i) => {
      if (Math.abs(centre(slide) - track.scrollLeft) < Math.abs(centre(slides[best]) - track.scrollLeft)) best = i;
    });
    return best;
  };
  const mark = (i) => {
    if (i === shown) return;
    shown = i;
    dots.forEach((dot, k) => dot.setAttribute("aria-current", String(k === i)));
  };
  function go(i) {
    const target = Math.max(0, Math.min(slides.length - 1, i));
    pending = target;
    mark(target);
    track.scrollTo({ left: centre(slides[target]), behavior: reduced.matches ? "instant" : "smooth" });
  }
  const settle = (quiet) => {
    pending = null;
    const i = nearest();
    mark(i);
    const atStart = i === 0;
    const atEnd = i === slides.length - 1;
    // A disabled button loses focus, so hand it to the other one.
    if (atStart && document.activeElement === prev) next.focus();
    if (atEnd && document.activeElement === next) prev.focus();
    prev.disabled = atStart;
    next.disabled = atEnd;
    if (!quiet && i !== settled) status.textContent = `${slides[i].dataset.markerName}, ${i + 1} of ${slides.length}`;
    settled = i;
  };

  prev.addEventListener("click", () => go((pending ?? nearest()) - 1));
  next.addEventListener("click", () => go((pending ?? nearest()) + 1));
  track.addEventListener(
    "scroll",
    () => {
      if (pending !== null || framed) return;
      framed = true;
      requestAnimationFrame(() => {
        framed = false;
        mark(nearest());
      });
    },
    { passive: true },
  );
  if ("onscrollend" in window) {
    track.addEventListener("scrollend", () => settle(false));
  } else {
    let timer;
    track.addEventListener("scroll", () => {
      clearTimeout(timer);
      timer = setTimeout(() => settle(false), 120);
    }, { passive: true });
  }
  settle(true);
}

/* ── Demo video ────────────────────────────────────────────────────────── */

const demo = document.querySelector("[data-demo]");
if (demo) {
  const video = demo.querySelector("video");
  const play = demo.querySelector("[data-play]");
  const list = demo.querySelector("[data-chapters]");
  const player = demo.querySelector(".demo-player");
  const chapters = [...list.querySelectorAll("[data-at]")].map((button) => ({
    button,
    at: Number(button.dataset.at),
  }));
  const END = 56.3; // The last feature gives way to the closing card.
  let pendingSeek = null;

  const start = () => {
    if (play.hidden) return;
    const focused = document.activeElement === play;
    play.hidden = true;
    video.controls = true;
    if (focused) video.focus({ preventScroll: true });
  };
  const run = () => {
    start();
    // Refused or interrupted: the player's own controls are there to retry.
    video.play().catch(() => {});
  };
  const syncChapters = () => {
    const now = video.currentTime;
    const current = now < END ? chapters.findLast(({ at }) => now >= at) : undefined;
    for (const { button } of chapters) {
      if (button === current?.button) button.setAttribute("aria-current", "true");
      else button.removeAttribute("aria-current");
    }
  };

  video.controls = false;
  play.hidden = false;
  list.hidden = false;
  play.addEventListener("click", run);
  video.addEventListener("click", () => {
    if (!play.hidden) run();
  });
  video.addEventListener("play", start);
  video.addEventListener("loadedmetadata", () => {
    if (pendingSeek !== null) {
      video.currentTime = pendingSeek;
      pendingSeek = null;
      syncChapters();
    }
  });
  video.addEventListener("timeupdate", syncChapters);
  video.addEventListener("seeked", syncChapters);

  for (const { button, at } of chapters) {
    button.addEventListener("click", () => {
      const target = at + 0.05;
      if (video.readyState > 0) {
        pendingSeek = null;
        video.currentTime = target;
        syncChapters();
      } else {
        pendingSeek = target;
      }
      run();
      player.scrollIntoView({
        block: "nearest",
        behavior: reduced.matches ? "instant" : "smooth",
      });
    });
  }

  // The whole headset scene sits between the first screen and the video, so
  // the link goes straight there instead of scrolling through it.
  document.querySelector("[data-demo-link]")?.addEventListener("click", (event) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    history.pushState(null, "", "#demo");
    demo.scrollIntoView({ behavior: "instant" });
    play.hidden ? video.focus({ preventScroll: true }) : play.focus({ preventScroll: true });
  });
}
