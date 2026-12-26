/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { RGBA } from "@opentui/core"
import { testRender } from "@opentui/solid"
import type { Context } from "@opencode/plugin/tui/context"
import type { JSX } from "solid-js"
import { SidebarMcp } from "../../src/feature-plugins/sidebar/mcp"
import { SidebarTodo } from "../../src/feature-plugins/sidebar/todo"

const color = RGBA.fromInts(200, 200, 200)
const todos = [
  "Refactor the authentication middleware so that tokens are refreshed before expiry",
  "Add integration tests covering the new session restore flow across reconnects",
  "Update the configuration documentation to describe every new sidebar option",
].map((content) => ({ content, status: "pending" }))
const servers = Array.from({ length: 12 }, (_, i) => ({ name: `server-${i}`, status: { status: "connected" } }))
const context = {
  theme: { text: { base: color, muted: color, feedback: { success: { base: color }, warning: { base: color } } } },
  storage: { store: () => [{ open: true }, async () => {}] },
  data: {
    location: { mcp: { server: { list: () => servers } } },
    session: {
      get: () => ({}),
      message: {
        list: () => [
          {
            type: "assistant",
            content: [{ type: "tool", name: "todowrite", state: { status: "completed", input: { todos } } }],
          },
        ],
      },
    },
  },
} as unknown as Context

// Lays `section` out as the sidebar does, above a plugin section that can shrink. Returns the lines above that section.
async function above(section: () => JSX.Element) {
  const app = await testRender(
    () => (
      <scrollbox flexGrow={1} minHeight={0}>
        <box flexShrink={0} gap={1} paddingRight={1}>
          {section()}
          <box flexGrow={1} minHeight={0}>
            <text>NEXT</text>
            <scrollbox flexGrow={1} minHeight={0}>
              {Array.from({ length: 60 }, (_, i) => (
                <text>row {i}</text>
              ))}
            </scrollbox>
          </box>
        </box>
      </scrollbox>
    ),
    { width: 38, height: 30 },
  )
  try {
    await app.renderOnce()
    const lines = app
      .captureCharFrame()
      .split("\n")
      .map((line) => line.replace("█", "").trimEnd())
    return lines.slice(
      0,
      lines.findIndex((line) => line.includes("NEXT")),
    )
  } finally {
    app.renderer.destroy()
  }
}

test("a section that can shrink does not squeeze the todos above it", async () => {
  const lines = await above(() => <SidebarTodo context={context} sessionID="ses_test" />)
  const text = lines.join(" ").replace(/\s+/g, " ")
  expect(text).toContain("Todo")
  for (const todo of todos) expect(text).toContain(todo.content)
  expect(lines.at(-1)).toBe("")
})

test("a section that can shrink does not squeeze the MCP servers above it", async () => {
  const lines = await above(() => <SidebarMcp context={context} sessionID="ses_test" />)
  expect(lines[0]).toContain("MCP")
  for (const [index, server] of servers.entries()) expect(lines[index + 1]).toContain(server.name)
  expect(lines.at(-1)).toBe("")
})
