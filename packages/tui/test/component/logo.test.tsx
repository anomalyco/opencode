/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { Writable } from "node:stream"
import { testRender } from "@opentui/solid"
import { Logo } from "../../src/component/logo"
import { ConfigProvider } from "../../src/config"
import { ThemeProvider } from "../../src/context/theme"
import { emptyThemeSource, tmpdir } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

test("wordmark tiles render as plain cells on explicit-width terminals", async () => {
  await using state = await tmpdir()
  const chunks: Buffer[] = []
  await using app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: state.path }}>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <Logo />
            <text>界</text>
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    {
      width: 56,
      height: 12,
      environment: { OPENTUI_FORCE_EXPLICIT_WIDTH: "1", COLORTERM: "truecolor" },
      bufferedOutput: "stdout",
      stdout: new Writable({
        write(chunk, _, callback) {
          chunks.push(Buffer.from(chunk))
          callback()
        },
      }) as NodeJS.WriteStream,
    },
  )
  await app.renderer.setupTerminal()
  await app.renderOnce()
  await app.renderer.idle()
  const output = Buffer.concat(chunks).toString()
  expect(app.captureCharFrame()).toContain("█▀▀█ █▀▀█ █▀▀█ █▀▀▄ █▀▀▀ █▀▀█ █▀▀█ █▀▀█")
  expect(output).toContain("\x1b]66;w=2;界")
  expect(output).not.toMatch(/\x1b\]66;w=1;[▀▄█]/)
})
