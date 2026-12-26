/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { RGBA, TextRenderable, type Renderable } from "@opentui/core"
import { testRender } from "@opentui/solid"
import type { Context } from "@opencode/plugin/tui/context"
import { createSignal } from "solid-js"
import { PromptFooter } from "../../src/feature-plugins/prompt/footer"
import { context as SessionContext } from "../../src/routes/session/render-context"

test("prompt footer separates simultaneous subagent, shell, and usage status", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const subdued = RGBA.fromInts(100, 100, 100)
  const dispatched: [string, string | undefined][] = []
  const [activeSubagent, setActiveSubagent] = createSignal(true)
  const context = {
    location: { directory: "/workspace" },
    theme: {
      text: {
        base: color,
        muted: subdued,
      },
    },
    keymap: {
      shortcuts: (id: string) =>
        id === "session.child.first" ? ["ctrl+j"] : id === "command.palette.show" ? ["ctrl+p"] : [],
      dispatch: (id: string, input?: string) => dispatched.push([id, input]),
    },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session", "child"],
        status: (id: string) => (id === "child" && activeSubagent() ? "running" : "idle"),
        get: () => ({ id: "session", location: { directory: "/workspace" } }),
        cost: () => 1,
        message: { list: () => [] },
      },
      job: { list: () => [] },
      shell: {
        list: () => [{ metadata: { sessionID: "session" } }],
      },
      location: {
        model: { list: () => [] },
      },
    },
  } as unknown as Context
  const app = await testRender(
    () => <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} />,
    {
      width: 80,
      height: 2,
    },
  )

  try {
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("ctrl+j 1 subagent · 1 shell · $1.00")
    expect(app.captureCharFrame()).toContain("ctrl+p commands")

    await app.mockMouse.moveTo(2, 0)
    const live = app.renderer.root.getChildren()[0]?.getChildren()[0]?.getChildren()[0]
    expect(live).toBeInstanceOf(TextRenderable)
    expect((live as TextRenderable).fg.toInts()).toEqual(color.toInts())

    await app.mockMouse.click(2, 0)
    await app.mockMouse.click(9, 0)
    await app.mockMouse.click(23, 0)
    expect(dispatched).toEqual([
      ["session.child.first", "subagents"],
      ["session.child.first", "subagents"],
      ["session.child.first", "subagents"],
    ])

    setActiveSubagent(false)
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("ctrl+j 1 shell · $1.00")
    await app.mockMouse.click(2, 0)
    await app.mockMouse.click(9, 0)
    expect(dispatched.slice(-2)).toEqual([
      ["session.child.first", "shell"],
      ["session.child.first", "shell"],
    ])
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer can hide details", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const context = {
    location: { directory: "/workspace" },
    theme: {
      text: {
        base: color,
        muted: color,
      },
    },
    keymap: {
      shortcuts: (id: string) => {
        if (id === "command.palette.show") return ["ctrl+p"]
        if (id === "agent.cycle") return ["shift+tab"]
        return []
      },
    },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "running",
        get: () => ({ id: "session", location: { directory: "/workspace" } }),
        cost: () => 1,
        message: {
          list: () => [
            {
              id: "message",
              type: "assistant",
              model: { providerID: "provider", id: "model" },
              tokens: { input: 1_000, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            },
          ],
        },
      },
      job: { list: () => [] },
      shell: { list: () => [] },
      location: {
        model: { list: () => [{ providerID: "provider", id: "model", limit: { context: 10_000 } }] },
      },
    },
  } as unknown as Context
  const [showDetails, setShowDetails] = createSignal(true)
  const [sessionID, setSessionID] = createSignal<string | undefined>("session")
  const app = await testRender(
    () => (
      <box width="100%" flexDirection="row" justifyContent="space-between" gap={2}>
        <PromptFooter context={context} sessionID={sessionID()} mode="normal" showDetails={showDetails()} />
      </box>
    ),
    {
      width: 80,
      height: 1,
    },
  )

  try {
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("1.0K (10%) · $1.00")
    expect(app.captureCharFrame()).toContain("ctrl+p commands")

    setShowDetails(false)
    await app.renderOnce()
    const frame = app.captureCharFrame()
    expect(frame).not.toContain("1.0K (10%)")
    expect(frame).not.toContain("$1.00")
    expect(frame).not.toContain("ctrl+p commands")

    setSessionID(undefined)
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("shift+tab agents")
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer can hide shortcut hints", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: color } },
    keymap: {
      shortcuts: (id: string) => {
        if (id === "command.palette.show") return ["ctrl+p"]
        if (id === "agent.cycle") return ["shift+tab"]
        return []
      },
    },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "idle",
        get: () => ({ id: "session", location: { directory: "/workspace" } }),
        cost: () => 0,
        message: { list: () => [] },
      },
      job: { list: () => [] },
      shell: { list: () => [] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context
  const [hints, setHints] = createSignal(true)
  const app = await testRender(
    () => (
      <box width="100%" flexDirection="row" justifyContent="space-between" gap={2}>
        <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} hints={hints()} />
      </box>
    ),
    { width: 80, height: 1 },
  )

  try {
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("shift+tab agents")
    expect(app.captureCharFrame()).toContain("ctrl+p commands")

    setHints(false)
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("shift+tab agents")
    expect(app.captureCharFrame()).not.toContain("ctrl+p commands")
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer shows the session's goal without its objective and opens it on click", async () => {
  const muted = RGBA.fromInts(100, 100, 100)
  const warning = RGBA.fromInts(200, 200, 0)
  const goal = {
    id: "goal",
    objective: "Make the test suite pass",
    status: "active",
    rounds: 3,
    maxRounds: 50,
    boot: "boot",
    updatedAt: 0,
  }
  const fetched = Promise.resolve(goal)
  const changed: ((event: { data: { sessionID: string; goal: unknown } }) => void)[] = []
  const dialogs: unknown[] = []
  const context = {
    location: { directory: "/workspace" },
    theme: {
      text: {
        base: RGBA.fromInts(200, 200, 200),
        muted,
        feedback: { warning: { base: warning }, success: { base: muted } },
      },
    },
    keymap: { shortcuts: () => [] },
    ui: { dialog: { show: (render: unknown) => dialogs.push(render) }, toast: { show: () => {} } },
    client: {
      rpc: () => ({
        get: () => fetched,
        events: { on: (_name: string, handler: (typeof changed)[number]) => (changed.push(handler), () => {}) },
      }),
    },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "idle",
        get: () => ({ id: "session", location: { directory: "/workspace" } }),
        cost: () => 0,
        message: { list: () => [] },
      },
      job: { list: () => [] },
      shell: { list: () => [] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context
  const app = await testRender(
    () => <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} />,
    { width: 80, height: 2 },
  )

  try {
    // The footer fetches the goal from the goal plugin's RPC.
    await fetched
    await app.renderOnce()
    const frame = app.captureCharFrame()
    expect(frame).toContain("◎ goal")
    // The objective and any round count live in the dialog, not the footer.
    expect(frame).not.toContain("Make the test suite pass")
    expect(frame).not.toMatch(/\d+\/\d+/)
    expect(findText(app.renderer.root, "◎ goal")?.fg.toInts()).toEqual(muted.toInts())

    await app.mockMouse.click(2, 0)
    expect(dialogs).toHaveLength(1)
    await app.mockMouse.moveTo(70, 1)

    // Then it follows the plugin's changes for this Session only.
    const change = (sessionID: string, next: unknown) =>
      changed.forEach((handler) => handler({ data: { sessionID, goal: next } }))
    change("session", { ...goal, status: "paused", reason: "Stopped by the user" })
    change("other", null)
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("◎ goal paused")
    expect(findText(app.renderer.root, "◎ goal paused")?.fg.toInts()).toEqual(warning.toInts())

    change("session", null)
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("goal")
  } finally {
    app.renderer.destroy()
  }
})

function findText(node: Renderable, text: string): TextRenderable | undefined {
  if (node instanceof TextRenderable && node.plainText.includes(text)) return node
  return node
    .getChildren()
    .map((child) => findText(child, text))
    .find((found) => found !== undefined)
}

test("prompt footer counts scripts, subagents with jobs, and shells and opens the subagents tab", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const dispatched: [string, string | undefined][] = []
  const sessions: Record<string, { id: string; parentID?: string; location: { directory: string } }> = {
    session: { id: "session", location: { directory: "/workspace" } },
    child: { id: "child", parentID: "session", location: { directory: "/workspace" } },
    running: { id: "running", parentID: "session", location: { directory: "/workspace" } },
  }
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: color } },
    keymap: {
      shortcuts: (id: string) => (id === "session.child.first" ? ["ctrl+j"] : []),
      dispatch: (id: string, input?: string) => dispatched.push([id, input]),
    },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session", "child", "running"],
        status: (id: string) => (id === "running" ? "running" : "idle"),
        get: (id: string) => sessions[id],
        cost: () => 0,
        message: { list: () => [] },
      },
      job: {
        list: () => [
          { kind: "codemode", id: "cm_main", sessionID: "session", status: "running", time: { started: 1 } },
          { kind: "codemode", id: "cm_child", sessionID: "child", status: "running", time: { started: 1 } },
        ],
      },
      shell: { list: () => [{ metadata: { sessionID: "session" } }, { metadata: { sessionID: "session" } }] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context
  const app = await testRender(
    () => <PromptFooter context={context} sessionID="session" mode="normal" showDetails={false} />,
    { width: 80, height: 2 },
  )

  try {
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("ctrl+j 1 script · 2 subagents · 2 shells")
    await app.mockMouse.click(2, 0)
    expect(dispatched).toEqual([["session.child.first", "subagents"]])
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer counts running image and video jobs", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const job = (kind: string, id: string) => ({ kind, id, sessionID: "session" })
  const script = job("codemode", "cm_1")
  const [jobs, setJobs] = createSignal([
    script,
    job("image", "image_1"),
    job("video", "video_1"),
    job("video", "video_2"),
  ])
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: color } },
    keymap: {
      shortcuts: (id: string) => (id === "session.child.first" ? ["ctrl+j"] : []),
      dispatch: () => {},
    },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "idle",
        get: () => ({ id: "session", location: { directory: "/workspace" } }),
        cost: () => 0,
        message: { list: () => [] },
      },
      job: { list: jobs },
      shell: { list: () => [] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context
  const app = await testRender(
    () => <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} />,
    { width: 80, height: 2 },
  )

  try {
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("ctrl+j 1 script · 1 image · 2 videos")

    setJobs([script])
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("ctrl+j 1 script")
    expect(app.captureCharFrame()).not.toContain("image")
    expect(app.captureCharFrame()).not.toContain("video")
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer shows warm cache hit % and subagent cost breakdown", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const subdued = RGBA.fromInts(100, 100, 100)
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: subdued } },
    keymap: { shortcuts: () => [], dispatch: () => {} },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "idle",
        get: () => ({ id: "session", location: { directory: "/workspace" }, cost: 1.0 }),
        cost: () => 1.45,
        message: {
          list: () => [
            {
              id: "m1",
              type: "assistant",
              model: { providerID: "opencode", id: "deepseek-v4.1-flash" },
              tokens: { input: 500, output: 100, reasoning: 0, cache: { read: 99_500, write: 0 } },
            },
          ],
        },
      },
      job: { list: () => [] },
      shell: { list: () => [] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context

  const app = await testRender(
    () => <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} />,
    { width: 100, height: 2 },
  )
  try {
    await app.renderOnce()
    const frame = app.captureCharFrame()
    expect(frame).toContain("$1.45")
    expect(frame).toContain("99.5% cache")
    expect(frame).toContain("$0.45 sub")
    expect(frame).not.toContain("+$0.45 sub")
  } finally {
    app.renderer.destroy()
  }
})

test("prompt footer sheds usage extras to fit the session pane, not the terminal", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: color } },
    keymap: { shortcuts: (id: string) => (id === "command.palette.show" ? ["ctrl+p"] : []), dispatch: () => {} },
    client: { rpc: () => ({ get: () => Promise.resolve(null), events: { on: () => () => {} } }) },
    data: {
      on: () => () => {},
      session: {
        family: () => ["session"],
        status: () => "idle",
        get: () => ({ id: "session", location: { directory: "/workspace" }, cost: 1.0 }),
        cost: () => 1.45,
        message: {
          list: () => [
            {
              id: "m1",
              type: "assistant",
              model: { providerID: "opencode", id: "deepseek-v4.1-flash" },
              tokens: { input: 500, output: 100, reasoning: 0, cache: { read: 99_500, write: 0 } },
            },
          ],
        },
      },
      job: { list: () => [] },
      shell: { list: () => [] },
      location: { model: { list: () => [] } },
    },
  } as unknown as Context
  // A 120-column terminal with the sidebar open leaves the session about 80 columns, 76 of content.
  const session = { width: 76 } as NonNullable<Parameters<typeof SessionContext.Provider>[0]["value"]>

  const app = await testRender(
    () => (
      <SessionContext.Provider value={session}>
        <PromptFooter context={context} sessionID="session" mode="normal" showDetails={true} />
      </SessionContext.Provider>
    ),
    { width: 120, height: 2 },
  )
  try {
    await app.renderOnce()
    const frame = app.captureCharFrame()
    expect(frame).toContain("$1.45")
    expect(frame).toContain("ctrl+p commands")
    expect(frame).not.toContain("$0.45 sub")
  } finally {
    app.renderer.destroy()
  }
})
