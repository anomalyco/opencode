import { expect, test } from "bun:test"
import { ResourceContext, RGBA, type TerminalColors } from "@opentui/core"
import { contrast, generateSyntax, resolveThemeDocument } from "@opencode/theme/tui"
import { parseTheme } from "../../../src/theme"
import { generateSystem, terminalMode } from "../../../src/theme/system"

const vscodeDark = {
  defaultBackground: "#1e1e1e",
  defaultForeground: "#cccccc",
  palette: ["#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5", "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5"],
} as TerminalColors

const solarizedLight = {
  defaultBackground: "#fdf6e3",
  defaultForeground: "#657b83",
  palette: ["#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5", "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3"],
} as TerminalColors

function pasteChip(colors: TerminalColors, newDesigns: boolean) {
  const mode = terminalMode(colors) ?? "dark"
  const theme = resolveThemeDocument(parseTheme(generateSystem(colors, mode), "system", { newDesigns }), mode)
  const owner = new ResourceContext({ objectCapacity: 1, renderCellsMax: 1 })
  const syntax = generateSyntax(theme, owner)
  const style = syntax.getStyle("extmark.paste")!
  const chip = { fg: style.fg!, bg: style.bg! }
  syntax.destroy()
  owner.destroy()
  return chip
}

test("the system theme draws the paste chip in the terminal background on a dark terminal", () => {
  for (const newDesigns of [true, false]) {
    const chip = pasteChip(vscodeDark, newDesigns)
    expect(chip.bg.equals(RGBA.fromHex("#e5e510"))).toBeTrue()
    expect(chip.fg.equals(RGBA.fromHex("#1e1e1e"))).toBeTrue()
  }
})

test("the system theme falls back to black or white when neither terminal color reads on the yellow", () => {
  for (const newDesigns of [true, false]) {
    const chip = pasteChip(solarizedLight, newDesigns)
    expect(chip.bg.equals(RGBA.fromHex("#b58900"))).toBeTrue()
    expect(chip.fg.equals(RGBA.fromHex("#000000"))).toBeTrue()
    expect(contrast(chip.fg, chip.bg)).toBeGreaterThanOrEqual(4.5)
  }
})