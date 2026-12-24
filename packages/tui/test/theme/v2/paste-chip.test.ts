import { expect, test } from "bun:test"
import { ResourceContext, RGBA, type TerminalColors } from "@opentui/core"
import { contrast, generateSyntax, resolveThemeDocument } from "@opencode/theme/tui"
import { parseTheme } from "../../../src/theme"
import { generateSystem, terminalMode } from "../../../src/theme/system"

const cases = [
  {
    // VS Code Dark: the default foreground is light grey, the yellow bright.
    name: "VS Code Dark",
    defaultBackground: "#1e1e1e",
    defaultForeground: "#cccccc",
    palette: ["#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5", "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5"],
    expected: "#1e1e1e",
  },
  {
    // Catppuccin Mocha, from #68542: a light foreground and a pale yellow on a dark background.
    name: "Catppuccin Mocha",
    defaultBackground: "#1e1e2e",
    defaultForeground: "#cdd6f4",
    palette: ["#45475a", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5", "#bac2de", "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5", "#a6adc8"],
    expected: "#1e1e2e",
  },
  {
    // xterm on white: the white page doesn't read on the bright yellow, the black foreground does.
    name: "xterm light",
    defaultBackground: "#ffffff",
    defaultForeground: "#000000",
    palette: ["#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5", "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff"],
    expected: "#000000",
  },
  {
    // GNOME Tango light: the dark foreground reads on the darker yellow.
    name: "Tango light",
    defaultBackground: "#eeeeec",
    defaultForeground: "#2e3436",
    palette: ["#2e3436", "#cc0000", "#4e9a06", "#c4a000", "#3465a4", "#75507b", "#06989a", "#d3d7cf", "#555753", "#ef2929", "#8ae234", "#fce94f", "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec"],
    expected: "#2e3436",
  },
  {
    // Solarized Light: neither the cream page nor the grey-blue foreground reaches 4.5:1 on its yellow, so black.
    name: "Solarized Light",
    defaultBackground: "#fdf6e3",
    defaultForeground: "#657b83",
    palette: ["#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5", "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3"],
    expected: "#000000",
  },
]

test.each(cases)("the system theme draws a readable paste chip on $name", (item) => {
  const colors = { palette: item.palette, defaultForeground: item.defaultForeground, defaultBackground: item.defaultBackground } as TerminalColors
  const mode = terminalMode(colors)!
  for (const newDesigns of [false, true]) {
    const theme = resolveThemeDocument(parseTheme(generateSystem(colors, mode), "system", { newDesigns }), mode)
    const owner = new ResourceContext({ objectCapacity: 1, renderCellsMax: 1 })
    const syntax = generateSyntax(theme, owner)
    try {
      const style = syntax.getStyle("extmark.paste")!
      expect(style.bg!.equals(theme.text.feedback.warning.base)).toBeTrue()
      expect(style.fg!.equals(RGBA.fromHex(item.expected))).toBeTrue()
      expect(contrast(style.fg!, style.bg!)).toBeGreaterThanOrEqual(4.5)
    } finally {
      syntax.destroy()
      owner.destroy()
    }
  }
})