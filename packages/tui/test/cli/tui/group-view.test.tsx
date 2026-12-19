import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import FastCheck from "fast-check"
import { createSignal, type JSX } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
import { addDefaultParsers, TextRenderable } from "@opentui/core"
import parsers from "../../../src/parsers-config"
import type { SessionMessageAssistant, SessionMessageInfo } from "@opencode/client"
import { ConfigProvider } from "../../../src/config"
import { ThemeProvider } from "../../../src/context/theme"
import { SessionGroupView } from "../../../src/routes/session/group-view"
import { createTimelineAnchors, groupID, type AnchorTarget } from "../../../src/routes/session/anchors"
import { context } from "../../../src/routes/session/render-context"
import type { SessionEntry, SessionGroup } from "../../../src/routes/session/grouping/session"
import { reduceSessionRows } from "../../../src/routes/session/rows"
import { emptyThemeSource } from "../../fixture/fixture"
import { descendants } from "../../fixture/media"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

test("retains nested expansion state and registers exact headers and parts", async () => {
  addDefaultParsers(parsers.parsers)
  const anchors = createTimelineAnchors()
  const [expanded, setExpanded] = createStore<Record<string, boolean>>({})
  const config = createTuiResolvedConfig({ animations: false })
  const messages = new Map<string, SessionMessageAssistant>(
    ["a", "b"].map((id) => [
      id,
      {
        id,
        type: "assistant",
        agent: "build",
        model: { providerID: "fixture", id: "fixture" },
        time: { created: 0, completed: 2 },
        content: [
          {
            type: "tool",
            id: `read-${id}`,
            name: "read",
            time: { created: 0, completed: 2 },
            state: { status: "completed", input: { path: id }, content: [{ type: "text", text: id }], metadata: {} },
          },
          { type: "reasoning", text: "**Reset title**\n\nReset thought body", time: { created: 0, completed: 2 } },
        ],
      },
    ]),
  )
  const [row, setRow] = createStore<SessionGroup>({
    type: "group",
    kind: "exploration",
    size: 2,
    completed: true,
    pending: [],
    children: [
      {
        type: "group",
        kind: "exploration",
        size: 2,
        children: [
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "a", partID: "read-a" } } },
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "b", partID: "read-b" } } },
        ],
      },
    ],
  })
  let target: TextRenderable | undefined
  const app = await mount({
    row,
    anchors,
    config,
    expanded: (id) => expanded[id],
    setExpanded: (id, value) => setExpanded(id, value),
    message: (id) => messages.get(id),
    entry: (entry) =>
      entry.type === "part" && entry.ref.messageID === "b" ? (
        <text ref={(node) => (target = node)}>Target B</text>
      ) : (
        <text>A wrapped entry with enough text to occupy more than one terminal line</text>
      ),
  })
  app.renderer.start()
  const outerID = groupID(row, 0)
  const inner = row.children[0]
  if (inner.type !== "group") throw new Error("Missing nested group")
  const innerID = groupID(inner, 1)
  if (!outerID || !innerID) throw new Error("Missing group IDs")
  const outer: AnchorTarget = { type: "group", groupID: outerID }
  const nested: AnchorTarget = { type: "group", groupID: innerID }
  const a: AnchorTarget = { type: "part", ref: { messageID: "a", partID: "read-a" } }
  const b: AnchorTarget = { type: "part", ref: { messageID: "b", partID: "read-b" } }
  try {
    await app.waitForFrame((frame) => frame.includes("Explored"))
    expect(app.captureCharFrame()).not.toContain("Target B")
    expect(anchors.get(b)).toBeUndefined()
    expect(anchors.get(nested)).toBeUndefined()
    await app.mockMouse.click(4, anchors.get(outer)?.node.y ?? -1)
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("Target B")
    expect(expanded[outerID]).toBe(true)
    expect(anchors.get(outer)).toBeDefined()
    await app.mockMouse.click(4, anchors.get(nested)?.node.y ?? -1)
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("Target B")
    expect(expanded[innerID]).toBe(true)
    expect(anchors.get(b)?.node.y).toBe(target?.y)
    expect(anchors.get(b)?.node.y).toBeGreaterThan(anchors.get(a)?.node.y ?? Infinity)
    expect(anchors.get(nested)).toBeDefined()
    expect(app.captureCharFrame().match(/Image previews/g)?.length).toBe(1)
    setExpanded(outerID, false)
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("Target B")
    expect(anchors.get(b)).toBeUndefined()
    expect(anchors.get(outer)).toBeDefined()
    expect(expanded[innerID]).toBe(true)
    setExpanded(outerID, true)
    await app.renderOnce()
    setRow(
      reconcile({
        type: "group",
        kind: "exploration",
        size: 2,
        completed: true,
        pending: [],
        children: [
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "a", partID: "read-a" } } },
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "b", partID: "read-b" } } },
        ],
      }),
    )
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("Target B")
    expect(anchors.get(b)?.node.y).toBe(target?.y)
    setRow(
      reconcile({
        type: "group",
        kind: "reasoning",
        size: 2,
        completed: true,
        children: [
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "a", partID: "reasoning:0" } } },
          { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "b", partID: "reasoning:0" } } },
        ],
      }),
    )
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("Thought")
    expect(app.captureCharFrame()).not.toContain("Reset thought body")
    const thinkingID = groupID(row, 0)
    if (!thinkingID) throw new Error("Missing thinking group ID")
    setExpanded(thinkingID, true)
    await app.waitForFrame((frame) => frame.includes("Reset thought body"))
    expect(app.captureCharFrame()).toContain("Reset thought body")
  } finally {
    app.renderer.destroy()
  }
  expect(anchors.list()).toEqual([])
})

test("expanded instructions stay adjacent to their summary and each other", async () => {
  const anchors = createTimelineAnchors()
  const [expanded, setExpanded] = createStore<Record<string, boolean>>({})
  const messages: SessionMessageInfo[] = ["AGENTS.md", "packages/tui/AGENTS.md"].map((path) => ({
    type: "synthetic",
    id: path,
    text: "Instructions",
    description: `Loaded ${path}`,
    metadata: { instruction: { paths: [path] } },
    time: { created: 1 },
  }))
  const row: SessionGroup = {
    type: "group",
    kind: "instructions",
    size: messages.length,
    completed: true,
    children: messages.map((message) => ({
      type: "entry",
      size: 1,
      entry: { type: "message", messageID: message.id },
    })),
  }
  const app = await mount({
    row,
    anchors,
    config: createTuiResolvedConfig({ animations: false }),
    expanded: (id) => expanded[id],
    setExpanded: (id, value) => setExpanded(id, value),
    message: (id) => messages.find((message) => message.id === id),
    entry: (entry) => <text>{entry.type === "message" ? `Loaded ${entry.messageID}` : ""}</text>,
  })
  try {
    app.renderer.start()
    await app.waitForFrame((frame) => frame.includes("Instructions: 2 files"))
    expect(app.captureCharFrame()).not.toContain("Loaded AGENTS.md")
    await app.mockMouse.click(4, anchors.get({ type: "group", groupID: groupID(row, 0)! })?.node.y ?? -1)
    await app.renderOnce()
    expect(
      app
        .captureCharFrame()
        .split("\n")
        .map((line) => line.trim())
        .join("\n"),
    ).toContain("◈ Instructions: 2 files\nLoaded AGENTS.md\nLoaded packages/tui/AGENTS.md")
  } finally {
    app.renderer.destroy()
  }
})

test("a low activity group with nothing finished stays collapsed behind a status", async () => {
  const config = createTuiResolvedConfig({ animations: false })
  const shell = (id: string) => ({
    type: "tool" as const,
    id,
    name: "shell",
    time: { created: 0 },
    state: { status: "running" as const, input: {}, metadata: {} },
  })
  const message: SessionMessageAssistant = {
    id: "a",
    type: "assistant",
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    time: { created: 0 },
    content: [shell("one"), shell("two")],
  }
  const app = await mount({
    row: {
      type: "group",
      kind: "activity",
      size: 2,
      completed: false,
      pending: [],
      children: ["one", "two"].map((partID) => ({
        type: "entry" as const,
        size: 1,
        entry: { type: "part" as const, ref: { messageID: "a", partID } },
      })),
    },
    anchors: createTimelineAnchors(),
    config,
    expanded: () => false,
    setExpanded: () => {},
    message: () => message,
    entry: (entry) => <text>{entry.type === "part" ? `Shell ${entry.ref.partID}` : ""}</text>,
  })
  try {
    app.renderer.start()
    await app.waitForFrame((frame) => frame.includes("Running command…"))
    expect(app.captureCharFrame()).not.toContain("Shell one")
    expect(app.captureCharFrame()).not.toContain("Shell two")
  } finally {
    app.renderer.destroy()
  }
})

test("failed low activity uses a disclosure icon and keeps details expandable", async () => {
  const config = createTuiResolvedConfig({ animations: false })
  const anchors = createTimelineAnchors()
  const [expanded, setExpanded] = createStore<Record<string, boolean>>({})
  const message: SessionMessageAssistant = {
    id: "a",
    type: "assistant",
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    time: { created: 0, completed: 2 },
    content: [
      {
        type: "tool",
        id: "failed-shell",
        name: "shell",
        time: { created: 0, completed: 2 },
        state: { status: "error", input: {}, error: { type: "Fixture", message: "command failed" } },
      },
    ],
  }
  const row: SessionGroup = {
    type: "group",
    kind: "activity",
    size: 1,
    completed: true,
    pending: [],
    children: [{ type: "entry", size: 1, entry: { type: "part", ref: { messageID: "a", partID: "failed-shell" } } }],
  }
  const app = await mount({
    row,
    anchors,
    config,
    expanded: (id) => expanded[id],
    setExpanded: (id, value) => setExpanded(id, value),
    message: () => message,
    entry: () => <text>command failed</text>,
  })
  try {
    app.renderer.start()
    await app.waitForFrame((frame) => frame.includes("1 command"))
    expect(app.captureCharFrame()).toContain("+ 1 command")
    expect(app.captureCharFrame()).not.toContain("command failed")
    await app.mockMouse.click(4, anchors.get({ type: "group", groupID: groupID(row, 0)! })?.node.y ?? -1)
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("− 1 command")
    expect(app.captureCharFrame()).toContain("command failed")
  } finally {
    app.renderer.destroy()
  }
})

// With rich media, a collapsed activity group shows its tools' media in one strip; dev shows none there.
test("each tool's media shows once, in its group's strip or under the tool, however groups expand", async () => {
  // A permission blocks only a running tool.
  const tool = FastCheck.record({
    name: FastCheck.constantFrom("shell", "read", "grep"),
    state: FastCheck.constantFrom("done", "running", "blocked"),
  })
  await FastCheck.assert(
    FastCheck.asyncProperty(
      FastCheck.array(tool, { minLength: 1, maxLength: 6 }),
      FastCheck.boolean(),
      FastCheck.func(FastCheck.boolean()),
      async (tools, rich, expanded) => {
        const message = (done: boolean): SessionMessageAssistant => ({
          ...{ id: "a", type: "assistant", agent: "build", model: { providerID: "fixture", id: "fixture" } },
          time: { created: 0 },
          content: tools.map((tool, index) => ({
            ...{ type: "tool", id: `t${index}`, name: tool.name, time: { created: 0 } },
            state:
              done || tool.state === "done"
                ? { status: "completed", input: {}, content: [{ type: "text", text: "done" }] }
                : { status: "running", input: {}, metadata: {} },
          })),
        })
        const [current, setCurrent] = createSignal(message(false))
        const group = reduceSessionRows([current()], new Set(), false, "low").find((row) => row.type === "group")
        if (group?.kind !== "activity") throw new Error("Missing activity group")
        const pending = tools.flatMap((tool, index) => (tool.state === "blocked" ? [`a/t${index}`] : []))
        const row = { ...group, pending: pending.map((ref) => ({ messageID: "a", partID: ref.slice(2) })) }
        const app = await mount({
          ...{ row, expanded, setExpanded: () => {}, message: () => current(), anchors: createTimelineAnchors() },
          config: createTuiResolvedConfig({ animations: false, experimental: { rich_media: rich } }),
          // An entry that shows its own media lists it as a strip does.
          entry: (entry, images) => (
            <text>{entry.type === "part" && images !== false ? `Image previews a/${entry.ref.partID}` : ""}</text>
          ),
        })
        const texts = () => descendants(app.renderer.root).filter((node) => node instanceof TextRenderable)
        const strips = () => texts().filter((node) => node.plainText.startsWith("Image"))
        const shown = () =>
          strips()
            .flatMap((node) => node.plainText.trim().split(" ").slice(2))
            .toSorted()
        const hidden = !rich && !expanded(groupID(row, 0)!, row.kind)
        const expected = tools.map((_, index) => `a/t${index}`).filter((ref) => !hidden || pending.includes(ref))
        try {
          await app.renderOnce()
          expect(shown()).toEqual(expected)

          // Finishing the tools keeps each strip shown, the same strip.
          const before = strips()
          setCurrent(message(true))
          await app.renderOnce()
          expect(shown()).toEqual(expected)
          expect(before.filter((node) => !strips().includes(node))).toEqual([])
        } finally {
          app.renderer.destroy()
        }
      },
    ),
    { numRuns: 20 },
  )
})

test("a plain click inside an expanded thought body collapses the group", async () => {
  addDefaultParsers(parsers.parsers)
  const anchors = createTimelineAnchors()
  const [expanded, setExpanded] = createStore<Record<string, boolean>>({})
  const config = createTuiResolvedConfig({ animations: false })
  const messages = new Map<string, SessionMessageAssistant>([
    [
      "a",
      {
        id: "a",
        type: "assistant",
        agent: "build",
        model: { providerID: "fixture", id: "fixture" },
        time: { created: 0, completed: 2 },
        content: [
          { type: "reasoning", text: "**Plan**\n\nThought body target", time: { created: 0, completed: 2 } },
        ],
      },
    ],
  ])
  const row: SessionGroup = {
    type: "group",
    kind: "reasoning",
    size: 1,
    completed: true,
    children: [
      { type: "entry", size: 1, entry: { type: "part", ref: { messageID: "a", partID: "reasoning:0" } } },
    ],
  }
  const app = await mount({
    row,
    anchors,
    config,
    expanded: (id) => expanded[id],
    setExpanded: (id, value) => setExpanded(id, value),
    message: (id) => messages.get(id),
    entry: () => <text>Thought body target</text>,
  })
  app.renderer.start()
  const group = groupID(row, 0)
  if (!group) throw new Error("Missing group id")
  try {
    await app.waitForFrame((frame) => frame.includes("Thought"))
    expect(app.captureCharFrame()).not.toContain("Thought body target")

    await app.mockMouse.click(4, anchors.get({ type: "group", groupID: group })?.node.y ?? -1)
    await app.renderOnce()
    expect(expanded[group]).toBe(true)
    expect(app.captureCharFrame()).toContain("Thought body target")

    const rows = app.captureCharFrame().split("\n")
    const y = rows.findIndex((line) => line.includes("Thought body target"))
    expect(y).toBeGreaterThanOrEqual(0)
    await app.mockMouse.click(rows[y]!.indexOf("Thought body target"), y)
    await app.renderOnce()
    expect(expanded[group]).toBe(false)
    expect(app.captureCharFrame()).not.toContain("Thought body target")
  } finally {
    app.renderer.destroy()
  }
})

function mount(input: {
  row: SessionGroup
  anchors: ReturnType<typeof createTimelineAnchors>
  config: ReturnType<typeof createTuiResolvedConfig>
  expanded: (id: string) => boolean
  setExpanded: (id: string, value: boolean) => void
  message: (id: string) => SessionMessageInfo | undefined
  entry: (entry: SessionEntry, images?: boolean) => JSX.Element
}) {
  return testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={input.config}>
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <context.Provider
              value={{
                width: 40,
                terminal: { width: 40, height: 24 },
                sessionID: "fixture",
                anchors: input.anchors,
                groupExpanded: input.expanded,
                setGroupExpanded: input.setExpanded,
                thinkingMode: () => "hide",
                markdownMode: () => "rendered",
                groupExploration: () => true,
                legacyTurns: () => false,
                diffWrapMode: () => "word",
                models: () => [],
                messageIndex: () => undefined,
                config: input.config,
                mutatePending: async () => true,
                pendingDelivery: () => undefined,
                find: { pattern: () => undefined, current: () => undefined, counted: () => {}, located: () => {} },
              }}
            >
              <box paddingTop={2}>
                <SessionGroupView
                  row={input.row}
                  message={input.message}
                  images={(tools) => (
                    <text>
                      Image previews{" "}
                      {tools()
                        .map((tool) => `${tool.messageID}/${tool.part.id}`)
                        .join(" ")}
                    </text>
                  )}
                  entry={input.entry}
                />
              </box>
            </context.Provider>
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 40, height: 24 },
  )
}
