import { expect } from "bun:test"
import path from "path"
import fs from "fs/promises"
import { eq } from "drizzle-orm"
import { Effect, Exit, Fiber, Stream, Tracer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Project } from "@opencode/core/project"
import { ProjectIcon } from "@opencode/core/project/icon"
import { ProjectSchema } from "@opencode/core/project/schema"
import { ProjectTable } from "@opencode/core/project/sql"
import { WorktreeTable } from "@opencode/core/worktree/sql"
import photon from "@silvia-odwyer/photon-node"
import { Database } from "@opencode/core/database/database"
import { KV } from "@opencode/core/kv"
import { Bus } from "@opencode/core/bus"
import { AbsolutePath } from "@opencode/core/schema"
import { FSUtil } from "@opencode/util/fs-util"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Project.node, Database.node, KV.node, Bus.node, FSUtil.node])),
)
const svg = '<svg xmlns="http://www.w3.org/2000/svg"/>'
const url = `data:image/svg+xml;base64,${Buffer.from(svg).toString("base64")}`

for (const kind of ["ranked appiconset", "escaping symlink", "oversized file"] as const) {
  it.live(`discovers the expected icon with a ${kind}`, () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const root = path.join(tmp.path, "project")
      const filesystem = yield* FSUtil.Service
      const db = (yield* Database.Service).db
      const id = Project.ID.make("icons")
      yield* Effect.promise(() => Bun.write(path.join(root, "public/favicon.svg"), svg))
      if (kind === "ranked appiconset") {
        yield* Effect.promise(() => Bun.write(path.join(root, "Assets.xcassets/AppIcon.appiconset/000.png"), "other"))
        yield* Effect.promise(() =>
          Bun.write(path.join(root, "Assets.xcassets/AppIcon.appiconset/icon256.svg"), svg + " "),
        )
      }
      if (kind === "escaping symlink") {
        yield* Effect.promise(() => Bun.write(path.join(tmp.path, "outside.svg"), "outside"))
        yield* Effect.promise(() => fs.mkdir(path.join(root, "assets")))
        yield* Effect.promise(() =>
          fs.symlink(path.join(tmp.path, "outside.svg"), path.join(root, "assets/app-icon.svg")),
        )
      }
      if (kind === "oversized file")
        yield* Effect.promise(() => Bun.write(path.join(root, "assets/app-icon.svg"), "x".repeat(64 * 1024 + 1)))
      yield* db
        .insert(ProjectTable)
        .values({ id, worktree: AbsolutePath.make(root), sandboxes: [] })
        .run()
      const row = yield* ProjectIcon.refresh(filesystem, db, id)
      expect(row?.icon_url).toBe(
        kind === "ranked appiconset" ? `data:image/svg+xml;base64,${Buffer.from(svg + " ").toString("base64")}` : url,
      )
    }),
  )
}

it.live("resolves in the background, preserves overrides, and only writes changed content", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const project = yield* Project.Service
    const bus = yield* Bus.Service
    const filesystem = yield* FSUtil.Service
    const db = (yield* Database.Service).db
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "favicon.svg"), svg))
    const updated = yield* bus
      .subscribe(ProjectSchema.Event.Updated)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))
    const resolved = yield* project.resolve(AbsolutePath.make(tmp.path))
    expect((yield* Fiber.join(updated))[0]?.data.icon?.url).toBe(url)
    yield* project.update({ projectID: resolved.id, icon: { override: "my-icon", color: "blue" } })
    const before = (yield* project.list())[0]
    expect(yield* ProjectIcon.refresh(filesystem, db, resolved.id)).toBeUndefined()
    expect((yield* project.list())[0]).toEqual(before)
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "favicon.svg"), svg + " "))
    const changed = yield* ProjectIcon.refresh(filesystem, db, resolved.id)
    expect(changed?.icon_url).not.toBe(url)
    expect(changed).toMatchObject({ icon_url_override: "my-icon", icon_color: "blue" })
  }),
)

for (const fixture of [
  { name: "root Composer SVG", file: "AppIcon.icon/Assets/logo.svg", manifest: "AppIcon.icon/icon.json" },
  { name: "app Composer PNG", file: "app/AppIcon.icon/Assets/logo.png", manifest: "app/AppIcon.icon/icon.json" },
  {
    name: "assets Composer SVG",
    file: "assets/AppIcon.icon/Assets/logo.svg",
    manifest: "assets/AppIcon.icon/icon.json",
  },
  { name: "direct-child Xcode catalog", file: "OpenCode/Assets.xcassets/AppIcon.appiconset/icon128.svg" },
  { name: "Windows nearest usable size", file: "resources/windows/icon-96.png" },
  { name: "Scrawl oversized flat icon", file: "site/public/icon.svg" },
]) {
  it.live(`discovers ${fixture.name} without a database`, () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filesystem = yield* FSUtil.Service
      yield* Effect.promise(() =>
        Bun.write(
          path.join(tmp.path, fixture.file),
          fixture.file.endsWith(".png")
            ? Buffer.from(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWZkAAAAASUVORK5CYII=",
                "base64",
              )
            : svg,
        ),
      )
      if (fixture.manifest)
        yield* Effect.promise(() =>
          Bun.write(
            path.join(tmp.path, fixture.manifest),
            JSON.stringify({
              groups: [{ layers: [{ "image-name": path.basename(fixture.file) }] }],
            }),
          ),
        )
      if (fixture.name === "Windows nearest usable size") {
        yield* Effect.promise(() => Bun.write(path.join(tmp.path, "resources/windows/icon-128.png"), "x".repeat(65537)))
        yield* Effect.promise(() => Bun.write(path.join(tmp.path, "resources/windows/icon-32.png"), "other"))
      }
      if (fixture.name === "Scrawl oversized flat icon")
        yield* Effect.promise(() => Bun.write(path.join(tmp.path, "assets/app-icon.png"), "x".repeat(65537)))
      expect((yield* ProjectIcon.discover(filesystem, tmp.path))?.path.split(path.sep).join("/")).toBe(fixture.file)
    }),
  )
}

it.live("Composer backgrounds stay inert and malformed, oversized or escaping manifests fall through", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const manifest = path.join(tmp.path, "AppIcon.icon/icon.json")
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "AppIcon.icon/Assets/logo.svg"), svg))
    for (const fill of [
      { solid: "display-p3:0.075,0.063,0.063,1" },
      { "linear-gradient": ["gray:0.2,1", "srgb:0,0,0,1"] },
    ]) {
      yield* Effect.promise(() =>
        Bun.write(manifest, JSON.stringify({ fill, groups: [{ layers: [{ "image-name": "logo.svg" }] }] })),
      )
      const icon = yield* ProjectIcon.discover(filesystem, tmp.path)
      if (!icon) throw new Error("Expected Composer icon")
      const markup = Buffer.from(icon.url.slice(icon.url.indexOf(",") + 1), "base64").toString()
      expect(markup).toContain(`<image width="128" height="128" href="${url}"`)
      expect(markup).toContain("<rect")
      expect(icon.url.length).toBeLessThanOrEqual(65536)
    }
    for (const content of [
      "{",
      "x".repeat(65537),
      JSON.stringify({ groups: [{ layers: [{ "image-name": "missing.svg" }] }] }),
    ]) {
      yield* Effect.promise(() => Bun.write(manifest, content))
      expect(yield* ProjectIcon.discover(filesystem, tmp.path)).toBeUndefined()
    }
    const outside = yield* tmpdirScoped()
    yield* Effect.promise(() =>
      Bun.write(
        path.join(outside.path, "icon.json"),
        JSON.stringify({ groups: [{ layers: [{ "image-name": "logo.svg" }] }] }),
      ),
    )
    yield* Effect.promise(() => fs.rm(manifest))
    yield* Effect.promise(() => fs.symlink(path.join(outside.path, "icon.json"), manifest))
    expect(yield* ProjectIcon.discover(filesystem, tmp.path)).toBeUndefined()
  }),
)

it.live("returns undefined without recording span failures when the directory is missing", () => {
  const spans: Tracer.NativeSpan[] = []
  const tracer = Tracer.make({
    span(options) {
      const span = new Tracer.NativeSpan(options)
      spans.push(span)
      return span
    },
  })
  return Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const missing = path.join(tmp.path, "missing")
    const filesystem = yield* FSUtil.Service
    const db = (yield* Database.Service).db
    const id = Project.ID.make("missing-icons")
    yield* db
      .insert(ProjectTable)
      .values({ id, worktree: AbsolutePath.make(missing), sandboxes: [] })
      .run()

    expect(yield* ProjectIcon.refresh(filesystem, db, id)).toBeUndefined()

    const iconSpans = spans.filter((span) => span.name.startsWith("ProjectIcon."))
    expect(iconSpans.map((span) => span.name)).toEqual(["ProjectIcon.refresh", "ProjectIcon.discover"])
    for (const span of iconSpans) {
      expect(span.status._tag === "Ended" && Exit.isSuccess(span.status.exit)).toBe(true)
    }
  }).pipe(Effect.provideService(Tracer.Tracer, tracer))
})

const tinyPng = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWZkAAAAASUVORK5CYII=",
  "base64",
)

function makePng(width: number, height: number, transparent = false) {
  const pixels = new Uint8Array(width * height * 4)
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = (y * width + x) * 4
      pixels[i] = (x * 13 + y * 7 + (x ^ y) * 3) & 255
      pixels[i + 1] = (x * 5 + y * 17 + (x & y) * 11) & 255
      pixels[i + 2] = (x * 19 + y * 3 + (x | y) * 7) & 255
      pixels[i + 3] = transparent && x < width / 2 ? 0 : 255
    }
  }
  const img = new photon.PhotonImage(pixels, width, height)
  const out = Buffer.from(img.get_bytes())
  img.free()
  return out
}

function makeIcns(chunks: ReadonlyArray<{ readonly tag: string; readonly data: Buffer }>) {
  const total = 8 + chunks.reduce((sum, chunk) => sum + 8 + chunk.data.byteLength, 0)
  const out = Buffer.alloc(total)
  out.write("icns", 0, "ascii")
  out.writeUInt32BE(total, 4)
  let offset = 8
  for (const chunk of chunks) {
    out.write(chunk.tag, offset, "ascii")
    out.writeUInt32BE(8 + chunk.data.byteLength, offset + 4)
    chunk.data.copy(out, offset + 8)
    offset += 8 + chunk.data.byteLength
  }
  return out
}

function decodeSvgDataUrl(dataUrl: string) {
  expect(dataUrl.startsWith("data:image/svg+xml;base64,")).toBe(true)
  return Buffer.from(dataUrl.slice(dataUrl.indexOf(",") + 1), "base64").toString("utf8")
}

it.live("Composer SVG omits rx rounding and composites multi-layer bundles in painter's order", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const frontSvg = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="1"/></svg>'
    const backSvg = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="2" height="2"/></svg>'
    const hiddenSvg = '<svg xmlns="http://www.w3.org/2000/svg"><line x2="1"/></svg>'
    const bundle = path.join(tmp.path, "AppIcon.icon")
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/front.svg"), frontSvg))
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/back.svg"), backSvg))
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/hidden.svg"), hiddenSvg))
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/raster.png"), tinyPng))
    yield* Effect.promise(() =>
      Bun.write(
        path.join(bundle, "icon.json"),
        JSON.stringify({
          "fill-specializations": [
            {
              value: {
                "linear-gradient": ["display-p3:0.2,0.3,0.4,1", "srgb:0.05,0.05,0.05,1"],
                orientation: { start: { x: 0.25, y: 0 }, stop: { x: 0.75, y: 1 } },
              },
            },
            { appearance: "dark", value: { solid: "gray:0,1" } },
          ],
          groups: [
            {
              hidden: true,
              layers: [{ "image-name": "hidden.svg" }],
            },
            {
              layers: [
                {
                  "image-name-specializations": [{ value: "front.svg" }, { appearance: "tinted", value: "hidden.svg" }],
                  fill: { solid: "srgb:1,0.5,0,1" },
                  position: { scale: 0.5, "translation-in-points": [64, -32] },
                },
                { "image-name": "hidden.svg", hidden: true },
              ],
            },
            {
              layers: [
                { "image-name": "raster.png" },
                {
                  "image-name": "back.svg",
                  fill: {
                    "linear-gradient": ["display-p3:0.2,0.5,1.1,1", "extended-srgb:0,0.4,1,1"],
                  },
                },
              ],
            },
          ],
        }),
      ),
    )

    const icon = yield* ProjectIcon.discover(filesystem, tmp.path)
    if (!icon) throw new Error("Expected multi-layer Composer icon")
    expect(icon.path.split(path.sep).join("/")).toBe("AppIcon.icon/Assets/front.svg")
    const markup = decodeSvgDataUrl(icon.url)
    expect(markup).not.toContain('rx="28"')
    expect(markup).not.toContain("rx=")
    expect(markup).toContain('<rect width="128" height="128" fill="url(#bg)"/>')
    expect(markup).toContain('x1="0.25" y1="0" x2="0.75" y2="1"')
    expect(markup).toContain("color(display-p3 0.2 0.3 0.4 / 1)")
    // Extended display-p3 > 1 clamps cleanly to 1.
    expect(markup).toContain("color(display-p3 0.2 0.5 1 / 1)")
    expect(markup).toContain("color(srgb 1 0.5 0 / 1)")
    // Scale 0.5 on 128 canvas = 64x64, centered at (32, 32) shifted by (64/8, -32/8) = (40, 28).
    expect(markup).toContain('x="40" y="28" width="64" height="64"')
    const hiddenB64 = Buffer.from(hiddenSvg).toString("base64")
    expect(markup).not.toContain(hiddenB64)
    // Back-to-front painter's order: back.svg (m0) -> raster.png -> front.svg (m2).
    const body = markup.slice(markup.indexOf("</defs>") + "</defs>".length)
    const backIdx = body.indexOf('mask="url(#m0)"')
    const rasterIdx = body.indexOf("data:image/png;base64,")
    const frontIdx = body.indexOf('mask="url(#m2)"')
    expect(backIdx).toBeGreaterThan(-1)
    expect(rasterIdx).toBeGreaterThan(backIdx)
    expect(frontIdx).toBeGreaterThan(rasterIdx)
  }),
)

it.live("Composer rejects asset symlink escaping the bundle and falls back on incomplete layers", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "secret.svg"), svg))
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "public/favicon.svg"), svg))
    yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, "AppIcon.icon/Assets"), { recursive: true }))
    yield* Effect.promise(() =>
      fs.symlink(path.join(tmp.path, "secret.svg"), path.join(tmp.path, "AppIcon.icon/Assets/escape.svg")),
    )
    yield* Effect.promise(() =>
      Bun.write(
        path.join(tmp.path, "AppIcon.icon/icon.json"),
        JSON.stringify({ groups: [{ layers: [{ "image-name": "escape.svg" }] }] }),
      ),
    )
    expect((yield* ProjectIcon.discover(filesystem, tmp.path))?.path.split(path.sep).join("/")).toBe(
      "public/favicon.svg",
    )

    // Missing foreground layer must reject the entire bundle rather than returning only a background glow.
    yield* Effect.promise(() => fs.rm(path.join(tmp.path, "AppIcon.icon/Assets/escape.svg")))
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "AppIcon.icon/Assets/glow.svg"), svg))
    yield* Effect.promise(() =>
      Bun.write(
        path.join(tmp.path, "AppIcon.icon/icon.json"),
        JSON.stringify({
          groups: [{ layers: [{ "image-name": "missing.png" }] }, { layers: [{ "image-name": "glow.svg" }] }],
        }),
      ),
    )
    expect((yield* ProjectIcon.discover(filesystem, tmp.path))?.path.split(path.sep).join("/")).toBe(
      "public/favicon.svg",
    )
  }),
)

it.live("extracts embedded PNG chunks from .icns and ignores JP2, PackBits, and corrupt containers", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const png16 = makePng(16, 16)
    const png32 = makePng(32, 32)
    const jp2 = Buffer.from([0x00, 0x00, 0x00, 0x0c, 0x6a, 0x50, 0x20, 0x20, 0x0d, 0x0a, 0x87, 0x0a])
    const argb = Buffer.from("ARGBpackbitsdata", "ascii")
    const icnsPath = path.join(tmp.path, "packaging/icon.icns")
    yield* Effect.promise(() =>
      Bun.write(
        icnsPath,
        makeIcns([
          { tag: "ic04", data: argb },
          { tag: "ic12", data: png16 },
          { tag: "ic08", data: jp2 },
          { tag: "ic07", data: png32 },
        ]),
      ),
    )
    const picked = yield* ProjectIcon.discover(filesystem, tmp.path)
    expect(picked?.path.split(path.sep).join("/")).toBe("packaging/icon.icns")
    expect(picked?.url).toBe(`data:image/png;base64,${png32.toString("base64")}`)

    // Rejects bad magic, truncated header, zero-length chunk, and out-of-bounds chunk without hanging.
    const zeroLenChunk = Buffer.from([0x69, 0x63, 0x6e, 0x73, 0, 0, 0, 16, 0x69, 0x63, 0x30, 0x37, 0, 0, 0, 0])
    const oobChunk = Buffer.from([0x69, 0x63, 0x6e, 0x73, 0, 0, 0, 16, 0x69, 0x63, 0x30, 0x37, 0, 0, 0x0f, 0xff])
    for (const bad of [Buffer.from("nope"), Buffer.from("icns\0\0\0\x04"), zeroLenChunk, oobChunk]) {
      yield* Effect.promise(() => Bun.write(icnsPath, bad))
      expect(yield* ProjectIcon.discover(filesystem, tmp.path)).toBeUndefined()
    }
  }),
)

it.live("downsamples oversized PNG files and Composer raster layers under the 64 KB data URL budget", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const largePng = makePng(400, 400, true)
    expect(largePng.byteLength).toBeGreaterThan(50 * 1024)

    // Standalone oversized PNG
    const flatDir = path.join(tmp.path, "flat")
    yield* Effect.promise(() => Bun.write(path.join(flatDir, "assets/app-icon.png"), largePng))
    const flat = yield* ProjectIcon.discover(filesystem, flatDir)
    if (!flat) throw new Error("Expected downsampled standalone PNG")
    expect(flat.path.split(path.sep).join("/")).toBe("assets/app-icon.png")
    expect(flat.url.startsWith("data:image/png;base64,")).toBe(true)
    expect(flat.url.length).toBeLessThanOrEqual(64 * 1024)

    // Oversized transparent PNG layer inside a Composer bundle over a solid backdrop
    const composerDir = path.join(tmp.path, "composer")
    yield* Effect.promise(() => Bun.write(path.join(composerDir, "AppIcon.icon/Assets/layer.png"), largePng))
    yield* Effect.promise(() =>
      Bun.write(
        path.join(composerDir, "AppIcon.icon/icon.json"),
        JSON.stringify({
          fill: { solid: "display-p3:0.1,0.1,0.12,1" },
          groups: [{ layers: [{ "image-name": "layer.png", position: { scale: 2.56 } }] }],
        }),
      ),
    )
    const composed = yield* ProjectIcon.discover(filesystem, composerDir)
    if (!composed) throw new Error("Expected downsampled Composer raster icon")
    expect(composed.url.length).toBeLessThanOrEqual(64 * 1024)
    const markup = decodeSvgDataUrl(composed.url)
    expect(markup).toContain("color(display-p3 0.1 0.1 0.12 / 1)")
    expect(markup).toContain("data:image/png;base64,")
    expect(markup).not.toContain("rx=")
    // 400 * 2.56 * (128 / 1024) = 128 exact full-bleed computed from original dimensions before downsampling.
    expect(markup).toContain('<image width="128" height="128" href="data:image/png;base64,')
  }),
)

for (const fixture of [
  { name: "depth-4 apps desktop icns", file: "apps/desktop/assets/icon.icns", kind: "icns" as const },
  {
    name: "depth-4 crates packaging Composer",
    file: "crates/demo/packaging/AppIcon.icon/Assets/m.svg",
    manifest: "crates/demo/packaging/AppIcon.icon/icon.json",
  },
  { name: "app/public favicon", file: "app/public/favicon.svg" },
  { name: "public/icons logo", file: "public/icons/logo.svg" },
  { name: "site/art favicon", file: "site/art/favicon.svg" },
  { name: "website/public touch icon", file: "website/public/apple-touch-icon.png", kind: "png" as const },
  { name: "ios Composer bundle", file: "ios/AppIcon.icon/Assets/m.svg", manifest: "ios/AppIcon.icon/icon.json" },
  {
    name: "non-literal Composer bundle",
    file: "assets/Custom.icon/Assets/m.svg",
    manifest: "assets/Custom.icon/icon.json",
  },
  { name: "Electron build/icon.png fixed probe", file: "build/icon.png", kind: "png" as const },
]) {
  it.live(`discovers ${fixture.name}`, () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filesystem = yield* FSUtil.Service
      const payload =
        fixture.kind === "icns" ? makeIcns([{ tag: "ic07", data: tinyPng }]) : fixture.kind === "png" ? tinyPng : svg
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, fixture.file), payload))
      if (fixture.manifest) {
        yield* Effect.promise(() =>
          Bun.write(
            path.join(tmp.path, fixture.manifest),
            JSON.stringify({ groups: [{ layers: [{ "image-name": path.basename(fixture.file) }] }] }),
          ),
        )
      }
      expect((yield* ProjectIcon.discover(filesystem, tmp.path))?.path.split(path.sep).join("/")).toBe(fixture.file)
    }),
  )
}

it.live("does not take icons from nested repositories", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "app/public/favicon.svg"), svg))
    yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, "app/.git")))
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "worktree/.git"), "gitdir: elsewhere"))
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "worktree/favicon.svg"), svg))
    expect(yield* ProjectIcon.discover(filesystem, tmp.path)).toBeUndefined()

    // The project's own `.git` does not stop discovery.
    yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, ".git")))
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "site/favicon.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, tmp.path))?.path.split(path.sep).join("/")).toBe(
      "site/favicon.svg",
    )
  }),
)

it.live("ranks candidates globally by tier, depth, and repo-name match", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const repo = path.join(tmp.path, "acme")

    // Among depth-4 tier-0 candidates, repo-name match Acme.icon beats generic icon.icns.
    yield* Effect.promise(() =>
      Bun.write(path.join(repo, "apps/desktop/assets/icon.icns"), makeIcns([{ tag: "ic07", data: tinyPng }])),
    )
    yield* Effect.promise(() => Bun.write(path.join(repo, "apps/sketch/assets/Acme.icon/Assets/m.svg"), svg))
    yield* Effect.promise(() =>
      Bun.write(
        path.join(repo, "apps/sketch/assets/Acme.icon/icon.json"),
        JSON.stringify({ groups: [{ layers: [{ "image-name": "m.svg" }] }] }),
      ),
    )
    yield* Effect.promise(() => Bun.write(path.join(repo, "favicon.svg"), svg))
    yield* Effect.promise(() => Bun.write(path.join(repo, "public/logo.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, repo))?.path.split(path.sep).join("/")).toBe(
      "apps/sketch/assets/Acme.icon/Assets/m.svg",
    )

    // Within the same depth, tier order is apple-touch-icon > favicon.svg > favicon.png > logo.svg.
    const web = path.join(tmp.path, "web")
    yield* Effect.promise(() => Bun.write(path.join(web, "site/public/logo.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path.split(path.sep).join("/")).toBe("site/public/logo.svg")
    yield* Effect.promise(() => Bun.write(path.join(web, "site/public/favicon.png"), tinyPng))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path.split(path.sep).join("/")).toBe(
      "site/public/favicon.png",
    )
    yield* Effect.promise(() => Bun.write(path.join(web, "site/public/favicon.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path.split(path.sep).join("/")).toBe(
      "site/public/favicon.svg",
    )
    yield* Effect.promise(() => Bun.write(path.join(web, "site/public/apple-touch-icon.png"), tinyPng))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path.split(path.sep).join("/")).toBe(
      "site/public/apple-touch-icon.png",
    )
    // Shallower depth beats higher web tier (root favicon.svg wins over nested site/public/apple-touch-icon.png).
    yield* Effect.promise(() => Bun.write(path.join(web, "favicon.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path).toBe("favicon.svg")
    // Tier-0 app icon dirs beat root web icons even when deeper.
    yield* Effect.promise(() => Bun.write(path.join(web, "src-tauri/icons/icon.svg"), svg))
    expect((yield* ProjectIcon.discover(filesystem, web))?.path.split(path.sep).join("/")).toBe(
      "src-tauri/icons/icon.svg",
    )
  }),
)

it.live("skips excluded directories, dot-dirs, deep paths, and non-asset icon files", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const icns = makeIcns([{ tag: "ic07", data: tinyPng }])
    for (const ignored of [
      "tools/sub/favicon.svg",
      "tools/app/AppIcon.icns",
      "research/exp/favicon.svg",
      "node_modules/pkg/favicon.svg",
      "target/debug/icon.icns",
      "build/nested/icon.icns",
      ".hidden/favicon.svg",
      "src/components/icon.svg",
      "a/b/c/d/icon.icns",
    ]) {
      yield* Effect.promise(() => Bun.write(path.join(tmp.path, ignored), ignored.endsWith(".icns") ? icns : svg))
    }
    expect(yield* ProjectIcon.discover(filesystem, tmp.path)).toBeUndefined()
  }),
)

it.live(
  "clears deleted icons when directory exists, keeps override/missing directory, and probes active worktree",
  () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filesystem = yield* FSUtil.Service
      const database = yield* Database.Service
      const db = database.db
      const canonical = path.join(tmp.path, "main")
      const linked = path.join(tmp.path, "linked")
      yield* Effect.promise(() => fs.mkdir(canonical, { recursive: true }))
      yield* Effect.promise(() => fs.mkdir(linked, { recursive: true }))
      const mainSvg = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="1" height="1"/></svg>'
      const linkedSvg = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="2"/></svg>'
      const mainUrl = `data:image/svg+xml;base64,${Buffer.from(mainSvg).toString("base64")}`
      const linkedUrl = `data:image/svg+xml;base64,${Buffer.from(linkedSvg).toString("base64")}`
      yield* Effect.promise(() => Bun.write(path.join(linked, "favicon.svg"), linkedSvg))
      const id = Project.ID.make("wt-project")
      yield* db
        .insert(ProjectTable)
        .values({ id, worktree: AbsolutePath.make(canonical), sandboxes: [] })
        .run()

      // When canonical has no icon yet, falls back to the active linked worktree.
      const fallback = yield* ProjectIcon.refresh(filesystem, db, id, linked)
      expect(fallback?.icon_url).toBe(linkedUrl)

      // Once canonical has an icon, canonical takes precedence so linked worktrees never ping-pong icon_url.
      yield* Effect.promise(() => Bun.write(path.join(canonical, "favicon.svg"), mainSvg))
      const primary = yield* ProjectIcon.refresh(filesystem, db, id, linked)
      expect(primary?.icon_url).toBe(mainUrl)
      expect(yield* ProjectIcon.refresh(filesystem, db, id, linked)).toBeUndefined()

      // With override set, deleting icons does NOT wipe stored icon_url.
      yield* Effect.promise(() => fs.rm(path.join(linked, "favicon.svg")))
      yield* Effect.promise(() => fs.rm(path.join(canonical, "favicon.svg")))
      yield* db.update(ProjectTable).set({ icon_url_override: "custom" }).where(eq(ProjectTable.id, id)).run()
      expect(yield* ProjectIcon.refresh(filesystem, db, id, linked)).toBeUndefined()

      // Without override, missing canonical directory preserves stored icon_url.
      yield* db.update(ProjectTable).set({ icon_url_override: null }).where(eq(ProjectTable.id, id)).run()
      yield* Effect.promise(() => fs.rm(canonical, { recursive: true }))
      expect(yield* ProjectIcon.refresh(filesystem, db, id)).toBeUndefined()

      // When canonical directory exists and icon is gone, clears icon_url to null.
      yield* Effect.promise(() => fs.mkdir(canonical, { recursive: true }))
      const cleared = yield* ProjectIcon.refresh(filesystem, db, id)
      expect(cleared?.icon_url).toBeNull()
      expect(yield* ProjectIcon.refresh(filesystem, db, id)).toBeUndefined()
    }),
)

it.live("keeps an icon from another known checkout when the loading checkout has none", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const db = (yield* Database.Service).db
    const canonical = path.join(tmp.path, "main")
    const linked = path.join(tmp.path, "linked")
    yield* Effect.promise(() => fs.mkdir(canonical, { recursive: true }))
    yield* Effect.promise(() => Bun.write(path.join(linked, "favicon.svg"), svg))
    const id = Project.ID.make("icon-flap")
    yield* db
      .insert(ProjectTable)
      .values({ id, worktree: AbsolutePath.make(canonical), sandboxes: [] })
      .run()
    yield* db
      .insert(WorktreeTable)
      .values([
        { project_id: id, directory: AbsolutePath.make(canonical) },
        { project_id: id, directory: AbsolutePath.make(linked) },
      ])
      .run()

    // Loading the linked checkout discovers its icon.
    expect((yield* ProjectIcon.refresh(filesystem, db, id, linked))?.icon_url).toBe(url)
    // Loading the canonical checkout, which has no icon, must not clear it.
    expect(yield* ProjectIcon.refresh(filesystem, db, id, canonical)).toBeUndefined()
    expect(yield* ProjectIcon.refresh(filesystem, db, id)).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(url)

    // Once no known checkout has an icon, it clears.
    yield* Effect.promise(() => fs.rm(path.join(linked, "favicon.svg")))
    expect((yield* ProjectIcon.refresh(filesystem, db, id, canonical))?.icon_url).toBeNull()
  }),
)

it.live("refreshStale re-discovers active projects once per discovery version", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const database = yield* Database.Service
    const kv = yield* KV.Service
    const repo = path.join(tmp.path, "repo")
    yield* Effect.promise(() => Bun.write(path.join(repo, "app/public/favicon.svg"), svg))
    const id = Project.ID.make("stale-project")
    yield* database.db
      .insert(ProjectTable)
      .values({ id, worktree: AbsolutePath.make(repo), sandboxes: [] })
      .run()

    const updated: string[] = []
    const first = yield* ProjectIcon.refreshStale(filesystem, database.db, kv, (row) =>
      Effect.sync(() => {
        updated.push(row.id)
      }),
    )
    expect(first).toBe(true)
    expect(updated).toEqual([id])
    expect(yield* kv.get("project.icon.discovery_version")).toBe(ProjectIcon.DISCOVERY_VERSION)

    // Subsequent call with matching version is a no-op.
    const second = yield* ProjectIcon.refreshStale(filesystem, database.db, kv, (row) =>
      Effect.sync(() => {
        updated.push(row.id)
      }),
    )
    expect(second).toBe(false)
    expect(updated).toEqual([id])
  }),
)

it.live("emits project.updated when a previously discovered icon is deleted", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const project = yield* Project.Service
    const bus = yield* Bus.Service
    yield* Effect.promise(() => Bun.write(path.join(tmp.path, "favicon.svg"), svg))
    const first = yield* bus
      .subscribe(ProjectSchema.Event.Updated)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))
    yield* project.resolve(AbsolutePath.make(tmp.path))
    expect((yield* Fiber.join(first))[0]?.data.icon?.url).toBe(url)

    yield* Effect.promise(() => fs.rm(path.join(tmp.path, "favicon.svg")))
    const cleared = yield* bus
      .subscribe(ProjectSchema.Event.Updated)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))
    yield* project.resolve(AbsolutePath.make(tmp.path))
    expect((yield* Fiber.join(cleared))[0]?.data.icon).toBeUndefined()
  }),
)

it.live("downsamples an .icns container whose only PNG chunk exceeds 48 KB", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const largePng = makePng(400, 400, true)
    yield* Effect.promise(() =>
      Bun.write(path.join(tmp.path, "packaging/icon.icns"), makeIcns([{ tag: "ic08", data: largePng }])),
    )
    const icon = yield* ProjectIcon.discover(filesystem, tmp.path)
    if (!icon) throw new Error("Expected downsampled .icns icon")
    expect(icon.path.split(path.sep).join("/")).toBe("packaging/icon.icns")
    expect(icon.url.startsWith("data:image/png;base64,")).toBe(true)
    expect(icon.url.length).toBeLessThanOrEqual(64 * 1024)
  }),
)

it.live("Composer supports keyword string fills, automatic-gradient, extended-gray, and hidden-specializations", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const visibleSvg = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="3"/></svg>'
    const darkHiddenSvg = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="3" height="3"/></svg>'
    const hiddenSvg = '<svg xmlns="http://www.w3.org/2000/svg"><line x2="3"/></svg>'
    const bundle = path.join(tmp.path, "AppIcon.icon")
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/visible.svg"), visibleSvg))
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/dark-hidden.svg"), darkHiddenSvg))
    yield* Effect.promise(() => Bun.write(path.join(bundle, "Assets/hidden.svg"), hiddenSvg))

    // Real Icon Composer manifest pattern: keyword strings like "automatic" / "none" / "system-dark" alongside fills.
    yield* Effect.promise(() =>
      Bun.write(
        path.join(bundle, "icon.json"),
        JSON.stringify({
          "fill-specializations": [
            { appearance: "dark", value: "automatic" },
            { value: { "automatic-gradient": "extended-gray:0.25,1" } },
          ],
          groups: [
            {
              "hidden-specializations": [{ value: true }, { appearance: "dark", value: false }],
              layers: [{ "image-name": "hidden.svg" }],
            },
            {
              layers: [
                { "image-name": "visible.svg", fill: "none" },
                {
                  "image-name": "dark-hidden.svg",
                  "hidden-specializations": [{ appearance: "dark", value: true }],
                  "fill-specializations": [{ appearance: "dark", value: "system-dark" }],
                },
              ],
            },
          ],
        }),
      ),
    )
    const icon = yield* ProjectIcon.discover(filesystem, tmp.path)
    if (!icon) throw new Error("Expected Composer icon with keyword fills")
    const markup = decodeSvgDataUrl(icon.url)
    expect(markup).toContain('<rect width="128" height="128" fill="color(srgb 0.25 0.25 0.25 / 1)"/>')
    expect(markup).toContain(Buffer.from(visibleSvg).toString("base64"))
    expect(markup).toContain(Buffer.from(darkHiddenSvg).toString("base64"))
    expect(markup).not.toContain(Buffer.from(hiddenSvg).toString("base64"))
    expect(markup).not.toContain("<mask")

    // Direct keyword-only root fill yields plain single-layer data URL without failing schema decode.
    yield* Effect.promise(() =>
      Bun.write(
        path.join(bundle, "icon.json"),
        JSON.stringify({
          fill: "system-light",
          groups: [{ layers: [{ "image-name": "visible.svg", fill: "automatic" }] }],
        }),
      ),
    )
    const plain = yield* ProjectIcon.discover(filesystem, tmp.path)
    expect(plain?.url).toBe(`data:image/svg+xml;base64,${Buffer.from(visibleSvg).toString("base64")}`)
  }),
)

it.live("preserves icon_url on unreadable directory or unavailable/crashing resizer, clears on clean deletion", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const database = yield* Database.Service
    const db = database.db
    const repo = path.join(tmp.path, "repo")
    const largePng = makePng(400, 400, true)
    yield* Effect.promise(() => Bun.write(path.join(repo, "assets/app-icon.png"), largePng))
    const id = Project.ID.make("preserve-on-error")
    const storedUrl = "data:image/png;base64,c3RvcmVk"
    yield* db
      .insert(ProjectTable)
      .values({ id, worktree: AbsolutePath.make(repo), icon_url: storedUrl, sandboxes: [] })
      .run()

    // Simulated permission/TCC failure reading root directory must preserve stored icon_url.
    const unreadableRoot: FSUtil.Interface = {
      ...filesystem,
      readDirectoryEntries: () => Effect.fail(new Error("EPERM") as never),
    }
    expect(yield* ProjectIcon.refresh(unreadableRoot, db, id)).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(storedUrl)

    // Simulated failure reading a subdirectory (e.g. EPERM on assets/) must also preserve stored icon_url.
    const unreadableSub: FSUtil.Interface = {
      ...filesystem,
      readDirectoryEntries: (dir) =>
        dir.endsWith("assets") ? Effect.fail(new Error("EPERM") as never) : filesystem.readDirectoryEntries(dir),
    }
    expect(yield* ProjectIcon.refresh(unreadableSub, db, id)).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(storedUrl)

    // Unavailable resizer on a valid oversized PNG must preserve stored icon_url.
    const withNoResizer = yield* ProjectIcon.refresh(filesystem, db, id).pipe(
      Effect.provideService(ProjectIcon.Resizer, Effect.succeed(undefined)),
    )
    expect(withNoResizer).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(storedUrl)

    // Crashing resizer (worker defect) must also preserve stored icon_url.
    const crashingResizer: ProjectIcon.RasterResizer = () => Effect.die(new Error("wasm panic"))
    const withCrash = yield* ProjectIcon.refresh(filesystem, db, id).pipe(
      Effect.provideService(ProjectIcon.Resizer, Effect.succeed(crashingResizer)),
    )
    expect(withCrash).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(storedUrl)

    // Clean deletion of the icon clears icon_url to null.
    yield* Effect.promise(() => fs.rm(path.join(repo, "assets/app-icon.png")))
    const cleared = yield* ProjectIcon.refresh(filesystem, db, id)
    expect(cleared?.icon_url).toBeNull()
  }),
)

it.live("finds ios appiconset past busy docs dir and never clears icon_url on a truncated walk", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const filesystem = yield* FSUtil.Service
    const database = yield* Database.Service
    const db = database.db
    const repo = path.join(tmp.path, "large-repo")
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>'
    yield* Effect.promise(() => Bun.write(path.join(repo, "ios/App/Assets.xcassets/AppIcon.appiconset/icon.svg"), svg))
    yield* Effect.promise(() => fs.mkdir(path.join(repo, "docs"), { recursive: true }))

    // Simulate 1,600 files in docs/ before ios/ alphabetically: fixed probe + higher entry budget still finds ios/.
    const docsEntries = Array.from({ length: 1600 }, (_, i) => ({
      name: `doc-${String(i).padStart(4, "0")}.md`,
      type: "File" as const,
    }))
    const busyDocsFs: FSUtil.Interface = {
      ...filesystem,
      readDirectoryEntries: (dir) =>
        dir.endsWith("docs") ? Effect.succeed(docsEntries as never) : filesystem.readDirectoryEntries(dir),
    }
    const found = yield* ProjectIcon.discover(busyDocsFs, repo)
    expect(found?.path).toBe(path.join("ios", "App", "Assets.xcassets", "AppIcon.appiconset", "icon.svg"))

    // When a walk truly truncates past MAX_WALK_ENTRIES (no icon found), stored icon_url must be preserved.
    const hugeRepo = path.join(tmp.path, "huge-repo")
    yield* Effect.promise(() => fs.mkdir(path.join(hugeRepo, "docs"), { recursive: true }))
    const id = Project.ID.make("preserve-on-truncated-walk")
    const storedUrl = "data:image/png;base64,c3RvcmVk"
    yield* db
      .insert(ProjectTable)
      .values({ id, worktree: AbsolutePath.make(hugeRepo), icon_url: storedUrl, sandboxes: [] })
      .run()
    const truncatedEntries = Array.from({ length: 9000 }, (_, i) => ({
      name: `file-${String(i).padStart(5, "0")}.txt`,
      type: "File" as const,
    }))
    const truncatedFs: FSUtil.Interface = {
      ...filesystem,
      readDirectoryEntries: (dir) =>
        dir.endsWith("docs") ? Effect.succeed(truncatedEntries as never) : filesystem.readDirectoryEntries(dir),
    }
    expect(yield* ProjectIcon.refresh(truncatedFs, db, id)).toBeUndefined()
    expect((yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get())?.icon_url).toBe(storedUrl)
  }),
)
