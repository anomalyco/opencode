/** @jsxImportSource @opentui/solid */
import type { ColorInput, SyntaxStyle } from "@opentui/core"

// The colors and syntax style come as props, not the theme context: the mini has no ThemeProvider — its theme
// is the RunFooterTheme/RunBlockTheme prop system with block.syntax as the syntax style.
export function ShellCommand(props: {
  command: string
  syntaxStyle: SyntaxStyle
  muted: ColorInput
  base: ColorInput
}) {
  return (
    <box flexDirection="row" gap={1}>
      <text fg={props.muted}>$</text>
      <code
        conceal={false}
        fg={props.base}
        filetype="bash"
        wrapMode="word"
        syntaxStyle={props.syntaxStyle}
        content={props.command}
        flexGrow={1}
        minWidth={0}
      />
    </box>
  )
}
