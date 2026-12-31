import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import * as Open from "@opencode/util/open"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_user_link",
  title: "User link",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const url =
  "https://example.com/some/really/long/path/segment/that/keeps/going/and/going/index.html?query=value&other=1"
const messages = [
  { type: "user", id: "msg_link_a", text: `Read ${url}. Then reply`, time: { created: 1 } },
] as SessionMessageInfo[]

const browserEnv = [
  "BROWSER",
  "DISPLAY",
  "WAYLAND_DISPLAY",
  "WSL_DISTRO_NAME",
  "SSH_CONNECTION",
  "SSH_TTY",
  "SSH_CLIENT",
]
const originalEnv = browserEnv.map((key) => [key, process.env[key]] as const)

// Whether a link opens or is copied depends on the machine, so start each test from a local desktop.
beforeEach(() => {
  browserEnv.forEach((key) => delete process.env[key])
  process.env.DISPLAY = ":0"
})

afterEach(() => {
  originalEnv.forEach(([key, value]) => {
    if (value === undefined) delete process.env[key]
    if (value !== undefined) process.env[key] = value
  })
})

function linkFixture(data = messages) {
  return createAppFixture({
    width: 64,
    height: 30,
    config: { animations: false, session: { verbosity: "medium" }, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: (request) => {
      if (request.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (request.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (request.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (request.pathname !== `/api/session/${session.id}/message`) return
      return json({ data, cursor: {} })
    },
  })
}

test("a wrapped URL in a user message opens in full from any row without the message dialog", async () => {
  // The app opens links in the system browser, which a test must not launch.
  using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
  await using setup = await linkFixture()
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Then reply"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const rows = setup.captureCharFrame().split("\n")
  const head = rows.findIndex((row) => row.includes("https://example"))
  const tail = rows.findIndex((row) => row.includes("other=1"))
  expect(tail).toBeGreaterThan(head)
  const headX = rows[head]!.indexOf("https://example")
  const tailX = rows[tail]!.indexOf("other=1")
  expect(setup.renderer.getLinkAt(headX, head)).toBe(url)
  expect(setup.renderer.getLinkAt(tailX, tail)).toBe(url)
  // Punctuation after the URL is plain text.
  expect(setup.renderer.getLinkAt(tailX + "other=1".length, tail)).toBeNull()

  await setup.mockMouse.click(tailX, tail)
  await setup.waitForVisualIdle({ quietFrames: 3 })
  expect(openSpy.mock.calls).toEqual([[url]])
  expect(setup.captureCharFrame()).not.toContain("Message Actions")

  setup.renderer.clearSelection()
  await setup.mockMouse.click(rows[tail]!.indexOf("Then reply") + 2, tail)
  await setup.waitForFrame((frame) => frame.includes("Message Actions"))
  expect(openSpy).toHaveBeenCalledTimes(1)
})

test("clicking a URL over SSH without a display copies it instead of opening a browser on the host", async () => {
  delete process.env.DISPLAY
  process.env.SSH_CONNECTION = "10.0.0.2 50000 10.0.0.1 22"
  using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
  await using setup = await linkFixture()
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Then reply"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const rows = setup.captureCharFrame().split("\n")
  const head = rows.findIndex((row) => row.includes("https://example"))
  await setup.mockMouse.click(rows[head]!.indexOf("https://example"), head)
  await setup.waitForFrame((frame) => frame.includes("Copied URL"))
  expect(openSpy).not.toHaveBeenCalled()
})

test("a plain click on a Link in the transcript opens it once and a drag does not open it", async () => {
  using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
  await using setup = await linkFixture([
    {
      type: "assistant",
      id: "msg_link_limit",
      agent: "build",
      model: { id: "big-pickle", providerID: "opencode" },
      content: [],
      error: { type: "provider.free-limit", message: "Free usage limit reached" },
      time: { created: 1, completed: 2 },
    },
  ] as SessionMessageInfo[])
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("opencode.ai/go"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const rows = setup.captureCharFrame().split("\n")
  const row = rows.findIndex((line) => line.includes("opencode.ai/go"))
  const x = rows[row]!.indexOf("opencode.ai/go")

  await setup.mockMouse.drag(x - 6, row, x + 3, row)
  expect(openSpy).not.toHaveBeenCalled()

  setup.renderer.clearSelection()
  await setup.mockMouse.click(x + 1, row)
  expect(openSpy).toHaveBeenCalledTimes(1)
  expect(openSpy.mock.calls[0]![0]).toStartWith("https://opencode.ai/go?")
})
