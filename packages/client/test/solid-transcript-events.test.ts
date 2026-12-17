import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent } from "../src/promise"

// Drives the events that write transcript rows through createData and pins the projected messages.
function setup(input: { omitToolFileData?: boolean; transcript?: object[] } = {}) {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => Response.json({ data: input.transcript ?? [], cursor: {} }),
  })
  const root = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      omitToolFileData: input.omitToolFileData,
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  let seq = 0
  const emit = (type: string, data: object, created = seq + 10) => {
    const event = {
      id: `evt_${++seq}`,
      created,
      type,
      durable: { aggregateID: "ses_stream", seq, version: 1 },
      data: { sessionID: "ses_stream", assistantMessageID: "msg_a1", ordinal: 0, ...data },
    } as OpenCodeEvent
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  const messages = () => root.data.session.message.list("ses_stream")
  // What each event changed in the transcript, so a delta that a later event overwrites is still pinned.
  const trace: { event: string; changes: Record<string, unknown> }[] = []
  const last = { leaves: flatten(messages()) }
  const record = (type: string, data: object, created?: number) => {
    emit(type, data, created)
    const leaves = flatten(messages())
    trace.push({ event: type, changes: changes(last.leaves, leaves) })
    last.leaves = leaves
  }
  return { ...root, emit: record, messages, trace }
}

// Leaf values of the transcript by path, such as "0.content.1.text". Empty arrays and objects are leaves too.
function flatten(value: unknown, path = "", out = new Map<string, unknown>()) {
  if (typeof value !== "object" || value === null) return out.set(path, value)
  const entries = Object.entries(value)
  if (entries.length === 0) return out.set(path || "transcript", Array.isArray(value) ? "[]" : "{}")
  entries.forEach(([key, item]) => flatten(item, path ? `${path}.${key}` : key, out))
  return out
}

function changes(before: Map<string, unknown>, after: Map<string, unknown>) {
  const set = [...after].filter(([path, value]) => !before.has(path) || !Object.is(before.get(path), value))
  const removed = [...before.keys()].filter((path) => !after.has(path)).map((path) => [path, "(removed)"] as const)
  return Object.fromEntries([...set, ...removed])
}

const step = (id: string, started: number) => ({
  assistantMessageID: id,
  agent: "build",
  model: { providerID: "provider", id: "model" },
  credentialID: "cred",
  snapshot: `snap_${id}`,
  started,
})
const file = { type: "file", mime: "image/png", uri: "data:image/png;base64,AAAA" }

test("streaming events build the assistant transcript", async () => {
  const { data, emit, trace, messages, dispose } = setup()
  try {
    await data.session.message.sync("ses_stream")
    emit("session.step.started", step("msg_a1", 1))
    emit("session.step.streamed", {})
    emit("session.step.first-token", {})
    emit("session.reasoning.started", { native: { signature: "r1" } })
    emit("session.reasoning.delta", { delta: "Think" })
    emit("session.reasoning.delta", { delta: "ing" })
    emit("session.reasoning.ended", { text: "Thinking.", native: { signature: "r1-final" } })
    emit("session.text.started", {})
    emit("session.text.delta", { delta: "Hel" })
    emit("session.text.delta", { delta: "lo" })
    emit("session.text.ended", { text: "Hello!" })
    emit("session.tool.input.started", { id: "call_1", name: "read" })
    emit("session.tool.input.delta", { id: "call_1", delta: '{"pa' })
    emit("session.tool.input.delta", { id: "call_1", delta: 'th":1}' })
    emit("session.tool.input.ended", { id: "call_1", text: '{"path":1}' })
    emit("session.tool.called", { id: "call_1", input: { path: 1 }, executed: false, native: { a: 1 } })
    emit("session.tool.progress", { id: "call_1", metadata: { pct: 50 } })
    // Input deltas apply only while input streams.
    emit("session.tool.input.delta", { id: "call_1", delta: "late" })
    // Input ends only while it streams.
    emit("session.tool.input.ended", { id: "call_1", text: "late" })
    emit("session.tool.success", {
      id: "call_1",
      metadata: { pct: 100 },
      content: [{ type: "text", text: "ok" }, file],
      executed: true,
      native: { b: 2 },
    })
    emit("session.tool.input.started", { id: "call_2", name: "bash" })
    emit("session.tool.input.delta", { id: "call_2", delta: "ls" })
    // Progress applies only once the tool runs.
    emit("session.tool.progress", { id: "call_2", metadata: { early: true } })
    emit("session.tool.failed", {
      id: "call_2",
      error: { type: "unknown", message: "boom" },
      metadata: {},
      executed: false,
    })
    emit("session.tool.input.started", { id: "call_3", name: "bash" })
    emit("session.tool.called", { id: "call_3", input: { cmd: "x" }, executed: true })
    emit("session.tool.failed", {
      id: "call_3",
      error: { type: "unknown", message: "late" },
      metadata: { m: 1 },
      content: [file],
      executed: false,
      native: { c: 3 },
    })
    // Events for parts that are not open are ignored.
    emit("session.tool.success", { id: "call_2", metadata: {}, content: [{ type: "text", text: "no" }] })
    emit("session.tool.progress", { id: "missing", metadata: {} })
    emit("session.retry.scheduled", { attempt: 2, at: 99, error: { type: "unknown", message: "retry" } })
    emit("session.step.ended", {
      finish: "stop",
      rawFinish: "end_turn",
      native: { n: 1 },
      cost: 0.5,
      tokens: { input: 1, output: 2, reasoning: 0, cache: { read: 0, write: 0 } },
      snapshot: "snap_end",
    })
    // A second step reuses the first message's agent row only when its id matches.
    emit("session.step.started", { ...step("msg_a2", 50), snapshot: undefined })
    emit("session.step.failed", {
      assistantMessageID: "msg_a2",
      error: { type: "unknown", message: "fail" },
      cost: 1,
      tokens: { input: 3, output: 4, reasoning: 0, cache: { read: 0, write: 0 } },
    })
    emit("session.retry.scheduled", {
      assistantMessageID: "msg_a2",
      attempt: 1,
      at: 55,
      error: { type: "unknown", message: "wait" },
    })
    emit("session.step.started", step("msg_a2", 60))
    emit("session.step.failed", {
      assistantMessageID: "msg_a2",
      error: { type: "unknown", message: "again" },
      finish: "length",
    })
    // A step that starts while another is open completes the open one.
    emit("session.step.started", step("msg_a3", 70))
    emit("session.step.started", step("msg_a4", 80))
    expect(trace).toMatchSnapshot()
    expect(messages()).toMatchSnapshot()
  } finally {
    dispose()
  }
})

test("tool file data is emptied when omitToolFileData is set", async () => {
  const { data, emit, messages, dispose } = setup({ omitToolFileData: true })
  try {
    await data.session.message.sync("ses_stream")
    emit("session.step.started", step("msg_a1", 1))
    emit("session.tool.input.started", { id: "call_1", name: "read" })
    emit("session.tool.called", { id: "call_1", input: {}, executed: true })
    emit("session.tool.success", { id: "call_1", metadata: {}, content: [file], executed: false })
    emit("session.tool.input.started", { id: "call_2", name: "read" })
    emit("session.tool.failed", {
      id: "call_2",
      error: { type: "unknown", message: "x" },
      metadata: {},
      content: [file],
    })
    emit("session.tool.input.started", { id: "call_3", name: "read" })
    emit("session.tool.failed", { id: "call_3", error: { type: "unknown", message: "y" }, metadata: {} })
    expect(messages()).toMatchSnapshot()
  } finally {
    dispose()
  }
})

test("streaming events for an unknown message are dropped", async () => {
  const { data, emit, messages, dispose } = setup()
  try {
    await data.session.message.sync("ses_stream")
    emit("session.step.started", step("msg_a1", 1))
    for (const [type, extra] of [
      ["session.step.streamed", {}],
      ["session.step.first-token", {}],
      ["session.text.started", {}],
      ["session.reasoning.started", {}],
      ["session.tool.input.started", { id: "t", name: "n" }],
      ["session.retry.scheduled", { attempt: 1, at: 1, error: { type: "unknown", message: "r" } }],
      ["session.step.ended", { finish: "stop", cost: 0, tokens: {} }],
    ] as const)
      emit(type, { ...extra, assistantMessageID: "msg_other" })
    expect(messages()).toMatchSnapshot()
  } finally {
    dispose()
  }
})

test("deltas wait for the full text of a part that was open when read", async () => {
  const { data, emit, trace, messages, dispose } = setup({
    transcript: [
      {
        id: "msg_a1",
        type: "assistant",
        agent: "build",
        model: { providerID: "provider", id: "model" },
        content: [
          { type: "reasoning", text: "" },
          { type: "text", text: "" },
        ],
        time: { created: 1 },
      },
    ],
  })
  try {
    await data.session.message.sync("ses_stream")
    emit("session.reasoning.delta", { delta: "missed" })
    emit("session.text.delta", { delta: "missed" })
    emit("session.reasoning.ended", { text: "Full thought." })
    emit("session.text.ended", { text: "Full text." })
    expect(trace).toMatchSnapshot()
    expect(messages()).toMatchSnapshot()
  } finally {
    dispose()
  }
})

test("shell, synthetic and compaction events add their rows", async () => {
  const { data, emit, trace, messages, dispose } = setup()
  try {
    // Before the transcript is read, ended and delta events have nothing to change.
    emit("session.shell.ended", { shell: { id: "sh_0", status: "exited", exit: 0 }, output: "early" })
    emit("session.compaction.delta", { text: "early" })
    await data.session.message.sync("ses_stream")
    emit("session.synthetic", { text: "Note", description: "a note", metadata: { k: 1 } })
    emit("session.shell.started", {
      shell: { id: "sh_1", command: "ls", status: "running", metadata: {} },
    })
    emit("session.shell.started", {
      shell: { id: "sh_2", command: "sleep 9", status: "running", metadata: { background: true } },
    })
    emit("session.shell.ended", { shell: { id: "sh_1", status: "exited", exit: 0 }, output: "a\nb" })
    emit("session.shell.ended", { shell: { id: "sh_missing", status: "exited", exit: 1 }, output: "x" })
    emit("session.compaction.started", { reason: "auto" })
    emit("session.compaction.delta", { text: "Sum" })
    emit("session.compaction.delta", { text: "mary" })
    emit("session.compaction.ended", {
      reason: "auto",
      model: { providerID: "provider", id: "model" },
      credentialID: "cred",
      native: { n: 1 },
      text: "Summary.",
      cost: 0.1,
      tokens: { input: 1, output: 1, reasoning: 0, cache: { read: 0, write: 0 } },
    })
    // A delta or end with no running compaction.
    emit("session.compaction.delta", { text: "stray" })
    emit("session.compaction.ended", { reason: "manual", text: "Appended.", cost: 0, tokens: {} })
    emit("session.compaction.started", { reason: "manual", inputID: "msg_in_1" })
    emit("session.compaction.failed", {
      reason: "manual",
      inputID: "msg_in_1",
      error: { type: "unknown", message: "no" },
      cost: 0,
      tokens: {},
    })
    emit("session.compaction.failed", { reason: "auto", error: { type: "unknown", message: "alone" } })
    expect(trace).toMatchSnapshot()
    expect(messages()).toMatchSnapshot()
  } finally {
    dispose()
  }
})
