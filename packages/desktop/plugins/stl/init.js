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
    const changed = ctx.CreateSignal();
    const files = {};

    function entryFor(path, directory) {
        const key = `${directory}:${path}`;
        return files[key] || (files[key] = {
            key, path, directory, status: "idle", mesh: null, surface: null,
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

    function load(entry) {
        // Errors are sticky too: re-reading on every render would loop parse and
        // only surface the message after a redraw.
        if (entry.status === "loading" || entry.status === "ready" || entry.status === "error") return;
        entry.status = "loading";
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
            if (entry.status === "error") {
                return ui.col({ w: "full", h: "full", center: true }, [ui.text(entry.message)]);
            }
            if (entry.status !== "ready" || entry.activeSurface == null) {
                return ui.col({ w: "full", h: "full", center: true }, [ui.text("Loading STL…")]);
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
        }
    });
});
