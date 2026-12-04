import { TextAttributes } from "@opentui/core"
import { For } from "solid-js"
import { useTerminalDimensions } from "@opentui/solid"
import { useTheme } from "../context/theme"
import { logo } from "../logo"

export function Logo() {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()

  return (
    <box>
      {dimensions().height < 12 ? null : dimensions().width < 69 || dimensions().height < 20 ? (
        <text fg={theme.text.base} attributes={TextAttributes.BOLD} wrapMode="none" selectable={false}>
          mira
        </text>
      ) : (
        <For each={logo.art}>
          {(line) => (
            <text fg={theme.text.base} wrapMode="none" selectable={false}>
              {line}
            </text>
          )}
        </For>
      )}
    </box>
  )
}
