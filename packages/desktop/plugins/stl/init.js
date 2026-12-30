// Desktop's built-in STL plugin: read-only 3D previews of `.stl` files in the file view,
// built on the desktop plugin API (`ctx.AddFileViewer`, `Workspace.ReadBytesAsync`, and a
// `ui.surface` fed by `Images.CreateSurface` / `UpdateRgba`) instead of host code.
//
// The mesh is parsed (bounded ASCII and binary, 1M-triangle cap; `ReadBytesAsync` itself
// caps payloads at 32 MiB) into flat `Float32Array`s — one position and one normal array,
// no per-triangle objects, so a 225k-triangle mesh fits the plugin VM's 64 MiB heap —
// and rasterized here into an RGBA frame. Same camera and flat shading as the former
// host-side preview: yaw-then-pitch rotation, perspective-correct nearest-wins depth,
// key + fill light over a neutral base. Drag rotates, Mod+drag pans, wheel/pinch zooms,
// and a quick double-press (or `r` / `Escape`) resets the opening view.
// No GPU 3D is available through the plugin API (`ui.canvas` is capped at 2,048 ops and
// `ui.shader` is fragment-only post-processing), so rendering stays CPU-bound; drags
// render at draft resolution and settle at full resolution on release.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

const MAX_TRIANGLES = 1000000;
const W = 960;
const H = 720;
const DRAFT_W = 480;
const DRAFT_H = 360;

const OPENING = { yaw: Math.PI - 0.62, pitch: -0.38, zoom: 1, pan: [0, 0] };
const ZOOM_MIN = 0.2;
const ZOOM_MAX = 40;
const ROTATE_SENSITIVITY = 0.008;
const PITCH_LIMIT = 1.5;
const KEY_LIGHT = [-0.5, 0.62, -0.6];
const FILL_LIGHT = [0.66, -0.36, -0.66];
const AMBIENT = 0.24;
const KEY_STRENGTH = 0.72;
const FILL_STRENGTH = 0.3;
const BASE_COLOR = [0.76, 0.78, 0.81];

// GPU viewer page for `ui.embed` (desktop only). No external dependencies: the
// mesh arrives in base64 chunks over `Embeds.PostMessage` and is drawn with
// raw WebGL1. Kept free of backticks and `${` so it can live in a template literal.
const VIEWER_HTML = `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; height: 100%; background: #2b2e33; overflow: hidden; }
  canvas { display: block; width: 100%; height: 100%; touch-action: none; cursor: grab; }
  canvas.dragging { cursor: grabbing; }
  #msg { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center;
         color: #c8ccd4; font: 14px system-ui, sans-serif; pointer-events: none; }
</style>
</head>
<body>
<canvas id="c"></canvas>
<div id="msg">Loading STL…</div>
<script>
'use strict';
var canvas = document.getElementById('c');
var msg = document.getElementById('msg');
var gl = canvas.getContext('webgl', { antialias: true, alpha: false }) || canvas.getContext('experimental-webgl');
if (!gl) { msg.textContent = 'WebGL is not available in this embed.'; }
var MAX_TRIANGLES = 1000000;
var OPENING = { yaw: Math.PI - 0.62, pitch: -0.38, zoom: 1, pan: [0, 0] };
var pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: 1, pan: [0, 0] };
var mesh = null; // { pos, nrm, count, radius }
var program = null, vboPos = null, vboNrm = null, uni = {};
var needsDraw = true;

var VS = [
  'attribute vec3 a_pos;',
  'attribute vec3 a_nrm;',
  'uniform float u_sinYaw, u_cosYaw, u_sinPitch, u_cosPitch;',
  'uniform float u_fit, u_cx, u_cy, u_dist, u_radius, u_w, u_h;',
  'varying vec3 v_nrm;',
  'void main() {',
  '  float x1 = a_pos.x * u_cosYaw + a_pos.z * u_sinYaw;',
  '  float z1 = -a_pos.x * u_sinYaw + a_pos.z * u_cosYaw;',
  '  vec3 r = vec3(-x1, a_pos.y * u_cosPitch - z1 * u_sinPitch, a_pos.y * u_sinPitch + z1 * u_cosPitch);',
  '  float d = u_dist + r.z;',
  '  float inv = 1.0 / d;',
  '  gl_Position = vec4(r.x * inv * u_fit / (u_w * 0.5), r.y * inv * u_fit / (u_h * 0.5), (d - u_dist) / u_radius, 1.0);',
  '  float nx1 = -a_nrm.x * u_sinYaw + a_nrm.z * u_cosYaw;',
  '  v_nrm = vec3(-(a_nrm.x * u_cosYaw + a_nrm.z * u_sinYaw), a_nrm.y * u_cosPitch - nx1 * u_sinPitch, a_nrm.y * u_sinPitch + nx1 * u_cosPitch);',
  '}'
].join('\n');
var FS = [
  'precision mediump float;',
  'varying vec3 v_nrm;',
  'void main() {',
  '  vec3 n = normalize(v_nrm);',
  '  float light = 0.24 + 0.72 * max(0.0, dot(n, vec3(-0.5, 0.62, -0.6))) + 0.3 * max(0.0, dot(n, vec3(0.66, -0.36, -0.66)));',
  '  vec3 base = vec3(0.76, 0.78, 0.81);',
  '  gl_FragColor = vec4(clamp(base * light, 0.0, 1.0), 1.0);',
  '}'
].join('\n');

function compile(type, src) {
  var sh = gl.createShader(type);
  gl.shaderSource(sh, src);
  gl.compileShader(sh);
  if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) { throw new Error(gl.getShaderInfoLog(sh)); }
  return sh;
}
function initGL() {
  program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, VS));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, FS));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
  gl.useProgram(program);
  var names = ['u_sinYaw', 'u_cosYaw', 'u_sinPitch', 'u_cosPitch', 'u_fit', 'u_cx', 'u_cy', 'u_dist', 'u_radius', 'u_w', 'u_h'];
  for (var i = 0; i < names.length; i++) uni[names[i]] = gl.getUniformLocation(program, names[i]);
  gl.enable(gl.DEPTH_TEST);
  gl.clearColor(0.168, 0.180, 0.200, 1.0);
  gl.clearDepth(1.0);
}

function cross(a, b) { return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]; }

function finish(pos) {
  var count = pos.length / 9;
  var i, k, v;
  for (i = 0; i < pos.length; i += 3) { var y = pos[i + 1]; pos[i + 1] = pos[i + 2]; pos[i + 2] = -y; }
  var min = [Infinity, Infinity, Infinity], max = [-Infinity, -Infinity, -Infinity], volume = 0;
  for (i = 0; i < pos.length; i += 9) {
    for (k = 0; k < 9; k++) { min[k % 3] = Math.min(min[k % 3], pos[i + k]); max[k % 3] = Math.max(max[k % 3], pos[i + k]); }
    volume += pos[i] * cross([pos[i + 3] - pos[i], pos[i + 4] - pos[i + 1], pos[i + 5] - pos[i + 2]],
                             [pos[i + 6] - pos[i], pos[i + 7] - pos[i + 1], pos[i + 8] - pos[i + 2]])[0];
  }
  if (volume < 0) {
    for (i = 0; i < pos.length; i += 9) for (k = 0; k < 3; k++) { var t = pos[i + 3 + k]; pos[i + 3 + k] = pos[i + 6 + k]; pos[i + 6 + k] = t; }
  }
  var center = [(min[0] + max[0]) / 2, (min[1] + max[1]) / 2, (min[2] + max[2]) / 2];
  var nrm = new Float32Array(count * 3), radius = 0;
  for (i = 0; i < pos.length; i += 9) {
    for (k = 0; k < 9; k++) pos[i + k] -= center[k % 3];
    var n = cross([pos[i + 3] - pos[i], pos[i + 4] - pos[i + 1], pos[i + 5] - pos[i + 2]],
                  [pos[i + 6] - pos[i], pos[i + 7] - pos[i + 1], pos[i + 8] - pos[i + 2]]);
    var len = Math.hypot(n[0], n[1], n[2]);
    if (len > 1e-12) { nrm[i / 3] = n[0] / len; nrm[i / 3 + 1] = n[1] / len; nrm[i / 3 + 2] = n[2] / len; }
    for (v = 0; v < 3; v++) radius = Math.max(radius, Math.hypot(pos[i + v * 3], pos[i + v * 3 + 1], pos[i + v * 3 + 2]));
  }
  return { pos: pos, nrm: nrm, count: count, radius: radius };
}

function parseBinary(bytes) {
  if (bytes.length < 84) return null;
  var view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  var count = view.getUint32(80, true);
  if (84 + count * 50 !== bytes.length) return null;
  if (count > MAX_TRIANGLES) throw new Error('too-large');
  var pos = new Float32Array(count * 9);
  for (var i = 0; i < count; i++) {
    for (var j = 0; j < 9; j++) {
      var f = view.getFloat32(84 + i * 50 + 12 + j * 4, true);
      if (!isFinite(f)) throw new Error('malformed');
      pos[i * 9 + j] = f;
    }
  }
  return finish(pos);
}

function parseAscii(text) {
  var pos = [], tris = 0, filled = 0;
  var lines = text.split('\n');
  for (var i = 0; i < lines.length; i++) {
    var line = lines[i].trim();
    if (line.slice(0, 6).toLowerCase() !== 'vertex') continue;
    var vals = line.slice(6).trim().split(/\s+/).slice(0, 3).map(Number);
    if (vals.length < 3 || !vals.every(isFinite)) throw new Error('malformed');
    pos.push(vals[0], vals[1], vals[2]);
    if (++filled === 3) { filled = 0; if (++tris > MAX_TRIANGLES) throw new Error('too-large'); }
  }
  if (tris === 0) throw new Error('malformed');
  return finish(new Float32Array(pos));
}

function parse(bytes, kind) {
  if (kind === 'ascii') return parseAscii(new TextDecoder().decode(bytes));
  var m = parseBinary(bytes);
  if (m) return m;
  return parseAscii(new TextDecoder().decode(bytes));
}

function setMesh(m) {
  mesh = m;
  if (vboPos) gl.deleteBuffer(vboPos);
  if (vboNrm) gl.deleteBuffer(vboNrm);
  vboPos = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vboPos);
  gl.bufferData(gl.ARRAY_BUFFER, mesh.pos, gl.STATIC_DRAW);
  vboNrm = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vboNrm);
  gl.bufferData(gl.ARRAY_BUFFER, mesh.nrm, gl.STATIC_DRAW);
  pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: 1, pan: [0, 0] };
  msg.style.display = 'none';
  needsDraw = true;
}

function resize() {
  var dpr = Math.min(2, window.devicePixelRatio || 1);
  var w = Math.max(2, Math.round(canvas.clientWidth * dpr));
  var h = Math.max(2, Math.round(canvas.clientHeight * dpr));
  if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; needsDraw = true; }
}

function draw() {
  if (!gl || !mesh || !program) return;
  resize();
  gl.viewport(0, 0, canvas.width, canvas.height);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  var w = canvas.width, h = canvas.height, short = Math.min(w, h);
  var dist = mesh.radius * 2.8 + 1e-3;
  var half = mesh.radius / Math.sqrt(dist * dist - mesh.radius * mesh.radius);
  var fit = (short / 2 - 0.06 * short) / half * pose.zoom;
  gl.uniform1f(uni.u_sinYaw, Math.sin(pose.yaw));
  gl.uniform1f(uni.u_cosYaw, Math.cos(pose.yaw));
  gl.uniform1f(uni.u_sinPitch, Math.sin(pose.pitch));
  gl.uniform1f(uni.u_cosPitch, Math.cos(pose.pitch));
  gl.uniform1f(uni.u_fit, fit);
  gl.uniform1f(uni.u_cx, w / 2 + pose.pan[0] * short);
  gl.uniform1f(uni.u_cy, h / 2 + pose.pan[1] * short);
  gl.uniform1f(uni.u_dist, dist);
  gl.uniform1f(uni.u_radius, mesh.radius);
  gl.uniform1f(uni.u_w, w);
  gl.uniform1f(uni.u_h, h);
  var aPos = gl.getAttribLocation(program, 'a_pos');
  gl.bindBuffer(gl.ARRAY_BUFFER, vboPos);
  gl.enableVertexAttribArray(aPos);
  gl.vertexAttribPointer(aPos, 3, gl.FLOAT, false, 0, 0);
  var aNrm = gl.getAttribLocation(program, 'a_nrm');
  gl.bindBuffer(gl.ARRAY_BUFFER, vboNrm);
  gl.enableVertexAttribArray(aNrm);
  gl.vertexAttribPointer(aNrm, 3, gl.FLOAT, false, 0, 0);
  gl.drawArrays(gl.TRIANGLES, 0, mesh.count * 3);
  needsDraw = false;
}

function frame() {
  if (needsDraw) draw();
  requestAnimationFrame(frame);
}

var drag = null, lastDown = null;
canvas.addEventListener('pointerdown', function (e) {
  if (e.button !== 0) return;
  var now = Date.now();
  if (lastDown && now - lastDown.at < 400 && Math.abs(e.clientX - lastDown.x) < 6 && Math.abs(e.clientY - lastDown.y) < 6) {
    lastDown = null;
    pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: 1, pan: [0, 0] };
    needsDraw = true;
    return;
  }
  lastDown = { at: now, x: e.clientX, y: e.clientY };
  drag = { mode: (e.metaKey || e.ctrlKey) ? 'pan' : 'turn', x: e.clientX, y: e.clientY };
  canvas.classList.add('dragging');
  canvas.setPointerCapture(e.pointerId);
});
canvas.addEventListener('pointermove', function (e) {
  if (!drag) return;
  var dx = e.clientX - drag.x, dy = e.clientY - drag.y;
  drag.x = e.clientX; drag.y = e.clientY;
  if (drag.mode === 'turn') {
    pose.yaw += dx * 0.008;
    pose.pitch = Math.max(-1.5, Math.min(1.5, pose.pitch - dy * 0.008));
  } else {
    var short = Math.max(1, Math.min(canvas.clientWidth, canvas.clientHeight));
    pose.pan[0] += dx / short;
    pose.pan[1] += dy / short;
  }
  needsDraw = true;
});
function endDrag() { drag = null; canvas.classList.remove('dragging'); }
canvas.addEventListener('pointerup', endDrag);
canvas.addEventListener('pointercancel', endDrag);
canvas.addEventListener('wheel', function (e) {
  e.preventDefault();
  if (e.deltaY === 0) return;
  pose.zoom = Math.max(0.2, Math.min(40, pose.zoom * Math.exp(-e.deltaY * 0.002)));
  needsDraw = true;
}, { passive: false });
window.addEventListener('resize', function () { needsDraw = true; });
window.addEventListener('keydown', function (e) {
  if (e.key === 'r' || e.key === 'R' || e.key === 'Escape') {
    pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: 1, pan: [0, 0] };
    needsDraw = true;
  }
});

// Chunked mesh transfer from the plugin: mesh-begin, mesh-chunk (base64), mesh-end.
var chunks = null;
window.addEventListener('opencode:message', function (e) {
  var p = e.detail;
  if (!p || !p.type) return;
  if (p.type === 'mesh-begin') {
    chunks = { kind: p.kind, total: p.total, parts: new Array(p.total), got: 0 };
  } else if (p.type === 'mesh-chunk' && chunks) {
    chunks.parts[p.index] = p.data;
    if (++chunks.got === chunks.total) {
      try {
        var joined = chunks.parts.join('');
        var bytes = chunks.kind === 'ascii'
          ? new TextEncoder().encode(joined)
          : b64decode(joined);
        setMesh(parse(bytes, chunks.kind));
      } catch (err) {
        if (window.opencode) window.opencode.postMessage({ type: 'error', message: err && err.message ? err.message : 'parse failed' });
      }
      chunks = null;
    }
  }
});
function b64decode(b64) {
  var bin = atob(b64);
  var bytes = new Uint8Array(bin.length);
  for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

try {
  initGL();
  requestAnimationFrame(frame);
  if (window.opencode) window.opencode.postMessage({ type: 'ready' });
} catch (err) {
  msg.textContent = 'WebGL setup failed: ' + (err && err.message ? err.message : String(err));
  if (window.opencode) window.opencode.postMessage({ type: 'error', message: 'webgl: ' + (err && err.message ? err.message : String(err)) });
}
</script>
</body>
</html>
`;

// Yield to the draw loop so a long parse/render never blocks drawing for
// longer than the host's ~250 ms watchdog ("Stopped drawing ... without
// awaiting"). `task.wait(0)` resumes on the next frame.
async function yieldFrame() {
    await task.wait(0);
}

function cross(a, b) {
    return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
}
function dot(a, b) {
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}
function rotate(v, sinYaw, cosYaw, sinPitch, cosPitch) {
    const x1 = v[0] * cosYaw + v[2] * sinYaw;
    const z1 = -v[0] * sinYaw + v[2] * cosYaw;
    return [-x1, v[1] * cosPitch - z1 * sinPitch, v[1] * sinPitch + z1 * cosPitch];
}

// Z-up STL -> Y-up view, outward winding by signed volume, centered at bounding radius.
// `pos` holds 9 floats per triangle (three corners), `nrm` 3 floats per triangle.
async function finish(pos, nrm) {
    for (let i = 0; i < pos.length; i += 3) {
        const y = pos[i + 1];
        pos[i + 1] = pos[i + 2];
        pos[i + 2] = -y;
    }
    const min = [Infinity, Infinity, Infinity];
    const max = [-Infinity, -Infinity, -Infinity];
    let volume = 0;
    for (let t = 0; t < pos.length; t += 9) {
        for (let k = 0; k < 9; k++) {
            min[k % 3] = Math.min(min[k % 3], pos[t + k]);
            max[k % 3] = Math.max(max[k % 3], pos[t + k]);
        }
        const e1 = [pos[t + 3] - pos[t], pos[t + 4] - pos[t + 1], pos[t + 5] - pos[t + 2]];
        const e2 = [pos[t + 6] - pos[t], pos[t + 7] - pos[t + 1], pos[t + 8] - pos[t + 2]];
        volume += pos[t] * cross(e1, e2)[0];
    }
    if (volume < 0) {
        for (let t = 0; t < pos.length; t += 9) {
            for (let k = 0; k < 3; k++) {
                const tmp = pos[t + 3 + k];
                pos[t + 3 + k] = pos[t + 6 + k];
                pos[t + 6 + k] = tmp;
            }
        }
    }
    const center = [(min[0] + max[0]) / 2, (min[1] + max[1]) / 2, (min[2] + max[2]) / 2];
    let radius = 0;
    for (let t = 0; t < pos.length; t += 9) {
        if ((t / 9 & 0x7ff) === 0) await yieldFrame();
        for (let k = 0; k < 9; k++) pos[t + k] -= center[k % 3];
        const e1 = [pos[t + 3] - pos[t], pos[t + 4] - pos[t + 1], pos[t + 5] - pos[t + 2]];
        const e2 = [pos[t + 6] - pos[t], pos[t + 7] - pos[t + 1], pos[t + 8] - pos[t + 2]];
        const n = cross(e1, e2);
        const len = Math.hypot(n[0], n[1], n[2]);
        if (len > 1e-12) {
            nrm[t / 3] = n[0] / len;
            nrm[t / 3 + 1] = n[1] / len;
            nrm[t / 3 + 2] = n[2] / len;
        } else {
            nrm[t / 3] = nrm[t / 3 + 1] = nrm[t / 3 + 2] = 0;
        }
        for (let v = 0; v < 3; v++) {
            radius = Math.max(radius, Math.hypot(pos[t + v * 3], pos[t + v * 3 + 1], pos[t + v * 3 + 2]));
        }
    }
    return { pos, nrm, count: pos.length / 9, radius };
}

async function parseBinary(bytes) {
    if (bytes.length < 84) return null;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const count = view.getUint32(80, true);
    if (84 + count * 50 !== bytes.length) return null; // Not the binary layout: try ASCII.
    if (count > MAX_TRIANGLES) return { error: "too-large" };
    const pos = new Float32Array(count * 9);
    for (let i = 0; i < count; i++) {
        if ((i & 0x7ff) === 0) await yieldFrame();
        const off = 84 + i * 50;
        for (let j = 0; j < 9; j++) {
            const f = view.getFloat32(off + 12 + j * 4, true);
            if (!Number.isFinite(f)) return { error: "malformed" };
            pos[i * 9 + j] = f;
        }
    }
    return { mesh: await finish(pos, new Float32Array(count * 3)) };
}

// Lossy UTF-8 for vertex lines: ASCII passes through, multibyte sequences collapse to a
// space (vertex coordinates are ASCII; anything else is skipped by the parser anyway).
function decodeLossy(bytes) {
    let out = "";
    for (let i = 0; i < bytes.length; i++) {
        const b = bytes[i];
        if (b < 0x80) {
            out += String.fromCharCode(b);
        } else if ((b & 0xc0) !== 0x80) {
            out += " ";
        }
    }
    return out;
}

async function parseAscii(bytes) {
    // Growable flat storage: one chunk of 12,288 floats, appended to until full.
    const chunks = [];
    let chunk = new Float32Array(12288);
    let used = 0;
    const append = (x, y, z) => {
        if (used + 3 > chunk.length) {
            chunks.push(chunk);
            chunk = new Float32Array(12288);
            used = 0;
        }
        chunk[used] = x;
        chunk[used + 1] = y;
        chunk[used + 2] = z;
        used += 3;
    };
    const tris = []; // triangle starts in chunk space: vertex counts, for the cap check
    let filled = 0;
    let lines = 0;
    for (const raw of decodeLossy(bytes).split("\n")) {
        if ((++lines & 0x3ff) === 0) await yieldFrame();
        const line = raw.trim();
        if (line.slice(0, 6).toLowerCase() !== "vertex") continue;
        const nums = line.slice(6).trim().split(/\s+/);
        const vals = nums.slice(0, 3).map(Number);
        if (vals.length < 3 || !vals.every(Number.isFinite)) return { error: "malformed" };
        append(vals[0], vals[1], vals[2]);
        filled += 1;
        if (filled === 3) {
            filled = 0;
            if (++tris.length > MAX_TRIANGLES) return { error: "too-large" };
        }
    }
    if (tris.length === 0) return { error: "malformed" };
    const total = used + chunks.reduce((n, c) => n + c.length, 0);
    const pos = new Float32Array(total);
    let at = 0;
    for (const c of chunks) {
        pos.set(c, at);
        at += c.length;
    }
    pos.set(chunk.subarray(0, used), at);
    return { mesh: await finish(pos, new Float32Array(tris.length * 3)) };
}

async function parse(bytes) {
    const binary = await parseBinary(bytes);
    if (binary) return binary;
    return parseAscii(bytes);
}

function camera(radius, pose, w, h) {
    if (w < 2 || h < 2 || !Number.isFinite(radius) || radius <= 0) return null;
    const sinYaw = Math.sin(pose.yaw);
    const cosYaw = Math.cos(pose.yaw);
    const sinPitch = Math.sin(pose.pitch);
    const cosPitch = Math.cos(pose.pitch);
    const dist = radius * 2.8 + 1e-3;
    const half = radius / Math.sqrt(dist * dist - radius * radius);
    const short = Math.min(w, h);
    const fit = (short / 2 - 0.06 * short) / half * pose.zoom;
    return { sinYaw, cosYaw, sinPitch, cosPitch, dist, fit, cx: w / 2 + pose.pan[0] * short, cy: h / 2 + pose.pan[1] * short };
}

async function render(mesh, pose, w, h) {
    const rgba = new Uint8Array(w * h * 4);
    const cam = mesh && mesh.count && camera(mesh.radius, pose, w, h);
    if (!cam) return rgba;
    const zbuf = new Float32Array(w * h);
    const pos = mesh.pos;
    const nrm = mesh.nrm;
    const corner = (t, v) => {
        const r = rotate([pos[t + v * 3], pos[t + v * 3 + 1], pos[t + v * 3 + 2]], cam.sinYaw, cam.cosYaw, cam.sinPitch, cam.cosPitch);
        const inv = 1 / (cam.dist + r[2]);
        return [r[0] * inv * cam.fit + cam.cx, -r[1] * inv * cam.fit + cam.cy, inv];
    };
    for (let tri = 0; tri < mesh.count; tri++) {
        if ((tri & 0x3ff) === 0) await yieldFrame();
        const t = tri * 9;
        const [x0, y0, z0] = corner(t, 0);
        const [x1, y1, z1] = corner(t, 1);
        const [x2, y2, z2] = corner(t, 2);
        const area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        if (Math.abs(area) < 1e-9) continue;
        const invArea = 1 / area;
        const minX = Math.max(0, Math.floor(Math.min(x0, x1, x2)));
        const maxX = Math.min(w - 1, Math.ceil(Math.max(x0, x1, x2)));
        const minY = Math.max(0, Math.floor(Math.min(y0, y1, y2)));
        const maxY = Math.min(h - 1, Math.ceil(Math.max(y0, y1, y2)));
        if (minX > maxX || minY > maxY) continue;
        const n = rotate([nrm[tri * 3], nrm[tri * 3 + 1], nrm[tri * 3 + 2]], cam.sinYaw, cam.cosYaw, cam.sinPitch, cam.cosPitch);
        const light = AMBIENT + KEY_STRENGTH * Math.max(0, dot(n, KEY_LIGHT)) + FILL_STRENGTH * Math.max(0, dot(n, FILL_LIGHT));
        const shade = (c) => Math.min(255, Math.max(0, Math.round(Math.min(1, Math.max(0, c * light)) * 255)));
        const r = shade(BASE_COLOR[0]);
        const g = shade(BASE_COLOR[1]);
        const b = shade(BASE_COLOR[2]);
        // Edge-function barycentrics, advanced by a constant per pixel instead of
        // recomputed from scratch for every pixel.
        const a0 = y1 - y2, b0 = -(x1 - x2);
        const a1 = y2 - y0, b1 = -(x2 - x0);
        const a2 = y0 - y1, b2 = -(x0 - x1);
        for (let py = minY; py <= maxY; py++) {
            const cy = py + 0.5;
            const row = py * w;
            let e0 = (minX + 0.5 - x2) * a0 + (cy - y2) * b0;
            let e1 = (minX + 0.5 - x0) * a1 + (cy - y0) * b1;
            let e2 = (minX + 0.5 - x1) * a2 + (cy - y1) * b2;
            for (let px = minX; px <= maxX; px++) {
                const w0 = e0 * invArea;
                const w1 = e1 * invArea;
                const w2 = e2 * invArea;
                if (w0 >= 0 && w1 >= 0 && w2 >= 0) {
                    const invDepth = z0 * w0 + z1 * w1 + z2 * w2;
                    const idx = row + px;
                    if (invDepth > zbuf[idx]) {
                        zbuf[idx] = invDepth;
                        const o = idx * 4;
                        rgba[o] = r;
                        rgba[o + 1] = g;
                        rgba[o + 2] = b;
                        rgba[o + 3] = 255;
                    }
                }
                e0 += a0;
                e1 += a1;
                e2 += a2;
            }
        }
    }
    return rgba;
}

module.exports = plugin.defineWindow((ctx) => {
    const Workspace = ctx.GetService("Workspace");
    const Images = ctx.GetService("Images");
    const Embeds = ctx.GetService("Embeds");
    const Console = ctx.GetService("Console");
    const log = (...args) => { if (Console) Console.Log("[stl]", ...args); };
    const changed = ctx.CreateSignal();
    const files = {};

    function entryFor(path, directory) {
        const key = `${directory}:${path}`;
        return files[key] || (files[key] = {
            key, path, directory, status: "idle", mesh: null, surface: null,
            embedId: null, embedStatus: "idle", embedReady: false, embedSent: false,
            pendingBytes: null, pendingKind: null, embedFailed: false, stage: "starting",
            pose: { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: OPENING.zoom, pan: [0, 0] },
            drag: null, lastDown: null,
        });
    }

    // Renders are async (they yield), so coalesce: while one is in flight, pointer
    // events only mark the entry dirty; the in-flight render re-runs once with the
    // newest pose instead of queueing a stale frame per move. Drags render at draft
    // resolution; release (and scroll / reset) settle at full resolution.
    async function draw(entry, draft) {
        entry.rendering = true;
        const w = draft ? DRAFT_W : W;
        const h = draft ? DRAFT_H : H;
        const key = draft ? "draftSurface" : "surface";
        if (entry[key] == null) entry[key] = Images.CreateSurface(w, h);
        if (entry[key] != null && entry.mesh) {
            Images.UpdateRgba(entry[key], await render(entry.mesh, entry.pose, w, h), w, h);
            entry.activeSurface = entry[key];
        }
        entry.rendering = false;
        if (entry.dirty) {
            entry.dirty = false;
            draw(entry, entry.dirtyDraft);
        }
    }

    function requestDraw(entry, draft) {
        if (!entry.mesh) return;
        if (entry.rendering) {
            entry.dirty = true;
            entry.dirtyDraft = draft;
            return;
        }
        task.spawn(() => draw(entry, draft));
    }


    const B64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    function base64Chunk(bytes, start, end) {
        let out = "";
        for (let i = start; i < end; i += 3) {
            const b0 = bytes[i];
            const b1 = i + 1 < end ? bytes[i + 1] : 0;
            const b2 = i + 2 < end ? bytes[i + 2] : 0;
            out += B64_ALPHABET[b0 >> 2];
            out += B64_ALPHABET[((b0 & 3) << 4) | (b1 >> 4)];
            out += i + 1 < end ? B64_ALPHABET[((b1 & 15) << 2) | (b2 >> 6)] : "=";
            out += i + 2 < end ? B64_ALPHABET[b2 & 63] : "=";
        }
        return out;
    }

    async function sendMeshToEmbed(entry) {
        if (!entry.embedId || entry.embedSent || entry.pendingBytes == null) return;
        entry.embedSent = true;
        const CHUNK = 768 * 1024;
        const total = Math.max(1, Math.ceil(entry.pendingBytes.length / CHUNK));
        Embeds.PostMessage(entry.embedId, { type: "mesh-begin", kind: entry.pendingKind, total });
        for (let index = 0; index < total; index++) {
            const start = index * CHUNK;
            const end = Math.min(entry.pendingBytes.length, start + CHUNK);
            const data = entry.pendingKind === "ascii"
                ? new TextDecoder().decode(entry.pendingBytes.subarray(start, end))
                : base64Chunk(entry.pendingBytes, start, end);
            Embeds.PostMessage(entry.embedId, { type: "mesh-chunk", index, data });
            await yieldFrame();
        }
        Embeds.PostMessage(entry.embedId, { type: "mesh-end" });
        entry.pendingBytes = null;
    }

    function fallbackToCpu(entry, reason) {
        log("embed fallback:", reason, entry.path);
        entry.embedFailed = true;
        if (entry.embedId != null) Embeds.Close(entry.embedId);
        entry.embedId = null;
        entry.embedStatus = "failed";
        entry.status = "idle";
        changed.Fire();
    }

    function loadViaEmbed(entry) {
        if (entry.status === "loading" || entry.status === "ready" || entry.status === "error") return;
        entry.status = "loading";
        entry.stage = "reading file";
        changed.Fire();
        task.spawn(async () => {
            const bytes = await Workspace.ReadBytesAsync(entry.path);
            if (bytes == null) {
                entry.status = "error";
                entry.message = "Could not read this file.";
                changed.Fire();
                return;
            }
            const isBinary = bytes.length >= 84 && new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(80, true) * 50 + 84 === bytes.length;
            entry.pendingBytes = bytes;
            entry.pendingKind = isBinary ? "binary" : "ascii";
            log("read", entry.path, bytes.length, "bytes,", entry.pendingKind);
            if (entry.embedReady) {
                entry.stage = "sending mesh";
                await sendMeshToEmbed(entry);
                entry.status = "ready";
            } else if (entry.embedStatus === "idle") {
                entry.embedStatus = "creating";
                entry.stage = "creating WebGL embed";
                changed.Fire();
                try {
                    entry.embedId = await Embeds.CreateAsync({ html: VIEWER_HTML, title: "STL model", width: 960, height: 720 });
                } catch (err) {
                    entry.embedId = null;
                    fallbackToCpu(entry, "CreateAsync rejected: " + (err && err.message ? err.message : String(err)));
                    return;
                }
                if (entry.embedId == null) {
                    fallbackToCpu(entry, "CreateAsync returned null");
                    return;
                }
                log("embed created:", entry.embedId);
                entry.stage = "waiting for WebGL page";
                changed.Fire();
                // Wait for the embed tab to reach a terminal state instead of
                // guessing with a fixed timer: the CEF sidecar's first tab load
                // can take a while. Fall back to the CPU path on error /
                // unavailable / closed, or if the page never reports ready.
                const id = entry.embedId;
                task.spawn(async () => {
                    let lastState = "";
                    for (let i = 0; i < 120 && !entry.embedReady && entry.embedId === id; i++) {
                        await task.wait(0.5);
                        let state = null;
                        try { state = Embeds.State(id); } catch (err) { /* keep waiting */ }
                        if (state && state.status !== lastState) {
                            lastState = state.status;
                            log("embed state:", id, state.status, state.error || "");
                            if (state.status === "error" || state.status === "unavailable" || state.status === "closed") {
                                fallbackToCpu(entry, "embed state " + state.status + (state.error ? ": " + state.error : ""));
                                return;
                            }
                        }
                    }
                    if (!entry.embedReady && entry.embedId === id && entry.status === "loading") {
                        fallbackToCpu(entry, "WebGL page did not report ready within 60s (last state: " + lastState + ")");
                    }
                });
            }
            changed.Fire();
        });
    }

    if (Embeds) {
        Embeds.Message.Connect((embedId, payload) => {
            const entry = Object.values(files).find((e) => e.embedId === embedId);
            if (!entry || !payload || typeof payload !== "object") return;
            if (payload.type === "ready") {
                log("embed ready:", embedId);
                entry.embedReady = true;
                entry.embedStatus = "ready";
                task.spawn(async () => {
                    await sendMeshToEmbed(entry);
                    if (entry.status === "loading") {
                        entry.status = "ready";
                        changed.Fire();
                    }
                });
            } else if (payload.type === "error") {
                log("embed error:", embedId, payload.message);
                entry.status = "error";
                entry.embedStatus = "error";
                entry.message = payload.message === "too-large"
                    ? "This STL has too many triangles to preview."
                    : "This file is not a readable STL mesh.";
                changed.Fire();
            }
        });
    }

    function load(entry) {
        if (Embeds && !entry.embedFailed && Embeds.Available()) {
            loadViaEmbed(entry);
            return;
        }
        // Errors are sticky too: re-reading on every render would loop parse and
        // only surface the message after a redraw.
        if (entry.status === "loading" || entry.status === "ready" || entry.status === "error") return;
        entry.status = "loading";
        entry.stage = "parsing (CPU fallback)";
        changed.Fire();
        task.spawn(async () => {
            const bytes = await Workspace.ReadBytesAsync(entry.path);
            if (bytes == null) {
                entry.status = "error";
                entry.message = "Could not read this file.";
            } else {
                const parsed = await parse(bytes);
                if (parsed.error) {
                    entry.status = "error";
                    entry.message = parsed.error === "too-large"
                        ? "This STL has too many triangles to preview."
                        : "This file is not a readable STL mesh.";
                } else {
                    entry.mesh = parsed.mesh;
                    entry.status = "ready";
                    entry.pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: OPENING.zoom, pan: [0, 0] };
                    await draw(entry, false);
                }
            }
            changed.Fire();
        });
    }

    ctx.AddFileViewer({
        id: "stl",
        title: "STL model",
        extensions: ["stl"],
        render(_view, props) {
            const entry = entryFor(props.path, props.directory);
            load(entry);
            if (entry.embedId != null) {
                if (entry.status === "error") {
                    return ui.col({ w: "full", h: "full", center: true }, [ui.text(entry.message)]);
                }
                return ui.embed({ embed: entry.embedId, w: "full", h: "full" });
            }
            if (entry.status === "error") {
                return ui.col({ w: "full", h: "full", center: true }, [ui.text(entry.message)]);
            }
            if (entry.status !== "ready" || entry.activeSurface == null) {
                return ui.col({ w: "full", h: "full", center: true }, [ui.text("Loading STL… (" + entry.stage + ")")]);
            }
            return ui.surface({
                image: entry.activeSurface,
                w: "full",
                h: "full",
                fit: "contain",
                onPointerDown(e) {
                    if (e.button !== "left") return;
                    const now = Date.now();
                    if (entry.lastDown && now - entry.lastDown.at < 400
                        && Math.abs(e.x - entry.lastDown.x) < 6 && Math.abs(e.y - entry.lastDown.y) < 6) {
                        entry.lastDown = null;
                        entry.pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: OPENING.zoom, pan: [0, 0] };
                        requestDraw(entry, false);
                        return;
                    }
                    entry.lastDown = { at: now, x: e.x, y: e.y };
                    entry.drag = { mode: e.mod ? "pan" : "turn", x: e.x, y: e.y };
                },
                onPointerMove(e) {
                    if (!entry.drag) return;
                    const dx = e.x - entry.drag.x;
                    const dy = e.y - entry.drag.y;
                    entry.drag.x = e.x;
                    entry.drag.y = e.y;
                    if (entry.drag.mode === "turn") {
                        entry.pose.yaw += dx * ROTATE_SENSITIVITY;
                        entry.pose.pitch = Math.max(-PITCH_LIMIT, Math.min(PITCH_LIMIT, entry.pose.pitch - dy * ROTATE_SENSITIVITY));
                    } else {
                        const short = Math.max(1, Math.min(e.width, e.height));
                        entry.pose.pan[0] += dx / short;
                        entry.pose.pan[1] += dy / short;
                    }
                    requestDraw(entry, true);
                },
                onPointerUp() {
                    entry.drag = null;
                    requestDraw(entry, false);
                },
                onScroll(e) {
                    if (e.dy === 0) return;
                    entry.pose.zoom = Math.max(ZOOM_MIN, Math.min(ZOOM_MAX, entry.pose.zoom * Math.exp(-e.dy * 0.002)));
                    requestDraw(entry, false);
                },
                onKeyDown(e) {
                    if (e.key === "r" || e.key === "R" || e.key === "Escape") {
                        entry.pose = { yaw: OPENING.yaw, pitch: OPENING.pitch, zoom: OPENING.zoom, pan: [0, 0] };
                        requestDraw(entry, false);
                    }
                },
            });
        },
    });

    ctx.Disposing.Connect(() => {
        for (const entry of Object.values(files)) {
            if (entry.surface != null) Images.Release(entry.surface);
            if (entry.draftSurface != null) Images.Release(entry.draftSurface);
            if (entry.embedId != null && Embeds) Embeds.Close(entry.embedId);
        }
    });
});
