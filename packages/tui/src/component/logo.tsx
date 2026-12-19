import { RGBA, TextAttributes } from "@opentui/core"
import { For } from "solid-js"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import { useTheme } from "../context/theme"
import { tint } from "../theme/color"
import { go, logo } from "../logo"

const transparent = RGBA.fromValues(0, 0, 0, 0)
const glyphs: Record<string, string> = { _: " ", "^": "▀", "~": "▀", ",": "▄" }

export function Logo() {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()

  const renderLine = (line: string, fg: RGBA, bold: boolean) => {
    const shadow = tint(theme.background.base, fg, 0.25)
    const attrs = bold ? TextAttributes.BOLD : 0
    return (
      <box
        width={line.length}
        height={1}
        renderAfter={function (buffer) {
          // These tiles are single cells, not text: OSC 66 text sizing bypasses
          // the terminal's gapless block drawing in terminals such as foot.
          const width = Math.min(this.width, line.length)
          const left = this.screenX
          const top = this.screenY
          for (let x = 0; x < width; x++) {
            const char = line[x]
            buffer.setCellWithAlphaBlending(
              left + x,
              top,
              glyphs[char] ?? char,
              char === "~" || char === "," ? shadow : fg,
              char === "_" || char === "^" ? shadow : transparent,
              attrs,
            )
          }
        }}
      />
    )
  }

  return (
    <box>
      {dimensions().height < 12 ? null : dimensions().width < 22 ? (
        <For each={go.right.slice(1)}>
          {(line) => <box>{renderLine(line, theme.text.base, true)}</box>}
        </For>
      ) : dimensions().width < 44 ? (
        <>
          <For each={logo.left.slice(1)}>
            {(line) => <box>{renderLine(line, theme.text.muted, false)}</box>}
          </For>
          <For each={logo.right}>
            {(line) => <box>{renderLine(line, theme.text.base, true)}</box>}
          </For>
        </>
      ) : (
        <For each={logo.left}>
          {(line, index) => (
            <box flexDirection="row" gap={1}>
              {renderLine(line, theme.text.muted, false)}
              {renderLine(logo.right[index()], theme.text.base, true)}
            </box>
          )}
        </For>
      )}
    </box>
  )
}
