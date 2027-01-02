import { expect, test } from "bun:test"
import { RGBA } from "@opentui/core"
import { contrast, migrateV1NewDesigns, resolveThemeDocument } from "@opencode/theme/tui"
import { DEFAULT_THEMES } from "../../src/theme"
import { permissionChipColors, permissionPresentation } from "../../src/util/permission"

test("preserves permission roots and self-contained metadata", () => {
  expect(permissionPresentation({ action: "external_directory", resources: ["/*"] }).title).toBe(
    "Access external directory /",
  )
  expect(permissionPresentation({ action: "external_directory", resources: ["C:/*"] }).title).toBe(
    "Access external directory C:/",
  )
  expect(
    permissionPresentation({ action: "webfetch", resources: [], metadata: { url: "https://example.com" } }),
  ).toMatchObject({
    title: "WebFetch https://example.com",
    lines: ["URL: https://example.com"],
  })
  expect(permissionPresentation({ action: "websearch", resources: [], metadata: { query: "releases" } })).toMatchObject(
    {
      title: 'Web Search "releases"',
      lines: ["Query: releases"],
    },
  )
  expect(
    permissionPresentation({
      action: "artifact_publish",
      resources: ["console:opencode.ai:org_1:private"],
      metadata: {
        title: "Report",
        provider: "console",
        destination: "console:opencode.ai:org_1",
        visibility: "private",
      },
    }),
  ).toMatchObject({ title: 'Publish "Report" to console:opencode.ai:org_1 (private)', lines: [] })
  expect(
    permissionPresentation({
      action: "handoff",
      resources: ["*"],
      metadata: { message: "Add a 5-minute TTL.\nKeep the LRU cap." },
    }),
  ).toMatchObject({
    icon: "→",
    title: "Send to main agent",
    lines: ["Add a 5-minute TTL.", "Keep the LRU cap."],
  })
  expect(
    permissionPresentation({
      action: "handoff",
      resources: ["*"],
      input: { message: "Fallback from tool input" },
    }),
  ).toMatchObject({
    title: "Send to main agent",
    lines: ["Fallback from tool input"],
  })
})

test("swaps the selected permission chip when it blends into the bar", () => {
  const background = RGBA.fromHex("#28303c")
  const foreground = RGBA.fromHex("#c9d1d9")
  const chip = permissionChipColors({ background, foreground, bar: RGBA.fromHex("#20252d") })
  expect(chip.background.toInts()).toEqual(foreground.toInts())
  expect(chip.foreground.toInts()).toEqual(background.toInts())
})

test("keeps the selected permission chip when it already stands out from the bar", () => {
  const background = RGBA.fromHex("#fab283")
  const foreground = RGBA.fromHex("#1e1e1e")
  const chip = permissionChipColors({ background, foreground, bar: RGBA.fromHex("#1e1e1e") })
  expect(chip.background.toInts()).toEqual(background.toInts())
  expect(chip.foreground.toInts()).toEqual(foreground.toInts())
})

test("keeps the selected permission chip when a color is transparent", () => {
  const background = RGBA.fromInts(0, 0, 0, 0)
  const foreground = RGBA.fromHex("#ffffff")
  const chip = permissionChipColors({ background, foreground, bar: RGBA.fromHex("#000000") })
  expect(chip.background.toInts()).toEqual(background.toInts())
  expect(chip.foreground.toInts()).toEqual(foreground.toInts())
})

test("keeps the selected chip visible on migrated github themes", () => {
  for (const mode of ["dark", "light"] as const) {
    const resolved = resolveThemeDocument(migrateV1NewDesigns(DEFAULT_THEMES.github!), mode)
    const bar = resolved.decrease(resolved.background.raised.base)
    const focused = resolved.background.action.primary.focused
    const chip = permissionChipColors({
      background: focused,
      foreground: resolved.text.action.primary.focused,
      bar,
    })
    expect(chip.background.toInts()).toEqual(resolved.text.action.primary.focused.toInts())
    expect(chip.foreground.toInts()).toEqual(focused.toInts())
    expect(contrast(chip.background, bar)).toBeGreaterThan(4.5)
    expect(contrast(chip.foreground, chip.background)).toBeGreaterThan(4.5)
  }
})
