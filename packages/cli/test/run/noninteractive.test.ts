import { afterEach, describe, expect, mock, spyOn, test, type Mock } from "bun:test"
import {
  ClientError,
  OpenCode,
  type EventSubscribeOutput,
  type ExperimentalJobListOutput,
  type PermissionReplyInput,
  type PermissionRequest,
  type SessionActiveOutput,
  type SessionInboxListOutput,
  type SessionMessageAssistantTool,
  type SessionMessageInfo,
} from "@opencode/client/promise"
import { runNonInteractivePrompt } from "../../src/run/noninteractive"

type V2Event = EventSubscribeOutput
type FormInfo = Extract<V2Event, { type: "form.created" }>["data"]["form"]
const location = { directory: "/work tree", workspaceID: "wrk_1" }

function ok<T>(data: T) {
  return Promise.resolve(data)
}

function form(id: string, sessionID: string): FormInfo {
  return {
    id,
    sessionID,
    title: "Input requested",
    fields: [{ key: "authorization", type: "external", url: "https://example.com/form" }],
  }
}

function formCreated(info: FormInfo, eventLocation = location): V2Event {
  return { id: `evt_${info.id}`, created: 0, type: "form.created", location: eventLocation, data: { form: info } }
}

function prompted(inboxID: string): V2Event {
  return {
    id: "evt_prompted",
    created: 0,
    type: "session.inbox.delivered",
    durable: { aggregateID: "ses_1", seq: 0, version: 1 },
    data: { sessionID: "ses_1", inboxID },
  }
}

function settled(outcome: "success" | "interrupted" = "success"): V2Event {
  if (outcome === "interrupted")
    return {
      id: "evt_interrupted",
      created: 0,
      type: "session.execution.interrupted",
      durable: { aggregateID: "ses_1", seq: 1, version: 1 },
      data: { sessionID: "ses_1", reason: "user" },
    }
  return {
    id: "evt_succeeded",
    created: 0,
    type: "session.execution.succeeded",
    durable: { aggregateID: "ses_1", seq: 1, version: 1 },
    data: { sessionID: "ses_1" },
  }
}

const tokens = { input: 1, output: 1, reasoning: 0, cache: { read: 0, write: 0 } }

function stepStarted(assistantMessageID = "msg_assistant"): V2Event {
  return {
    id: `evt_step_started_${assistantMessageID}`,
    created: 1,
    type: "session.step.started",
    durable: { aggregateID: "ses_1", seq: 1, version: 1 },
    data: {
      started: 1,
      sessionID: "ses_1",
      assistantMessageID,
      agent: "build",
      model: { providerID: "test", id: "test-model" },
    },
  }
}

function stepEnded(assistantMessageID = "msg_assistant"): V2Event {
  return {
    id: `evt_step_ended_${assistantMessageID}`,
    created: 4,
    type: "session.step.ended",
    durable: { aggregateID: "ses_1", seq: 4, version: 1 },
    data: { sessionID: "ses_1", assistantMessageID, finish: "stop", cost: 0, tokens },
  }
}

function textEnded(assistantMessageID: string, text: string, ordinal = 0): V2Event {
  return {
    id: `evt_text_${assistantMessageID}_${ordinal}`,
    created: 2,
    type: "session.text.ended",
    durable: { aggregateID: "ses_1", seq: 2, version: 1 },
    data: { sessionID: "ses_1", assistantMessageID, ordinal, text },
  }
}

function retryScheduled(assistantMessageID = "msg_assistant"): V2Event {
  return {
    id: `evt_retry_${assistantMessageID}`,
    created: 3,
    type: "session.retry.scheduled",
    durable: { aggregateID: "ses_1", seq: 3, version: 1 },
    data: {
      sessionID: "ses_1",
      assistantMessageID,
      at: 2003,
      attempt: 2,
      error: { type: "provider.transport", message: "Recovered transport error" },
    },
  }
}

function hostedToolEvents(assistantMessageID = "msg_assistant", id = "call_h"): V2Event[] {
  return [
    {
      id: `evt_call_${id}`,
      created: 2,
      type: "session.tool.called",
      durable: { aggregateID: "ses_1", seq: 2, version: 1 },
      data: { sessionID: "ses_1", assistantMessageID, id, input: {}, executed: true },
    },
    {
      id: `evt_ok_${id}`,
      created: 2,
      type: "session.tool.success",
      durable: { aggregateID: "ses_1", seq: 2, version: 2 },
      data: { sessionID: "ses_1", assistantMessageID, id, executed: true, content: [{ type: "text", text: "hit" }] },
    },
  ]
}

function recoveredWith(content: Extract<SessionMessageInfo, { type: "assistant" }>["content"]) {
  return (messageID: string) =>
    recoveredMessages("succeeded")(messageID).map((message) =>
      message.id === "msg_assistant" && message.type === "assistant" ? { ...message, content } : message,
    )
}

function stepFailed(message: string): V2Event {
  return {
    id: "evt_step_failed",
    created: 2,
    type: "session.step.failed",
    durable: { aggregateID: "ses_1", seq: 2, version: 1 },
    data: {
      sessionID: "ses_1",
      assistantMessageID: "msg_assistant",
      error: { type: "provider.transport", message },
    },
  }
}

function executionFailed(message: string): V2Event {
  return {
    id: "evt_execution_failed",
    created: 3,
    type: "session.execution.failed",
    durable: { aggregateID: "ses_1", seq: 3, version: 1 },
    data: {
      sessionID: "ses_1",
      error: { type: "provider.transport", message },
    },
  }
}

function idleMessage(outcome: "succeeded" | "failed" | "interrupted", id = "msg_idle") {
  return {
    id,
    type: "idle",
    outcome,
    ...(outcome === "failed" ? { error: { type: "provider.transport", message: "Execution failed" } } : {}),
    time: { created: 5 },
  } satisfies SessionMessageInfo
}

// A step that failed and was retried, followed by the step that recovered.
function recoveredMessages(outcome: "succeeded" | "failed" | "interrupted") {
  return (messageID: string): SessionMessageInfo[] => [
    idleMessage(outcome),
    {
      id: "msg_recovered",
      type: "assistant",
      agent: "build",
      model: { providerID: "test", id: "test-model" },
      content: [{ type: "text", text: "Recovered answer" }],
      finish: "stop",
      time: { created: 3, completed: 4 },
    },
    {
      id: "msg_assistant",
      type: "assistant",
      agent: "build",
      model: { providerID: "test", id: "test-model" },
      content: [],
      finish: "error",
      error: { type: "provider.transport", message: "Recovered transport error" },
      time: { created: 2, completed: 3 },
    },
    { id: messageID, type: "user", text: "hello", time: { created: 1 } },
  ]
}

function jsonLines(stdout: string) {
  return stdout
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line))
}

function failedTool(inboxID: string): V2Event[] {
  return [
    prompted(inboxID),
    {
      id: "evt_failed_tool_input",
      created: 1,
      type: "session.tool.input.started",
      durable: { aggregateID: "ses_1", seq: 1, version: 1 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_failed_tool",
        id: "call_failed_tool",
        name: "shell",
      },
    },
    {
      id: "evt_failed_tool_called",
      created: 2,
      type: "session.tool.called",
      durable: { aggregateID: "ses_1", seq: 2, version: 1 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_failed_tool",
        id: "call_failed_tool",
        input: { command: "printf partial && false" },
        executed: true,
      },
    },
    {
      id: "evt_failed_tool_progress",
      created: 3,
      type: "session.tool.progress",
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_failed_tool",
        id: "call_failed_tool",
        metadata: { checkpoint: 1 },
      },
    },
    {
      id: "evt_failed_tool_terminal",
      created: 4,
      type: "session.tool.failed",
      durable: { aggregateID: "ses_1", seq: 4, version: 2 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_failed_tool",
        id: "call_failed_tool",
        error: { type: "unknown", message: "tool failed" },
        metadata: { checkpoint: 1 },
        content: [{ type: "text", text: "partial output" }],
        executed: true,
      },
    },
    settled(),
  ]
}

function successfulGrep(inboxID: string): V2Event[] {
  const text = "Found 2 matches\n/src/a.ts:\n  Line 1: needle\n/src/b.ts:\n  Line 2: needle"
  return [
    prompted(inboxID),
    {
      id: "evt_grep_input",
      created: 1,
      type: "session.tool.input.started",
      durable: { aggregateID: "ses_1", seq: 1, version: 1 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_grep",
        id: "call_grep",
        name: "grep",
      },
    },
    {
      id: "evt_grep_called",
      created: 2,
      type: "session.tool.called",
      durable: { aggregateID: "ses_1", seq: 2, version: 1 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_grep",
        id: "call_grep",
        input: { pattern: "needle" },
        executed: true,
      },
    },
    {
      id: "evt_grep_success",
      created: 3,
      type: "session.tool.success",
      durable: { aggregateID: "ses_1", seq: 3, version: 2 },
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_grep",
        id: "call_grep",
        metadata: { matches: 2 },
        content: [{ type: "text", text }],
        executed: false,
      },
    },
    settled(),
  ]
}

// Runs one non-interactive prompt against a mocked SDK. `turn` produces the
// live events the prompt admission triggers, keyed by the generated message ID.
async function run(input: {
  turn: (inboxID: string) => V2Event[]
  pendingForms?: FormInfo[]
  pendingPermissions?: PermissionRequest[]
  auto?: boolean
  standalone?: boolean
  format?: "default" | "json"
  cancel?: (input: { sessionID: string; formID: string }) => Promise<void>
  renderTool?: (part: SessionMessageAssistantTool) => Promise<void>
  renderToolError?: (part: SessionMessageAssistantTool) => Promise<void>
  messages?: (inboxID: string) => SessionMessageInfo[]
  /** `consumed` resolves once the run has handled every event of the turn. */
  wait?: (consumed: Promise<void>) => Promise<void>
  jobs?: () => ExperimentalJobListOutput
  /** `emit` sends further live events, for state that changes as the run reads it. */
  inbox?: (sessionID: string, emit: (...events: V2Event[]) => void) => SessionInboxListOutput
  active?: () => SessionActiveOutput
  inboxGrace?: number
  terminalDelay?: number
  signal?: AbortSignal
}) {
  const sdk = OpenCode.make({ baseUrl: "https://opencode.test" })
  const values: V2Event[] = [{ id: "evt_connected", type: "server.connected", data: {} }]
  let wake: (() => void) | undefined
  const wait = Promise.withResolvers<void>()
  const consumed = Promise.withResolvers<void>()
  let promptID: string | undefined
  const stream = (async function* (): AsyncGenerator<V2Event, void, unknown> {
    while (true) {
      const value = values.shift()
      if (!value) {
        if (promptID) consumed.resolve()
        await new Promise<void>((resolve) => {
          wake = resolve
        })
        continue
      }
      if (value.type.startsWith("session.execution.")) {
        if (input.terminalDelay) await Bun.sleep(input.terminalDelay)
        setTimeout(wait.resolve, 0)
      }
      yield value
    }
  })()
  spyOn(sdk.event, "subscribe").mockImplementation((() => stream) as typeof sdk.event.subscribe)
  spyOn(sdk.permission, "list").mockImplementation(() => ok(input.pendingPermissions ?? []) as never)
  spyOn(sdk.permission, "reply").mockImplementation(() => ok(undefined) as never)
  spyOn(sdk.session.form, "list").mockImplementation(
    (request) => ok(input.pendingForms?.filter((item) => item.sessionID === request.sessionID) ?? []) as never,
  )
  spyOn(sdk.form, "list").mockImplementation(
    () =>
      ok({
        location: { ...location, project: { id: "proj_1", directory: location.directory } },
        data: input.pendingForms?.filter((item) => item.sessionID === "global") ?? [],
      }) as never,
  )
  spyOn(sdk.session.form, "cancel").mockImplementation((request) => (input.cancel?.(request) ?? ok(undefined)) as never)
  spyOn(sdk.experimental.session, "wait").mockImplementation(() => input.wait?.(consumed.promise) ?? wait.promise)
  spyOn(sdk.experimental.job, "list").mockImplementation((async () => input.jobs?.() ?? []) as never)
  spyOn(sdk.experimental.job, "cancel").mockImplementation(() => ok(undefined) as never)
  spyOn(sdk.session, "active").mockImplementation((async () => input.active?.() ?? {}) as never)
  const emit = (...events: V2Event[]) => {
    values.push(...events)
    wake?.()
    wake = undefined
  }
  spyOn(sdk.session.inbox, "list").mockImplementation(
    (async (request: { sessionID: string }) => input.inbox?.(request.sessionID, emit) ?? []) as never,
  )
  spyOn(sdk.session.inbox, "cancel").mockImplementation(() => ok(undefined))
  spyOn(sdk.session, "interrupt").mockImplementation(() => ok({ interrupted: true }) as never)
  spyOn(sdk.shell, "remove").mockImplementation(() => ok(undefined) as never)
  spyOn(sdk.session, "get").mockImplementation(
    ({ sessionID }) => ok({ id: sessionID, parentID: sessionID === "ses_child" ? "ses_1" : undefined }) as never,
  )
  spyOn(sdk.message, "list").mockImplementation(() => {
    const id = promptID ?? "msg_prompt"
    return ok({
      data: input.messages?.(id) ?? [{ id, type: "user", text: "hello", time: { created: 1 } }],
      cursor: {},
    })
  })
  spyOn(sdk.session, "prompt").mockImplementation((request) => {
    const messageID = request.id ?? "msg_prompt"
    promptID = messageID
    values.push(...input.turn(messageID))
    wake?.()
    wake = undefined
    return ok({ id: messageID, sessionID: "ses_1", time: { created: 1 } }) as never
  })
  await runNonInteractivePrompt({
    client: sdk,
    sessionID: "ses_1",
    location,
    message: "hello",
    files: [],
    thinking: false,
    format: input.format ?? "default",
    auto: input.auto ?? false,
    standalone: input.standalone ?? false,
    signal: input.signal ?? new AbortController().signal,
    renderTool: input.renderTool ?? (() => Promise.resolve()),
    renderToolError: input.renderToolError ?? (() => Promise.resolve()),
    inboxGrace: input.inboxGrace,
  })
  return sdk
}

async function capture(input: Parameters<typeof run>[0]) {
  const stdout: string[] = []
  const stderr: string[] = []
  const exitCode = process.exitCode
  const stdoutWrite = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    stdout.push(String(chunk))
    return true
  })
  const stderrWrite = spyOn(process.stderr, "write").mockImplementation((chunk) => {
    stderr.push(String(chunk))
    return true
  })
  try {
    const sdk = await run(input)
    return { stdout: stdout.join(""), stderr: stderr.join(""), exitCode: process.exitCode, sdk }
  } finally {
    process.exitCode = exitCode ?? 0
    stdoutWrite.mockRestore()
    stderrWrite.mockRestore()
  }
}

afterEach(() => {
  mock.restore()
  process.exitCode = 0
})

function shellJob(id: string, command: string): ExperimentalJobListOutput[number] {
  return { kind: "shell", id, sessionID: "ses_1", status: "running", shellID: id, command, time: { started: 1 } }
}

const subagentJob: ExperimentalJobListOutput[number] = {
  kind: "subagent",
  id: "ses_child",
  sessionID: "ses_1",
  status: "running",
  childSessionID: "ses_child",
  agent: "explore",
  description: "scan repo",
  time: { started: 1 },
}

function permission(id: string, sessionID: string): PermissionRequest {
  return { id, sessionID, action: "shell", resources: ["touch x"] }
}

// `step` is the assistant message whose tool call asks.
function asked(id: string, sessionID: string, step?: string): V2Event {
  const source = step ? { source: { type: "tool" as const, messageID: step, id: "call_1" } } : {}
  const data = { ...permission(id, sessionID), ...source }
  return { id: `evt_${id}`, created: 1, type: "permission.asked", location, data }
}

// The permission requests a run answers, in order.
async function answered(turn: (inboxID: string) => V2Event[], auto = false) {
  const output = await capture({ auto, turn, wait: (consumed) => consumed })
  const replies = output.sdk.permission.reply as unknown as Mock<(request: PermissionReplyInput) => void>
  return replies.mock.calls.map((call) => [call[0].requestID, call[0].decision])
}

function childCreated(sessionID: string): V2Event {
  return {
    id: `evt_created_${sessionID}`,
    created: 1,
    type: "session.created",
    durable: { aggregateID: sessionID, seq: 0, version: 1 },
    data: { sessionID, projectID: "proj_1", location, parentID: "ses_1", slug: sessionID },
  } as V2Event
}

function jobUpdated(info: ExperimentalJobListOutput[number]): V2Event {
  return { id: `evt_job_${info.id}`, created: 1, type: "experimental.job.updated", data: { info } }
}

// A subagent's report, queued and then delivered.
function notice(inboxID: string, childID: string): V2Event[] {
  return [
    {
      id: `evt_enqueued_${inboxID}`,
      created: 1,
      type: "session.inbox.enqueued",
      durable: { aggregateID: "ses_1", seq: 1, version: 1 },
      data: {
        sessionID: "ses_1",
        inboxID,
        item: { type: "synthetic", payload: { text: "report", metadata: { childID } }, delivery: "steer" },
      },
    },
    prompted(inboxID),
  ]
}

describe("runNonInteractivePrompt", () => {
  test("keeps formatted tool output and compact tool metadata in JSON", async () => {
    const output = await capture({ format: "json", turn: successfulGrep })
    const events = output.stdout
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line))

    expect(events).toHaveLength(1)
    expect(events[0]).toMatchObject({
      type: "tool_use",
      part: {
        tool: "grep",
        state: {
          status: "completed",
          output: expect.stringContaining("Found 2 matches"),
          metadata: {
            metadata: { matches: 2 },
            content: [{ type: "text", text: expect.stringContaining("/src/a.ts") }],
          },
        },
      },
    })
    expect(events[0].part.state.metadata.metadata).toEqual({ matches: 2 })
    expect(events[0].part.state.metadata.result).toBeUndefined()
  })

  test("uses session.wait then reconciles projected output without a terminal event", async () => {
    const idle = Promise.withResolvers<void>()
    let done = false
    const task = capture({
      format: "json",
      turn: (messageID) => [prompted(messageID)],
      wait: () => idle.promise,
      messages: (messageID) => [
        idleMessage("succeeded"),
        {
          id: "msg_assistant",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test-model" },
          content: [{ type: "text", text: "projected answer" }],
          finish: "stop",
          time: { created: 2, completed: 3 },
        },
        { id: messageID, type: "user", text: "hello", time: { created: 1 } },
      ],
    }).then((output) => {
      done = true
      return output
    })

    await Bun.sleep(0)
    await Bun.sleep(0)
    expect(done).toBe(false)
    idle.resolve()
    const output = await task
    expect(
      output.stdout
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
    ).toEqual([
      expect.objectContaining({ type: "step_start", part: expect.objectContaining({ messageID: "msg_assistant" }) }),
      expect.objectContaining({ type: "text", part: expect.objectContaining({ text: "projected answer" }) }),
    ])
  })

  test("reports usage for a step that ends after the Session goes idle", async () => {
    const tokens = { input: 3, output: 5, reasoning: 7, cache: { read: 11, write: 13 } }
    const assistant = (messageID: string): SessionMessageInfo[] => [
      idleMessage("succeeded"),
      {
        id: "msg_assistant",
        type: "assistant",
        agent: "build",
        model: { providerID: "test", id: "test-model" },
        content: [{ type: "text", text: "done" }],
        finish: "stop",
        cost: 0.25,
        tokens,
        time: { created: 2, completed: 3 },
      },
      { id: messageID, type: "user", text: "hello", time: { created: 1 } },
    ]
    const lines = async (turn: (messageID: string) => V2Event[]) =>
      (await capture({ format: "json", turn, messages: assistant, wait: () => Promise.resolve() })).stdout
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))

    const missed = await lines((messageID) => [prompted(messageID), stepStarted()])
    expect(missed.map((event) => event.type)).toEqual(["step_start", "text", "step_finish"])
    expect(missed[2].part).toMatchObject({ messageID: "msg_assistant", reason: "stop", cost: 0.25, tokens })

    const seen = await lines((messageID) => [
      prompted(messageID),
      stepStarted(),
      {
        id: "evt_step_ended",
        created: 2,
        type: "session.step.ended",
        durable: { aggregateID: "ses_1", seq: 2, version: 1 },
        data: { sessionID: "ses_1", assistantMessageID: "msg_assistant", finish: "stop", cost: 0.25, tokens },
      },
      settled(),
    ])
    expect(seen.filter((event) => event.type === "step_finish")).toHaveLength(1)
  })

  test("reports an observed execution failure before prompt promotion", async () => {
    const output = await capture({
      format: "json",
      turn: () => [executionFailed("instructions unavailable")],
      messages: () => [],
    })

    expect(
      output.stdout
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
    ).toEqual([
      expect.objectContaining({
        type: "error",
        error: { type: "provider.transport", message: "instructions unavailable" },
      }),
    ])
    expect(output.exitCode).toBe(1)
  })

  test("waits for a terminal failure when idle wins before projection", async () => {
    for (const promotedBeforeFailure of [true, false]) {
      const output = await capture({
        format: "json",
        turn: (messageID) => [
          ...(promotedBeforeFailure ? [prompted(messageID)] : []),
          executionFailed("selection unavailable"),
        ],
        messages: (messageID) =>
          promotedBeforeFailure ? [{ id: messageID, type: "user", text: "hello", time: { created: 1 } }] : [],
        wait: () => Promise.resolve(),
        terminalDelay: 10,
      })

      expect(output.exitCode).toBe(1)
      expect(output.stdout).toContain("selection unavailable")
    }
  })

  for (const standalone of [true, false]) {
    test(`${standalone ? "a standalone" : "an attached"} run ${standalone ? "cancels" : "leaves"} MCP input requests in its location`, async () => {
      const cancelled: { sessionID: string; formID: string }[] = []
      const output = await capture({
        format: "json",
        standalone,
        pendingForms: [form("frm_pending", "ses_1"), form("frm_pending_global", "global")],
        turn: (messageID) => [
          formCreated(form("frm_live", "global")),
          formCreated(form("frm_elsewhere", "global"), { ...location, directory: "/elsewhere" }),
          prompted(messageID),
          settled(),
        ],
        cancel: (request) => {
          cancelled.push(request)
          return Promise.resolve()
        },
      })
      // On a shared server, a request from before this prompt belongs to another client too.
      expect(cancelled.map((request) => request.formID).sort()).toEqual(
        standalone ? ["frm_live", "frm_pending", "frm_pending_global"] : [],
      )
      expect(output.exitCode ?? 0).toBe(standalone ? 1 : 0)
      expect(jsonLines(output.stdout).filter((event) => event.type === "error")).toHaveLength(standalone ? 1 : 0)
    })
  }

  test("renders a native terminal failure snapshot when live progress was missed", async () => {
    const rendered: SessionMessageAssistantTool[] = []
    const failed: SessionMessageAssistantTool[] = []
    await capture({
      turn: (inboxID) => failedTool(inboxID).filter((event) => event.type !== "session.tool.progress"),
      renderTool: (part) => {
        rendered.push(part)
        return Promise.resolve()
      },
      renderToolError: (part) => {
        failed.push(part)
        return Promise.resolve()
      },
    })

    expect(rendered).toMatchObject([
      {
        id: "call_failed_tool",
        state: {
          status: "completed",
          metadata: { checkpoint: 1 },
          content: [{ type: "text", text: "partial output" }],
        },
      },
    ])
    expect(failed).toMatchObject([
      {
        id: "call_failed_tool",
        state: {
          status: "error",
          metadata: { checkpoint: 1 },
          content: [{ type: "text", text: "partial output" }],
          error: { message: "tool failed" },
        },
      },
    ])
  })

  test("keeps failed tool partial output out of the JSON tool_use shape", async () => {
    const output = await capture({ format: "json", turn: failedTool })
    const events = output.stdout
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line))

    expect(events).toHaveLength(1)
    expect(events[0]).toMatchObject({
      type: "tool_use",
      part: {
        type: "tool",
        id: "call_failed_tool",
        tool: "shell",
        state: {
          status: "error",
          input: { command: "printf partial && false" },
          error: "tool failed",
        },
      },
    })
    expect(events[0].part.state.output).toBeUndefined()
    expect(events[0].part.state.metadata.metadata).toBeUndefined()
    expect(events[0].part.state.metadata.content).toBeUndefined()
    expect(output.stderr).toBe("")
  })

  test("waits for a background shell and streams the reply it wakes", async () => {
    const lists: ExperimentalJobListOutput[] = [[shellJob("sh_train", "python train.py")], []]
    const output = await capture({
      format: "json",
      jobs: () => lists.shift() ?? [],
      turn: (id) => [
        prompted(id),
        settled(),
        {
          id: "evt_text",
          created: 2,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 2, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "Training finished." },
        },
        settled(),
      ],
    })
    expect(output.stdout).toContain("Training finished.")
  })

  test("waits for a background shell owned by a subagent", async () => {
    const lists: ExperimentalJobListOutput[] = [[{ ...shellJob("sh_test", "pytest"), sessionID: "ses_child" }], []]
    const sdk = await run({
      jobs: () => lists.shift() ?? [],
      turn: (id) => [
        prompted(id),
        settled(),
        {
          id: "evt_child_done",
          created: 2,
          type: "session.execution.succeeded",
          durable: { aggregateID: "ses_child", seq: 1, version: 1 },
          data: { sessionID: "ses_child" },
        },
      ],
    })
    expect(sdk.experimental.job.list).toHaveBeenCalledWith({ sessionID: "ses_1", descendants: true })
    expect(lists).toEqual([])
  })

  test("waits for a subagent's report and the parent turn it triggers before exiting", async () => {
    const lists: ExperimentalJobListOutput[] = [[subagentJob], []]
    const output = await capture({
      format: "json",
      jobs: () => lists.shift() ?? [],
      messages: (messageID) => [
        idleMessage("failed", "msg_report_idle"),
        { id: messageID, type: "user", text: "hello", time: { created: 1 } },
      ],
      turn: (id) => [
        prompted(id),
        settled(),
        {
          id: "evt_report_text",
          created: 2,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 2, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_report_answer", ordinal: 0, text: "Report handled." },
        },
        {
          id: "evt_report_failed",
          created: 3,
          type: "session.execution.failed",
          durable: { aggregateID: "ses_1", seq: 3, version: 1 },
          data: { sessionID: "ses_1", error: { type: "unknown", message: "report turn failed" } },
        },
      ],
    })
    const events = jsonLines(output.stdout)
    expect(events.find((event) => event.type === "background_wait")).toMatchObject({
      jobs: [{ id: "ses_child", kind: "subagent" }],
    })
    expect(output.stdout).toContain("Report handled.")
    // The first turn succeeded; the report-triggered turn decides the exit code.
    expect(output.exitCode).toBe(1)
    expect(events.find((event) => event.type === "error")).toMatchObject({
      error: { message: "Execution failed" },
    })
    expect(lists).toEqual([])
  })

  test("a recovered step failure exits 0, reports its retry once, and still waits for background work", async () => {
    const lists: ExperimentalJobListOutput[] = [[shellJob("sh_train", "python train.py")], []]
    const retry = { attempt: 1, error: { type: "provider.transport", message: "Recovered transport error" } }
    const output = await capture({
      format: "json",
      jobs: () => lists.shift() ?? [],
      messages: recoveredMessages("succeeded"),
      turn: (id) => [
        prompted(id),
        stepStarted(),
        stepFailed("Recovered transport error"),
        {
          id: "evt_retry",
          created: 3,
          type: "session.retry.scheduled",
          durable: { aggregateID: "ses_1", seq: 3, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_assistant", at: 2003, ...retry },
        },
        stepStarted(),
        settled(),
        {
          id: "evt_text",
          created: 4,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 4, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "Training finished." },
        },
        settled(),
      ],
    })
    const events = jsonLines(output.stdout)
    expect(output.exitCode).toBe(0)
    expect(events.filter((event) => event.type === "error" || event.type === "retry")).toEqual([
      { type: "retry", timestamp: 3, sessionID: "ses_1", messageID: "msg_assistant", nextRetryAt: 2003, ...retry },
    ])
    expect(
      events.filter((event) => event.part?.messageID === "msg_assistant" && event.type === "step_start"),
    ).toHaveLength(1)
    expect(events.find((event) => event.type === "background_wait")).toMatchObject({
      jobs: [{ id: "sh_train", kind: "shell" }],
    })
    expect(output.stdout).toContain("Training finished.")
    expect(lists).toEqual([])
  })

  test("drops a retried step's partial text and uncommitted tools, even after usage updates", async () => {
    const rendered: string[] = []
    const output = await capture({
      renderTool: async (part) => void rendered.push(part.id),
      renderToolError: async (part) => void rendered.push(`err:${part.id}`),
      messages: recoveredWith([
        { type: "text", text: "Partial dra" },
        {
          type: "tool",
          id: "call_h",
          name: "web_search",
          executed: true,
          time: { created: 2, ran: 2, completed: 2 },
          state: { status: "completed", input: {}, content: [{ type: "text", text: "hit" }] },
        },
      ]),
      turn: (id) => [
        prompted(id),
        stepStarted(),
        textEnded("msg_assistant", "Partial dra"),
        ...hostedToolEvents(),
        {
          id: "evt_uncalled_fail",
          created: 2,
          type: "session.tool.failed",
          durable: { aggregateID: "ses_1", seq: 2, version: 2 },
          data: {
            sessionID: "ses_1",
            assistantMessageID: "msg_assistant",
            id: "call_bad",
            executed: false,
            error: { type: "tool.input", message: "bad json" },
          },
        },
        stepFailed("Recovered transport error"),
        {
          id: "evt_usage",
          created: 2,
          type: "session.usage.updated",
          data: { sessionID: "ses_1", cost: 0, tokens },
        } as V2Event,
        retryScheduled(),
        stepStarted("msg_recovered"),
        textEnded("msg_recovered", "Recovered answer"),
        stepEnded("msg_recovered"),
        settled(),
      ],
    })
    expect(output.stdout).toContain("Recovered answer")
    expect(output.stdout + output.stderr).not.toContain("Partial dra")
    expect(rendered).toEqual([])
  })

  test("keeps a hosted tool ordered between surrounding text on a successful step", async () => {
    const output = await capture({
      renderTool: async (part) => void process.stdout.write(`TOOL:${part.id}\n`),
      turn: (id) => [
        prompted(id),
        stepStarted(),
        textEnded("msg_assistant", "Before search", 0),
        ...hostedToolEvents(),
        textEnded("msg_assistant", "After search", 1),
        stepEnded(),
        settled(),
      ],
    })
    expect(output.stdout.trim().split(/\r?\n/)).toEqual(["Before search", "TOOL:call_h", "After search"])
  })

  test("reconcile drops superseded trailing text and keeps text before a missed local tool call", async () => {
    const output = await capture({
      renderTool: async (part) => void process.stdout.write(`TOOL:${part.id}\n`),
      messages: recoveredWith([
        { type: "text", text: "Before tool" },
        {
          type: "tool",
          id: "call_local",
          name: "read",
          executed: false,
          time: { created: 2, ran: 2, completed: 2 },
          state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }] },
        },
        { type: "text", text: "Partial dra" },
      ]),
      turn: (id) => [
        prompted(id),
        stepStarted(),
        textEnded("msg_assistant", "Before tool", 0),
        stepFailed("Recovered transport error"),
        stepStarted("msg_recovered"),
        settled(),
      ],
    })
    expect(output.stdout.trim().split(/\r?\n/)).toEqual(["Before tool", "TOOL:call_local", "Recovered answer"])
    expect(output.stdout + output.stderr).not.toContain("Partial dra")
  })

  test("reconcile keeps a successful same-ID retry when its restart events were missed", async () => {
    const output = await capture({
      messages: (messageID) => [
        idleMessage("succeeded"),
        {
          id: "msg_assistant",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test-model" },
          content: [{ type: "text", text: "Recovered same ID" }],
          finish: "stop",
          time: { created: 2, completed: 4 },
        },
        { id: messageID, type: "user", text: "hello", time: { created: 1 } },
      ],
      turn: (id) => [prompted(id), stepStarted(), retryScheduled(), settled()],
    })
    expect(output.stdout.trim()).toBe("Recovered same ID")
  })

  test("prints a failed step's partial text when the failure is not retried", async () => {
    const output = await capture({
      messages: (messageID) => [
        idleMessage("failed"),
        {
          id: "msg_assistant",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test-model" },
          content: [{ type: "text", text: "Before crash" }],
          finish: "error",
          error: { type: "provider.transport", message: "Connection dropped" },
          time: { created: 2, completed: 3 },
        },
        { id: messageID, type: "user", text: "hello", time: { created: 1 } },
      ],
      turn: (id) => [
        prompted(id),
        stepStarted(),
        textEnded("msg_assistant", "Before crash"),
        stepFailed("Connection dropped"),
        settled(),
      ],
    })
    expect(output.stdout).toContain("Before crash")
    expect(output.exitCode).toBe(1)
  })

  test("prints an open step's held output once, in order, before cancellation finishes", async () => {
    const controller = new AbortController()
    const closed = Promise.withResolvers<void>()
    const flushed = Promise.withResolvers<void>()
    const written: string[] = []
    const task = capture({
      signal: controller.signal,
      renderTool: async (part) => {
        written.push(part.id)
        process.stdout.write(`TOOL:${part.id}\n`)
        flushed.resolve()
      },
      cancel: async () => {
        expect(written).toEqual([])
        controller.abort()
      },
      turn: (id) => [
        prompted(id),
        stepStarted("msg_retried"),
        textEnded("msg_retried", "Partial dra"),
        retryScheduled("msg_retried"),
        stepStarted(),
        textEnded("msg_assistant", "Before search"),
        ...hostedToolEvents(),
        formCreated(form("frm_abort", "ses_1")),
      ],
      wait: () => closed.promise,
    })
    // Flushes while cancellation is still waiting for the Session to go idle.
    await flushed.promise
    expect(written).toEqual(["call_h"])
    closed.resolve()
    expect((await task).stdout.trim().split(/\r?\n/)).toEqual(["Before search", "TOOL:call_h"])
  })

  test("prints an open step's held text when the run throws", async () => {
    const stdout: string[] = []
    const write = spyOn(process.stdout, "write").mockImplementation((chunk) => {
      stdout.push(String(chunk))
      return true
    })
    const failed = Promise.withResolvers<void>()
    const task = run({
      cancel: async () => failed.reject(new Error("state unavailable")),
      turn: (id) => [
        prompted(id),
        stepStarted(),
        textEnded("msg_assistant", "Before crash"),
        formCreated(form("frm_fail", "ses_1")),
      ],
      wait: () => failed.promise,
    })
    try {
      await expect(task).rejects.toThrow("state unavailable")
    } finally {
      write.mockRestore()
    }
    expect(stdout.join("").trim()).toBe("Before crash")
  })

  for (const outcome of ["failed", "interrupted"] as const) {
    test(`a final ${outcome} outcome exits 1 with one error when the live event is dropped`, async () => {
      const output = await capture({
        format: "json",
        turn: (id) => [prompted(id)],
        // Without the failed step, so only the idle marker can report the outcome.
        messages: (id) => recoveredMessages(outcome)(id).filter((message) => message.id !== "msg_assistant"),
        wait: () => Promise.resolve(),
      })
      expect(output.exitCode).toBe(1)
      expect(jsonLines(output.stdout).filter((event) => event.type === "error")).toHaveLength(1)
    })
  }

  test("only the first idle marker after the prompt decides the outcome", async () => {
    const output = await capture({
      format: "json",
      turn: (id) => [prompted(id)],
      wait: () => Promise.resolve(),
      messages: (messageID) => [
        idleMessage("failed", "msg_later_idle"),
        { id: "msg_other_prompt", type: "user", text: "another client", time: { created: 6 } },
        ...recoveredMessages("succeeded")(messageID),
        idleMessage("failed", "msg_previous_idle"),
      ],
    })
    expect(output.exitCode).toBe(0)
    expect(output.stdout).not.toContain('"type":"error"')
  })

  test("a prompt left in the inbox by a failure before promotion does not hang", async () => {
    const output = await capture({
      format: "json",
      turn: () => [executionFailed("instructions unavailable")],
      messages: () => [],
      inbox: (sessionID) => (sessionID === "ses_1" ? [{ id: "msg_prompt" } as SessionInboxListOutput[number]] : []),
    })
    expect(output.exitCode).toBe(1)
    expect(jsonLines(output.stdout)).toEqual([
      expect.objectContaining({
        type: "error",
        error: expect.objectContaining({ message: "instructions unavailable" }),
      }),
    ])
  })

  test("keeps waiting when a woken reply moves from the inbox to running between reads", async () => {
    // The wake leaves the inbox as it is read, and its reply runs until the next check.
    let wake: "queued" | "running" | "done" = "queued"
    const output = await capture({
      format: "json",
      inbox: () => {
        if (wake === "queued") wake = "running"
        return []
      },
      active: (): SessionActiveOutput => {
        if (wake !== "running") return {}
        wake = "done"
        return { ses_1: { type: "running" } }
      },
      turn: (id) => [
        prompted(id),
        settled(),
        {
          id: "evt_text",
          created: 2,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 2, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "Shell finished." },
        },
        settled(),
      ],
    })
    expect(output.stdout).toContain("Shell finished.")
  })

  test("exits when an item admitted without a wake is left in the inbox after the Session goes idle", async () => {
    // A notice admitted with `resume: false` after the turn waits for a wake that this run never sends.
    const output = await capture({
      format: "json",
      inboxGrace: 5,
      inbox: (sessionID) =>
        sessionID === "ses_1" ? [{ id: "msg_late_notice" } as SessionInboxListOutput[number]] : [],
      turn: (id) => [
        prompted(id),
        {
          id: "evt_text",
          created: 2,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 2, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "ok" },
        },
        settled(),
      ],
    })
    expect(output.exitCode).toBe(0)
    expect(output.stdout).toContain('"text":"ok"')
  })

  test("waits for the reply an inbox item wakes when its execution starts during the grace", async () => {
    // The item stays queued until its execution starts and delivers it.
    let state: "idle" | "waking" | "delivered" = "idle"
    const output = await capture({
      format: "json",
      // Longer than the test timeout: only the started execution can end this wait.
      inboxGrace: 60_000,
      inbox: (sessionID, emit) => {
        if (sessionID !== "ses_1" || state === "delivered") return []
        if (state === "waking") return [{ id: "msg_notice" } as SessionInboxListOutput[number]]
        state = "waking"
        setTimeout(() => {
          state = "delivered"
          emit(
            {
              id: "evt_woken",
              created: 2,
              type: "session.execution.started",
              durable: { aggregateID: "ses_1", seq: 2, version: 1 },
              data: { sessionID: "ses_1" },
            },
            {
              id: "evt_text",
              created: 3,
              type: "session.text.ended",
              durable: { aggregateID: "ses_1", seq: 3, version: 1 },
              data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "Notice handled." },
            },
            settled(),
          )
        })
        return [{ id: "msg_notice" } as SessionInboxListOutput[number]]
      },
      turn: (id) => [prompted(id), settled()],
    })
    expect(output.stdout).toContain("Notice handled.")
  })

  test("fails the run when a background state read fails instead of treating it as done", async () => {
    await expect(
      run({
        turn: (id) => [prompted(id), settled()],
        active: () => {
          throw new Error("state unavailable")
        },
      }),
    ).rejects.toThrow("state unavailable")
  })

  test("treats a server without the job list endpoint as having no jobs", async () => {
    const output = await capture({
      turn: (id) => [prompted(id), settled()],
      jobs: () => {
        throw new ClientError("UnsupportedContentType", { detail: "text/plain" })
      },
    })
    expect(output.exitCode).toBe(0)
    expect(output.stderr).toBe("")
  })

  test("exits while an older subagent reporting back to the parent is still active", async () => {
    const sdk = await run({
      turn: (id) => [prompted(id), settled()],
      jobs: () => [{ ...subagentJob, time: { started: 0 } }],
      active: () => ({ ses_child: { type: "running" } }),
    })
    expect(sdk.session.interrupt).not.toHaveBeenCalled()
  })

  test("does not wait on a job started before this prompt", async () => {
    // A dev server left running by an earlier turn, as with --continue.
    const output = await capture({
      turn: (id) => [prompted(id), settled()],
      jobs: () => [{ ...shellJob("sh_dev", "bun dev"), time: { started: 0 } }],
    })
    expect(output.exitCode).toBe(0)
    expect(output.stderr).not.toContain("waiting for")
  })

  test("ignores a persistent shell: exits with only one running and waits only for a non-persistent one", async () => {
    const persistent = { ...shellJob("sh_serve", "bun dev"), persistent: true }
    const persistentOnly = await capture({
      format: "json",
      turn: (id) => [prompted(id), settled()],
      jobs: () => [persistent],
    })
    expect(persistentOnly.exitCode ?? 0).toBe(0)
    expect(jsonLines(persistentOnly.stdout).some((event) => event.type === "background_wait")).toBe(false)
    expect(persistentOnly.stderr).toBe("")

    const lists: ExperimentalJobListOutput[] = [[persistent, shellJob("sh_train", "python train.py")], []]
    const output = await capture({
      format: "json",
      jobs: () => lists.shift() ?? [],
      turn: (id) => [
        prompted(id),
        settled(),
        {
          id: "evt_text",
          created: 2,
          type: "session.text.ended",
          durable: { aggregateID: "ses_1", seq: 2, version: 1 },
          data: { sessionID: "ses_1", assistantMessageID: "msg_2", ordinal: 0, text: "Training finished." },
        },
        settled(),
      ],
    })
    expect(jsonLines(output.stdout).find((event) => event.type === "background_wait")).toMatchObject({
      jobs: [{ id: "sh_train", kind: "shell" }],
    })
    expect(output.stdout).toContain("Training finished.")
  })

  test("exits normally after cancelling this prompt's persistent shells, including in a subagent", async () => {
    const persistent = { ...shellJob("sh_serve", "bun dev"), persistent: true }
    const childPersistent = {
      ...shellJob("sh_child_serve", "bun worker"),
      sessionID: "ses_child",
      persistent: true,
    }
    const old = { ...shellJob("sh_old", "bun dev"), persistent: true, time: { started: 0 } }
    const output = await capture({
      turn: (id) => [prompted(id), settled()],
      jobs: () => [old, persistent, childPersistent],
    })
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledTimes(2)
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_serve", quiet: true })
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_child_serve", quiet: true })
    expect(output.sdk.session.prompt).toHaveBeenCalledTimes(1)
    expect(output.sdk.shell.remove).not.toHaveBeenCalled()
  })

  test("exit cleanup cancels persistent shells quietly so no cancelled notice starts another turn", async () => {
    const persistent = { ...shellJob("sh_serve", "bun dev"), persistent: true }
    let turns = 0
    const output = await capture({
      format: "json",
      turn: (id) => {
        turns += 1
        return [prompted(id), settled()]
      },
      jobs: () => [persistent],
    })
    expect(turns).toBe(1)
    expect(output.exitCode ?? 0).toBe(0)
    expect(output.sdk.session.prompt).toHaveBeenCalledTimes(1)
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledTimes(1)
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_serve", quiet: true })
  })

  test("cancels this prompt's persistent shells when the run ends in error", async () => {
    const output = await capture({
      turn: () => [executionFailed("boom")],
      messages: () => [],
      jobs: () => [{ ...shellJob("sh_serve", "bun dev"), persistent: true }],
    })
    expect(output.exitCode).toBe(1)
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledTimes(1)
    expect(output.sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_serve", quiet: true })
  })

  test("cancelling while waiting cancels this prompt's persistent shells through their jobs", async () => {
    const controller = new AbortController()
    const persistent = { ...shellJob("sh_serve", "bun dev"), persistent: true }
    const childPersistent = {
      ...shellJob("sh_child_serve", "bun worker"),
      sessionID: "ses_child",
      persistent: true,
    }
    const all = [persistent, childPersistent, shellJob("sh_train", "python train.py")]
    let reads = 0
    const running = run({
      signal: controller.signal,
      turn: (id) => [prompted(id), settled()],
      jobs: () => (controller.signal.aborted && reads++ > 0 ? [persistent, childPersistent] : all),
    })
    expect(await Promise.race([running.then(() => "exited"), Bun.sleep(20).then(() => "waiting")])).toBe("waiting")
    controller.abort()
    const sdk = await running
    expect(sdk.shell.remove).toHaveBeenCalledWith({ id: "sh_train", location: { directory: "/work tree" } })
    expect(sdk.shell.remove).not.toHaveBeenCalledWith(expect.objectContaining({ id: "sh_serve" }))
    expect(sdk.shell.remove).not.toHaveBeenCalledWith(expect.objectContaining({ id: "sh_child_serve" }))
    expect(sdk.experimental.job.cancel).toHaveBeenCalledTimes(2)
    expect(sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_serve", quiet: true })
    expect(sdk.experimental.job.cancel).toHaveBeenCalledWith({ id: "sh_child_serve", quiet: true })
  })

  test("cancelling while waiting on background work stops the Session and this prompt's jobs", async () => {
    const controller = new AbortController()
    const old = { ...shellJob("sh_dev", "bun dev"), time: { started: 0 } }
    const all = [old, shellJob("sh_train", "python train.py"), subagentJob]
    // After the cancel reads and stops this prompt's jobs, only the older dev server is left.
    let reads = 0
    const running = run({
      signal: controller.signal,
      turn: (id) => [prompted(id), settled()],
      jobs: () => (controller.signal.aborted && reads++ > 0 ? [old] : all),
    })
    expect(await Promise.race([running.then(() => "exited"), Bun.sleep(20).then(() => "waiting")])).toBe("waiting")
    controller.abort()
    const sdk = await running
    expect(sdk.session.interrupt).toHaveBeenCalledWith({ sessionID: "ses_1" })
    expect(sdk.session.interrupt).toHaveBeenCalledWith({ sessionID: "ses_child" })
    expect(sdk.shell.remove).toHaveBeenCalledWith({ id: "sh_train", location: { directory: "/work tree" } })
    expect(sdk.shell.remove).not.toHaveBeenCalledWith(expect.objectContaining({ id: "sh_dev" }))
  })

  test("cancelling mid-turn interrupts the Session and ignores the transport errors that follow", async () => {
    const controller = new AbortController()
    const closed = Promise.withResolvers<void>()
    const output = capture({
      signal: controller.signal,
      turn: (id) => [prompted(id)],
      // The private server shuts down while the idle wait is open.
      wait: () => closed.promise,
    })
    await Bun.sleep(10)
    controller.abort()
    closed.reject(new ClientError("Transport", { detail: "ECONNRESET" }))
    expect(await output).toMatchObject({ stdout: "", stderr: "", exitCode: 0 })
  })

  test("--auto approves ordinary permission requests and rejects required ones", async () => {
    const sdk = await run({
      auto: true,
      turn: (id) => [
        prompted(id),
        {
          id: "evt_perm_normal",
          created: 1,
          type: "permission.asked",
          location,
          data: { id: "per_normal", sessionID: "ses_1", action: "read", resources: [".env"] },
        },
        {
          id: "evt_perm_required",
          created: 2,
          type: "permission.asked",
          location,
          data: {
            id: "per_req",
            sessionID: "ses_1",
            action: "shell",
            resources: ["git push"],
            metadata: { required: true },
          },
        },
        settled(),
      ],
    })
    expect(sdk.permission.reply).toHaveBeenCalledWith({ sessionID: "ses_1", requestID: "per_normal", decision: "once" })
    expect(sdk.permission.reply).toHaveBeenCalledWith(
      expect.objectContaining({ sessionID: "ses_1", requestID: "per_req", decision: "reject" }),
    )
  })

  for (const auto of [false, true]) {
    const decision = auto ? "once" : "reject"

    test(`${auto ? "--auto approves" : "rejects"} only requests from this prompt's turn and subagent`, async () => {
      const replies = await answered(
        (id) => [
          prompted(id),
          asked("per_own", "ses_1"),
          childCreated("ses_child"),
          jobUpdated(subagentJob),
          settled(),
          prompted("msg_other"),
          asked("per_other", "ses_1"),
          childCreated("ses_other"),
          jobUpdated({ ...subagentJob, id: "ses_other", childSessionID: "ses_other" }),
          asked("per_other_child", "ses_other"),
          asked("per_own_child", "ses_child"),
          settled(),
        ],
        auto,
      )
      expect(replies).toEqual([
        ["per_own", decision],
        ["per_own_child", decision],
      ])
    })

    // A background script asks on the parent Session, whoever's turn it is by then.
    test(`${auto ? "--auto approves" : "rejects"} a background script's request only for this prompt's step`, async () => {
      const replies = await answered(
        (id) => [
          prompted(id),
          stepStarted("msg_own_step"),
          asked("per_script_before_run", "ses_1", "msg_step_before_run"),
          settled(),
          prompted("msg_other"),
          stepStarted("msg_other_step"),
          asked("per_other", "ses_1", "msg_other_step"),
          asked("per_own_script", "ses_1", "msg_own_step"),
          settled(),
        ],
        auto,
      )
      expect(replies).toEqual([["per_own_script", decision]])
    })
  }

  test("leaves requests from before this prompt to another client", async () => {
    const output = await capture({
      pendingPermissions: [permission("per_before", "ses_1")],
      turn: (id) => [
        asked("per_unclaimed", "ses_1"),
        prompted(id),
        // A subagent from before this prompt ends during its turn.
        jobUpdated({ ...subagentJob, id: "ses_old", childSessionID: "ses_old", status: "completed" }),
        asked("per_old_child", "ses_old"),
        settled(),
      ],
      wait: (consumed) => consumed,
    })
    expect(output.sdk.permission.reply).not.toHaveBeenCalled()
    expect(output.stderr).toContain("waiting for another client to answer 1 pending request")
  })

  test("a subagent's report starts a turn for its owner only when the Session is idle", async () => {
    const replies = await answered((id) => [
      prompted(id),
      jobUpdated(subagentJob),
      settled(),
      prompted("msg_other"),
      ...notice("msg_joined", "ses_child"),
      asked("per_joined", "ses_1"),
      settled(),
      ...notice("msg_woken", "ses_child"),
      asked("per_woken", "ses_1"),
      settled(),
    ])
    expect(replies).toEqual([["per_woken", "reject"]])
  })

  test("does not wait for or stop jobs another client's turn started", async () => {
    const other = shellJob("sh_other", "sleep 600")
    const persistent = { ...shellJob("sh_other_serve", "bun dev"), persistent: true }
    const output = await capture({
      turn: (id) => [
        prompted(id),
        settled(),
        prompted("msg_other"),
        jobUpdated(other),
        jobUpdated(persistent),
        settled(),
      ],
      jobs: () => [other, persistent],
      wait: (consumed) => consumed,
    })
    expect(output.exitCode ?? 0).toBe(0)
    expect(output.stderr).not.toContain("waiting for")
    expect(output.sdk.experimental.job.cancel).not.toHaveBeenCalled()
  })
})
