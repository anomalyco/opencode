/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { SyntaxStyle } from "@opentui/core"
import { createTerminalCapabilities, ManualClock } from "@opentui/core/testing"
import { testRender, useRenderer } from "@opentui/solid"
import { onCleanup } from "solid-js"
import { clickedLink, terminalOpensOsc8Links } from "../../src/ui/link"

const url = "https://example.com/catalog/moparts,2004,dodge,ram+1500,4.7l+v8,1432463,brake+pad"

test("plain clicks on any row of a wrapped Markdown link resolve the full URL", async () => {
  const opened: string[] = []
  function Transcript() {
    const renderer = useRenderer()
    const syntaxStyle = SyntaxStyle.fromStyles({ default: { fg: "#ffffff" } }, renderer.nativeScene)
    onCleanup(() => syntaxStyle.destroy())
    return (
      <box
        onMouseUp={(event) => {
          const link = clickedLink(renderer, event)
          if (link) opened.push(link)
        }}
      >
        <box height={1} />
        <markdown syntaxStyle={syntaxStyle} content={`See ${url} now.`} />
      </box>
    )
  }
  const app = await testRender(() => <Transcript />, { width: 32, height: 6, clock: new ManualClock() })

  try {
    for (let attempt = 0; attempt < 50 && !app.captureCharFrame().replace(/\s/g, "").includes(url); attempt++) {
      await app.renderOnce()
      await Bun.sleep(10)
    }
    const rows = app.captureCharFrame().split("\n")
    const head = rows.findIndex((row) => row.includes("https"))
    const tail = rows.findIndex((row) => row.includes("brake+pad"))
    const x = rows[head]!.indexOf("https")
    expect(tail).toBeGreaterThan(head)

    await app.mockMouse.click(x, head)
    await app.mockMouse.click(rows[tail]!.indexOf("brake"), tail)
    expect(opened).toEqual([url, url])

    await app.mockMouse.click(0, head)
    await app.mockMouse.click(x, head, 0, { modifiers: { ctrl: true } })
    await app.mockMouse.click(x, head, 0, { modifiers: { shift: true } })
    await app.mockMouse.click(x, head, 2)
    await app.mockMouse.drag(0, head, x + 2, head)
    await app.mockMouse.drag(0, 0, x + 2, head)
    expect(opened).toEqual([url, url])

    await app.mockMouse.click(rows[tail]!.indexOf("brake"), tail)
    await app.mockMouse.click(rows[tail]!.indexOf("brake"), tail)
    expect(opened).toEqual([url, url, url])
  } finally {
    app.renderer.destroy()
  }
})

test("terminalOpensOsc8Links detects JetBrains libghostty terminals only when direct OSC 8 hyperlinks are active", () => {
  const jetbrainsEnv = { TERMINAL_EMULATOR: "JetBrains-JediTerm" }
  const ghosttyCaps = createTerminalCapabilities({
    hyperlinks: true,
    multiplexer: "none",
    terminal: { name: "ghostty", version: "1.4.0", from_xtversion: true },
  })

  expect(terminalOpensOsc8Links({ capabilities: ghosttyCaps }, jetbrainsEnv)).toBe(true)
  expect(
    terminalOpensOsc8Links(
      {
        capabilities: createTerminalCapabilities({
          hyperlinks: true,
          multiplexer: "none",
          terminal: { name: "Ghostty", version: "1.4.0", from_xtversion: true },
        }),
      },
      jetbrainsEnv,
    ),
  ).toBe(true)
  // Standalone Ghostty does not set TERMINAL_EMULATOR.
  expect(terminalOpensOsc8Links({ capabilities: ghosttyCaps }, { TERM_PROGRAM: "ghostty" })).toBe(false)
  // Pre-libghostty JetBrains terminals do not report Ghostty.
  expect(
    terminalOpensOsc8Links(
      { capabilities: createTerminalCapabilities({ hyperlinks: true, multiplexer: "none" }) },
      jetbrainsEnv,
    ),
  ).toBe(false)
  // Without OSC 8 hyperlink capability, the terminal cannot open OSC 8 links.
  expect(
    terminalOpensOsc8Links(
      {
        capabilities: createTerminalCapabilities({
          hyperlinks: false,
          multiplexer: "none",
          terminal: { name: "ghostty", version: "1.4.0", from_xtversion: true },
        }),
      },
      jetbrainsEnv,
    ),
  ).toBe(false)
  // Multiplexers may not forward OSC 8 to the outer terminal.
  expect(
    terminalOpensOsc8Links(
      {
        capabilities: createTerminalCapabilities({
          hyperlinks: true,
          multiplexer: "tmux",
          terminal: { name: "ghostty", version: "1.4.0", from_xtversion: true },
        }),
      },
      jetbrainsEnv,
    ),
  ).toBe(false)
})
