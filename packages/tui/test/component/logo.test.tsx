/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import { Logo } from "../../src/component/logo"
import { ConfigProvider } from "../../src/config"
import { ThemeProvider } from "../../src/context/theme"
import { logo } from "../../src/logo"
import { emptyThemeSource } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

async function render(width: number, height: number, mode: "dark" | "light" = "dark") {
  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <ThemeProvider mode={mode} source={emptyThemeSource}>
            <Logo />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width, height },
  )
  try {
    await app.renderOnce()
    return app.captureCharFrame()
  } finally {
    app.renderer.destroy()
  }
}

test("logo art is nine rows of 65 braille cells", () => {
  expect(logo.art).toHaveLength(9)
  for (const line of logo.art) {
    expect([...line]).toHaveLength(65)
    expect(line).toMatch(/^[\u2800-\u28ff]{65}$/)
  }
})

test("mini mark has a blank lead row and three visible five-cell rows", () => {
  expect(logo.mark).toHaveLength(4)
  for (const line of logo.mark) expect([...line]).toHaveLength(5)
  expect(logo.mark[0]?.trim()).toBe("")
  for (const line of logo.mark.slice(1)) expect(line.trim()).not.toBe("")
})

test.each(["dark", "light"] as const)("wide home renders the braille art (%s)", async (mode) => {
  const frame = await render(100, 30, mode)
  for (const line of logo.art) expect(frame).toContain(line)
})

test("the art needs 69 columns because home pads two cells on each side", async () => {
  expect(await render(69, 30)).toContain(logo.art[0])

  const narrow = await render(68, 30)
  expect(narrow).toContain("mira")
  expect(narrow).not.toContain(logo.art[0])
})

test("short terminals use the mira wordmark and hide it below 12 rows", async () => {
  const short = await render(100, 19)
  expect(short).toContain("mira")
  expect(short).not.toContain(logo.art[0])

  const minimum = await render(100, 12)
  expect(minimum).toContain("mira")
  expect(minimum).not.toContain(logo.art[0])

  expect(await render(100, 20)).toContain(logo.art[0])
  expect(await render(100, 11)).not.toContain("mira")
})
