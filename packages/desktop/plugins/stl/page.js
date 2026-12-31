// The WebGL page an embed runs (desktop only). No external dependencies: the mesh arrives in
// base64 chunks over `Embeds.PostMessage` and is drawn with raw WebGL1.
//
// `String.raw` keeps the page's own escapes (`'\n'`, `/\s+/`) as written; in a plain template
// they are evaluated here and the page's script no longer parses. No backticks or `${` in it.
//
// The host installs `window.opencode` only after this document has loaded, so the page never
// speaks first: it answers `hello` with `ready` (or `unsupported`) and `mesh-end` with `loaded`
// (or `error`).
module.exports = String.raw`<!DOCTYPE html>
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
var glError = null;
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
  'uniform float u_fit, u_panX, u_panY, u_dist, u_radius, u_w, u_h;',
  'varying vec3 v_nrm;',
  'void main() {',
  '  float x1 = a_pos.x * u_cosYaw + a_pos.z * u_sinYaw;',
  '  float z1 = -a_pos.x * u_sinYaw + a_pos.z * u_cosYaw;',
  '  vec3 r = vec3(-x1, a_pos.y * u_cosPitch - z1 * u_sinPitch, a_pos.y * u_sinPitch + z1 * u_cosPitch);',
  '  float d = u_dist + r.z;',
  // A true perspective divide (w = d), with near and far just outside the bounding sphere.
  '  float n = u_dist - u_radius * 1.01;',
  '  float f = u_dist + u_radius * 1.01;',
  '  gl_Position = vec4(r.x * u_fit / (u_w * 0.5) + u_panX * d, r.y * u_fit / (u_h * 0.5) + u_panY * d, (d * (f + n) - 2.0 * f * n) / (f - n), d);',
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
  var names = ['u_sinYaw', 'u_cosYaw', 'u_sinPitch', 'u_cosPitch', 'u_fit', 'u_panX', 'u_panY', 'u_dist', 'u_radius', 'u_w', 'u_h'];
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
  return { pos: pos, nrm: nrm, count: count, radius: Math.max(radius, 1e-6) };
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

function parse(bytes) {
  var m = parseBinary(bytes);
  if (m) return m;
  return parseAscii(new TextDecoder().decode(bytes));
}

// WebGL reads a normal per corner, so each face's is repeated for its three: signed bytes,
// padded to 4 for alignment.
function cornerNormals(nrm) {
  var out = new Int8Array(nrm.length * 4);
  for (var i = 0, o = 0; i < nrm.length; i += 3) {
    for (var v = 0; v < 3; v++, o += 4) {
      out[o] = Math.round(nrm[i] * 127);
      out[o + 1] = Math.round(nrm[i + 1] * 127);
      out[o + 2] = Math.round(nrm[i + 2] * 127);
    }
  }
  return out;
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
  gl.bufferData(gl.ARRAY_BUFFER, cornerNormals(mesh.nrm), gl.STATIC_DRAW);
  mesh.pos = mesh.nrm = null; // the GPU has them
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
  // Pan is a share of the short side with y down; clip space spans 2 with y up.
  gl.uniform1f(uni.u_panX, pose.pan[0] * short * 2 / w);
  gl.uniform1f(uni.u_panY, -pose.pan[1] * short * 2 / h);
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
  gl.vertexAttribPointer(aNrm, 3, gl.BYTE, true, 4, 0);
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

function post(payload) { if (window.opencode) window.opencode.postMessage(payload); }

// mesh-begin (byte length), mesh-chunk (offset, base64) in any number, mesh-end.
var incoming = null;
window.addEventListener('opencode:message', function (e) {
  var p = e.detail;
  if (!p || !p.type) return;
  if (p.type === 'hello') {
    post(glError ? { type: 'unsupported', message: glError } : { type: 'ready' });
  } else if (p.type === 'mesh-begin') {
    incoming = { bytes: new Uint8Array(p.length), got: 0 };
  } else if (p.type === 'mesh-chunk' && incoming) {
    var bin = atob(p.data);
    for (var i = 0; i < bin.length; i++) incoming.bytes[p.offset + i] = bin.charCodeAt(i);
    incoming.got += bin.length;
  } else if (p.type === 'mesh-end' && incoming) {
    var done = incoming;
    incoming = null;
    if (done.got !== done.bytes.length) { post({ type: 'unsupported', message: 'the mesh arrived incomplete' }); return; }
    var parsed;
    try {
      parsed = parse(done.bytes);
    } catch (err) {
      post({ type: 'error', reason: err && err.message === 'too-large' ? 'too-large' : 'malformed' });
      return;
    }
    setMesh(parsed);
    post({ type: 'loaded' });
  }
});

try {
  if (!gl) throw new Error('WebGL is not available');
  initGL();
  requestAnimationFrame(frame);
} catch (err) {
  glError = err && err.message ? err.message : String(err);
}
</script>
</body>
</html>
`;
