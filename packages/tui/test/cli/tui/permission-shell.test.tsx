import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import { addDefaultParsers, CodeRenderable, type Renderable } from "@opentui/core"
import parsers from "../../../src/parsers-config"
import { ConfigProvider } from "../../../src/config"
import { ThemeProvider, useTheme, useThemes } from "../../../src/context/theme"
import { ShellCommand } from "../../../src/component/shell-command"
import { emptyThemeSource } from "../../fixture/fixture"
import { waitForHighlightedFrame } from "../../fixture/frame"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

function codes(node: Renderable): CodeRenderable[] {
  return [
    ...(node instanceof CodeRenderable ? [node] : []),
    ...node.getChildren().flatMap((child) => codes(child as Renderable)),
  ]
}

// Fills the color/syntax props as the session prompt does; ShellCommand itself is context-free so the mini can
// render it too.
function Fixture(props: { command: string }) {
  const theme = useTheme()
  const { commandRowSyntax: syntax } = useThemes()
  return (
    <ShellCommand command={props.command} muted={theme.text.muted} base={theme.text.base} syntaxStyle={syntax()} />
  )
}

test("the permission prompt highlights the shell command as bash", async () => {
  addDefaultParsers(parsers.parsers)
  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig({ animations: false })}>
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <Fixture command="git commit -m 'fix: thing'" />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 60, height: 10 },
  )
  try {
    app.renderer.start()
    await waitForHighlightedFrame(app, (frame) => frame.includes("git commit"))
    expect(codes(app.renderer.root).map((code) => code.filetype)).toEqual(["bash"])
  } finally {
    app.renderer.destroy()
  }
})
