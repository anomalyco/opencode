import { afterEach, expect, test } from "bun:test"
import {
  CliRenderEvents,
  RGBA,
  StyledText,
  TextAttributes,
  TextRenderable,
  bg,
  bold,
  fg,
  italic,
  type CliRendererExternalOutputEvent,
} from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { SPINNER_FRAMES } from "../../src/component/spinner-frames"
import { monoSnapshot } from "../../src/mini/mono"
import { fallbackGlyph, installGlyphFallback, shouldFallbackGlyphs, shortcutLabel } from "../../src/ui/glyphs"
import { octantGlyph } from "../../src/ui/subcell"

const decoder = new TextDecoder()

afterEach(() => {
  process.env.OPENCODE_GLYPHS = "unicode"
})

test.each([
  { name: "macOS keeps Unicode icons", env: {}, platform: "darwin", fallback: false },
  { name: "Linux keeps Unicode icons", env: {}, platform: "linux", fallback: false },
  { name: "Windows conhost falls back", env: {}, platform: "win32", fallback: true },
  { name: "Windows Terminal with WT_SESSION keeps Unicode", env: { WT_SESSION: "1" }, platform: "win32", fallback: false },
  {
    name: "Windows Terminal with WT_PROFILE_ID keeps Unicode",
    env: { WT_PROFILE_ID: "profile" },
    platform: "win32",
    fallback: false,
  },
  { name: "VS Code keeps Unicode", env: { TERM_PROGRAM: "vscode" }, platform: "win32", fallback: false },
  { name: "VS Code injection keeps Unicode", env: { VSCODE_INJECTION: "1" }, platform: "win32", fallback: false },
  { name: "Cursor keeps Unicode", env: { TERM_PROGRAM: "Cursor" }, platform: "win32", fallback: false },
  { name: "ConEmu keeps Unicode", env: { ConEmuANSI: "ON" }, platform: "win32", fallback: false },
  { name: "ConEmu PID keeps Unicode", env: { ConEmuPID: "1" }, platform: "win32", fallback: false },
  { name: "ConEmu build keeps Unicode", env: { ConEmuBuild: "1" }, platform: "win32", fallback: false },
  { name: "WezTerm executable keeps Unicode", env: { WEZTERM_EXECUTABLE: "wezterm.exe" }, platform: "win32", fallback: false },
  { name: "WezTerm pane keeps Unicode", env: { WEZTERM_PANE: "1" }, platform: "win32", fallback: false },
  { name: "WezTerm TERM_PROGRAM keeps Unicode", env: { TERM_PROGRAM: "WezTerm" }, platform: "win32", fallback: false },
  { name: "mintty keeps Unicode", env: { TERM_PROGRAM: "mintty" }, platform: "win32", fallback: false },
  {
    name: "unicode override forces Unicode in conhost",
    env: { OPENCODE_GLYPHS: "unicode" },
    platform: "win32",
    fallback: false,
  },
  {
    name: "fallback override forces fallback on macOS",
    env: { OPENCODE_GLYPHS: "fallback" },
    platform: "darwin",
    fallback: true,
  },
  {
    name: "fallback override beats Windows Terminal detection",
    env: { OPENCODE_GLYPHS: "fallback", WT_SESSION: "1" },
    platform: "win32",
    fallback: true,
  },
  {
    name: "unicode override is trimmed and case-insensitive",
    env: { OPENCODE_GLYPHS: " Unicode " },
    platform: "win32",
    fallback: false,
  },
  {
    name: "fallback override is trimmed and case-insensitive",
    env: { OPENCODE_GLYPHS: "FALLBACK", WT_SESSION: "1" },
    platform: "win32",
    fallback: true,
  },
  {
    name: "unknown override falls back to automatic detection on conhost",
    env: { OPENCODE_GLYPHS: "bogus" },
    platform: "win32",
    fallback: true,
  },
  {
    name: "unknown override falls back to automatic detection on macOS",
    env: { OPENCODE_GLYPHS: "bogus" },
    platform: "darwin",
    fallback: false,
  },
] as { name: string; env: NodeJS.ProcessEnv; platform: NodeJS.Platform; fallback: boolean }[])(
  "$name",
  ({ env, platform, fallback }) => {
    expect(shouldFallbackGlyphs(env, platform)).toBe(fallback)
  },
)

test.each([
  ["✓", "√"],
  ["✕", "×"],
  ["✖", "×"],
  ["✗", "×"],
  ["✱", "*"],
  ["↻", "↔"],
  ["⟳", "↔"],
  ["⤢", "↔"],
  ["⇆", "↔"],
  ["↳", "→"],
  ["↵", "→"],
  ["⊙", "●"],
  ["⋯", "…"],
  ["⌕", "?"],
  ["⎇", "@"],
  ["⏸", "║"],
  ["▶", "►"],
  ["△", "▲"],
  ["◆", "♦"],
  ["◇", "◊"],
  ["◈", "♦"],
  ["◉", "●"],
  ["◍", "×"],
  ["◎", "●"],
  ["◔", "•"],
  ["⚙", "*"],
  ["⚠", "▲"],
  ["⦿", "•"],
  ["⬖", "♦"],
  ["⬝", "·"],
  ["⬥", "●"],
  ["⬩", "▪"],
  ["⬪", "·"],
] as [string, string][])("fallbackGlyph maps %s to %s", (glyph, expected) => {
  expect(fallbackGlyph(glyph.codePointAt(0)!)).toBe(expected)
})

test("braille spinner frames fall back to ASCII", () => {
  expect(SPINNER_FRAMES.map((frame) => fallbackGlyph(frame.codePointAt(0)!))).toEqual([
    "|",
    "/",
    "-",
    "\\",
    "|",
    "/",
    "-",
    "\\",
    "|",
    "/",
  ])
})

test("other spinner glyphs fall back to single-cell glyphs", () => {
  expect([..."⠿"].map((glyph) => fallbackGlyph(glyph.codePointAt(0)!))).toEqual(["≡"])
  expect([..."◜◝◞◟"].map((glyph) => fallbackGlyph(glyph.codePointAt(0)!))).toEqual(["|", "/", "-", "\\"])
  expect([..."◴◵◶◷"].map((glyph) => fallbackGlyph(glyph.codePointAt(0)!))).toEqual(["●", "•", "○", "•"])
})

test("every octant glyph falls back to a block glyph or is already a block glyph", () => {
  const blocks = new Set(["▀", "▄", "▌", "▐", "█"])
  for (let mask = 1; mask < 256; mask++) {
    const glyph = octantGlyph(mask)
    const fallback = fallbackGlyph(glyph.codePointAt(0)!)
    if (fallback === undefined) expect(blocks.has(glyph)).toBe(true)
    else expect(blocks.has(fallback)).toBe(true)
  }
})

test("braille patterns fall back by density", () => {
  const spinners = new Set([...SPINNER_FRAMES, "⠿"].map((glyph) => glyph.codePointAt(0)!))
  for (let point = 0x2800; point <= 0x28ff; point++) {
    expect([" ", "·", "•", "●", "|", "/", "-", "\\", "≡"]).toContain(fallbackGlyph(point)!)
    if (spinners.has(point)) continue
    const filled = (point - 0x2800).toString(2).replaceAll("0", "").length
    expect(fallbackGlyph(point)).toBe(filled >= 5 ? "●" : filled >= 3 ? "•" : filled > 0 ? "·" : " ")
  }
  expect(fallbackGlyph(0x2800)).toBe(" ")
  expect(fallbackGlyph(0x2801)).toBe("·")
  expect(fallbackGlyph(0x2813)).toBe("•")
  expect(fallbackGlyph(0x281f)).toBe("●")
  expect(fallbackGlyph(0x28ff)).toBe("●")
})

test.each([
  "漢",
  "字",
  "。",
  "，",
  "！",
  "→",
  "←",
  "↑",
  "↓",
  "│",
  "┃",
  "─",
  "█",
  "▀",
  "●",
  "•",
  "…",
  "·",
  "×",
  "√",
  "♦",
  "▪",
  "■",
  "🙂",
])("keeps supported or localized text %s unchanged", (glyph) => {
  expect(fallbackGlyph(glyph.codePointAt(0)!)).toBeUndefined()
})

test("every fallback glyph is single-cell and does not get remapped again", () => {
  const targets = new Set<string>()
  for (let point = 0; point < 0x30000; point++) {
    const glyph = fallbackGlyph(point)
    if (glyph !== undefined) targets.add(glyph)
  }
  expect(targets.size).toBeGreaterThan(30)
  for (const glyph of targets) {
    expect(Bun.stringWidth(glyph)).toBe(1)
    expect(fallbackGlyph(glyph.codePointAt(0)!)).toBeUndefined()
  }
})

test("shortcutLabel replaces Shift arrows only in fallback mode", () => {
  expect(shortcutLabel("⇧← ⇧→", false)).toBe("⇧← ⇧→")
  expect(shortcutLabel("⇧← ⇧→", true)).toBe("Shift+← Shift+→")
})

test("shortcutLabel defaults to automatic detection", () => {
  process.env.OPENCODE_GLYPHS = "fallback"
  expect(shortcutLabel("⇧←")).toBe("Shift+←")
  process.env.OPENCODE_GLYPHS = "unicode"
  expect(shortcutLabel("⇧←")).toBe("⇧←")
})

test("fallback rewrites frame glyphs and preserves colors, attributes, and CJK text", async () => {
  process.env.OPENCODE_GLYPHS = "fallback"
  const app = await createTestRenderer({ width: 16, height: 2 })
  try {
    const red = RGBA.fromInts(255, 0, 0)
    const green = RGBA.fromInts(0, 255, 0)
    const blue = RGBA.fromInts(0, 0, 255)
    app.renderer.root.add(
      new TextRenderable(app.renderer, {
        content: new StyledText([
          fg(red)(bold("✓ ")),
          fg(green)(italic("◇ ")),
          bg(blue)(fg(red)("漢 ")),
          fg(green)("⠋"),
        ]),
        width: 16,
        height: 1,
      }),
    )
    installGlyphFallback(app.renderer)
    await app.renderOnce()
    expect(app.captureCharFrame().split("\n")[0]!.trimEnd()).toBe("√ ◊ 漢 |")
    const spans = app.captureSpans().lines[0]!.spans
    expect(spans.slice(0, 4).map((span) => span.text)).toEqual(["√ ", "◊ ", "漢 ", "|"])
    expect(spans[0]!.fg.equals(red)).toBe(true)
    expect(spans[0]!.attributes & TextAttributes.BOLD).toBe(TextAttributes.BOLD)
    expect(spans[1]!.fg.equals(green)).toBe(true)
    expect(spans[1]!.attributes & TextAttributes.ITALIC).toBe(TextAttributes.ITALIC)
    expect(spans[2]!.fg.equals(red)).toBe(true)
    expect(spans[2]!.bg.equals(blue)).toBe(true)
    expect(spans[3]!.fg.equals(green)).toBe(true)
  } finally {
    await app.dispose()
  }
})

test("unicode mode leaves frames untouched", async () => {
  process.env.OPENCODE_GLYPHS = "unicode"
  const app = await createTestRenderer({ width: 16, height: 2 })
  try {
    app.renderer.root.add(
      new TextRenderable(app.renderer, {
        content: "✓ ◇ ⠋ 漢",
        width: 16,
        height: 1,
      }),
    )
    installGlyphFallback(app.renderer)
    await app.renderOnce()
    expect(app.captureCharFrame().split("\n")[0]!.trimEnd()).toBe("✓ ◇ ⠋ 漢")
  } finally {
    await app.dispose()
  }
})

test("fallback rewrites split-footer snapshots and stops after dispose", async () => {
  process.env.OPENCODE_GLYPHS = "fallback"
  const app = await createTestRenderer({
    width: 24,
    height: 6,
    screenMode: "split-footer",
    footerHeight: 2,
    externalOutputMode: "capture-stdout",
  })
  try {
    const dispose = installGlyphFallback(app.renderer)
    const outputs: string[] = []
    app.renderer.on(CliRenderEvents.EXTERNAL_OUTPUT, (event: CliRendererExternalOutputEvent) => {
      outputs.push(decoder.decode(event.snapshot.getRealCharBytes(true)))
    })
    const write = () =>
      app.renderer.writeToScrollback((ctx) => ({
        root: new TextRenderable(ctx.renderContext, { content: "✓ ◆ ✗ 漢", width: 24, height: 1 }),
        width: 24,
        height: 1,
        trailingNewline: false,
      }))
    write()
    expect(outputs).toHaveLength(1)
    expect(outputs[0]).toContain("√ ♦ × 漢")
    expect(outputs[0]).not.toContain("✓")
    expect(outputs[0]).not.toContain("◆")
    expect(outputs[0]).not.toContain("✗")
    dispose()
    write()
    expect(outputs).toHaveLength(2)
    expect(outputs[1]).toContain("✓ ◆ ✗ 漢")
  } finally {
    await app.dispose()
  }
})

test("fallback composes with monoSnapshot for scrollback", async () => {
  process.env.OPENCODE_GLYPHS = "fallback"
  const app = await createTestRenderer({
    width: 24,
    height: 6,
    screenMode: "split-footer",
    footerHeight: 2,
    externalOutputMode: "capture-stdout",
  })
  try {
    installGlyphFallback(app.renderer)
    app.renderer.on(CliRenderEvents.EXTERNAL_OUTPUT, monoSnapshot)
    const outputs: string[] = []
    app.renderer.on(CliRenderEvents.EXTERNAL_OUTPUT, (event: CliRendererExternalOutputEvent) => {
      outputs.push(decoder.decode(event.snapshot.getRealCharBytes(true)))
    })
    app.renderer.writeToScrollback((ctx) => ({
      root: new TextRenderable(ctx.renderContext, { content: "◆ ✗ ✓", width: 24, height: 1 }),
      width: 24,
      height: 1,
      trailingNewline: false,
    }))
    expect(outputs).toHaveLength(1)
    expect(outputs[0]).toContain("* ! ?")
  } finally {
    await app.dispose()
  }
})
