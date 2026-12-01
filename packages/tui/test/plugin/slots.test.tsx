/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import type { AssistantMessage, ToolPart, UserMessage } from "@opencode-ai/sdk/v2"
import type { TuiHostSlotMap } from "@opencode-ai/plugin/tui"
import { createSlot, createSolidSlotRegistry, testRender, useRenderer } from "@opentui/solid"
import { onMount } from "solid-js"
import { createSlots } from "../../src/plugin/slots"

type Slots = {
  prompt: {}
}

const message: UserMessage = {
  id: "message",
  sessionID: "session",
  role: "user",
  time: { created: 0 },
  agent: "build",
  model: { providerID: "provider", modelID: "model" },
}

const tool: ToolPart = {
  id: "part",
  sessionID: "session",
  messageID: "message",
  type: "tool",
  callID: "call",
  tool: "bash",
  state: { status: "completed", input: {}, output: "ok", title: "bash", metadata: {}, time: { start: 0, end: 1 } },
}

const assistant: AssistantMessage = {
  id: "assistant",
  sessionID: "session",
  role: "assistant",
  time: { created: 0 },
  parentID: "message",
  modelID: "model",
  providerID: "provider",
  mode: "build",
  agent: "build",
  path: { cwd: "/", root: "/" },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
}

test("replace slot mounts plugin content once", async () => {
  let mounts = 0

  const Probe = () => {
    onMount(() => {
      mounts += 1
    })
    return <box />
  }

  const App = () => {
    const registry = createSolidSlotRegistry<Slots>(useRenderer(), {})
    const Slot = createSlot(registry)
    registry.register({ id: "plugin", slots: { prompt: () => <Probe /> } })

    return (
      <Slot name="prompt" mode="replace">
        <box />
      </Slot>
    )
  }

  const app = await testRender(() => <App />)
  try {
    expect(mounts).toBe(1)
  } finally {
    app.renderer.destroy()
  }
})

test("transcript slots pass typed data to a plugin once", async () => {
  let mounts = 0
  const seen: string[] = []

  const Probe = () => {
    onMount(() => {
      mounts += 1
    })
    return <box />
  }

  const App = () => {
    const registry = createSolidSlotRegistry<Pick<TuiHostSlotMap, "session_message" | "session_tool">>(useRenderer(), {})
    const Slot = createSlot(registry)
    registry.register({
      id: "plugin",
      slots: {
        session_message(_context, props) {
          seen.push(props.message.id)
          return <Probe />
        },
        session_tool(_context, props) {
          seen.push(props.part.tool)
          return <Probe />
        },
      },
    })

    return (
      <>
        <Slot name="session_message" mode="replace" message={message}>
          <Probe />
        </Slot>
        <Slot name="session_tool" mode="replace" message={assistant} part={tool}>
          <Probe />
        </Slot>
      </>
    )
  }

  const app = await testRender(() => <App />)
  try {
    expect(seen).toEqual(["message", "bash"])
    expect(mounts).toBe(2)
  } finally {
    app.renderer.destroy()
  }
})

test("transcript wrappers give one plugin the existing message and tool children", async () => {
  let mounts = 0
  const seen: string[] = []

  const Probe = () => {
    onMount(() => {
      mounts += 1
    })
    return <box />
  }

  const App = () => {
    const slots = createSlots()
    const host = slots.setup({ renderer: useRenderer(), theme: {} } as never)
    host.register({
      id: "plugin",
      slots: {
        session_message(_context, props) {
          seen.push(props.message.id)
          return <box border={true}>{props.children}</box>
        },
        session_tool(_context, props) {
          seen.push(props.part.tool)
          return <box border={true}>{props.children}</box>
        },
      },
    })
    return (
      <>
        <slots.Wrap name="session_message" message={message}>
          <Probe />
        </slots.Wrap>
        <slots.Wrap name="session_tool" message={assistant} part={tool}>
          <Probe />
        </slots.Wrap>
      </>
    )
  }

  const app = await testRender(() => <App />)
  try {
    expect(seen).toEqual(["message", "bash"])
    expect(mounts).toBe(2)
  } finally {
    app.renderer.destroy()
  }
})

test("transcript wrappers preserve native children without a plugin", async () => {
  let mounts = 0

  const Probe = () => {
    onMount(() => {
      mounts += 1
    })
    return <box />
  }

  const App = () => {
    const slots = createSlots()
    slots.setup({ renderer: useRenderer(), theme: {} } as never)
    return (
      <slots.Wrap name="session_message" message={message}>
        <Probe />
      </slots.Wrap>
    )
  }

  const app = await testRender(() => <App />)
  try {
    expect(mounts).toBe(1)
  } finally {
    app.renderer.destroy()
  }
})
