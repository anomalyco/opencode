import {
  ClientError,
  type EventSubscribeOutput,
  type ExperimentalJobListOutput,
  type FormInfo,
  type JsonValue,
  type LocationRef,
  type ModelRef,
  type OpenCodeClient,
  type PermissionRequest,
  type SessionMessageAssistantTool,
  type SessionMessageIdle,
  type SessionMessageInfo,
} from "@opencode/client/promise"
import { SessionMessage } from "@opencode/schema/session-message"
import { EOL } from "node:os"
import { toolOutputText, type MiniToolPart } from "@opencode/tui/mini/tool"
import { UI } from "./ui"

type Input = {
  client: OpenCodeClient
  sessionID: string
  location: LocationRef
  message: string
  files: { uri: string; name: string }[]
  agent?: string
  model?: ModelRef
  thinking: boolean
  format: "default" | "json"
  auto: boolean
  /** The server is private to this run, so MCP input requests in its location are this run's too. */
  standalone: boolean
  /** Aborted on SIGINT or SIGTERM: the run cancels its Session and background jobs, then returns. */
  signal: AbortSignal
  renderTool: (part: SessionMessageAssistantTool) => Promise<void>
  renderToolError: (part: SessionMessageAssistantTool) => Promise<void>
  /** How long an undelivered inbox item may wait for its wake to start before the run stops waiting on it. */
  inboxGrace?: number
}

type Event = EventSubscribeOutput
type Job = ExperimentalJobListOutput[number]
type RunError = { type: string; message: string }
type Outcome = Pick<SessionMessageIdle, "id" | "outcome" | "error">

type Tool = {
  id: string
  timestamp: number
  name: string
  input: Record<string, JsonValue>
  raw?: string
  call?: { executed: boolean; state: SessionMessageAssistantTool["native"] }
  metadata: Record<string, JsonValue>
}

const INBOX_GRACE_MS = 2_000

const QUESTION_CANCELLED_FEEDBACK =
  "This non-interactive run cannot ask the user questions, so the question was cancelled. Continue without an answer; make reasonable assumptions and state them."

const PERMISSION_REJECTED_FEEDBACK =
  "This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action."

/**
 * Runs one prompt to completion:
 *
 *   admitting → running → settling → waiting for this prompt's jobs → done(exit code)
 *   any state + abort (SIGINT/SIGTERM) → cancelling → done
 */
export async function runNonInteractivePrompt(input: Input) {
  const controller = new AbortController()
  const stream = input.client.event.subscribe({ signal: controller.signal })[Symbol.asyncIterator]()
  if ((await stream.next()).done) throw new Error("Event stream disconnected before prompt admission")

  const messageID = SessionMessage.ID.create()
  const render = renderer(input)
  const state = {
    phase: "running" as "running" | "settled" | "cancelling",
    promoted: false,
    admission: undefined as Promise<{ time: { created: number } }> | undefined,
    failure: undefined as RunError | undefined,
    outcomes: [] as Outcome[],
    // Sessions in this run's tree that own jobs; an execution ending in one can change background state.
    jobSessions: new Set([input.sessionID]),
    ended: deferred(),
    started: deferred(),
  }

  // Other clients can prompt the same Session, so ownership follows turns: the latest delivered prompt owns
  // the steps after it, and whoever's turn started a child session or job owns that too. Children and jobs
  // from before this run have no entry. Nobody else can answer on a standalone server, so the run owns it all.
  const owner = {
    turn: false,
    // The Session went idle, so the next delivered notice starts a turn rather than joining one.
    idle: false,
    children: new Map<string, boolean>(),
    // By assistant message ID: a background script keeps asking for the step that called it after the turn moves on.
    steps: new Map<string, boolean>(),
    jobs: new Map<string, { owned: boolean; running: boolean }>(),
    // Queued items that are not prompts, with the job each one reports on.
    notices: new Map<string, unknown>(),
  }
  const ownsSession = (sessionID: string) =>
    input.standalone || (sessionID === input.sessionID ? owner.turn : owner.children.get(sessionID) === true)
  // A step this run never saw start belongs to someone else.
  const ownsPermission = (request: PermissionRequest) =>
    input.standalone ||
    (request.source ? owner.steps.get(request.source.messageID) === true : ownsSession(request.sessionID))

  const trackOwner = (event: Event) => {
    if (event.type === "session.created" && event.data.parentID)
      owner.children.set(event.data.sessionID, ownsSession(event.data.parentID))
    if (event.type === "experimental.job.updated") {
      const info = event.data.info
      const known = owner.jobs.get(info.id)
      const running = info.status === "running"
      // A continued subagent reuses its job ID; only a new start changes who owns it.
      const owned = running && !known?.running ? ownsSession(info.sessionID) : known?.owned === true
      owner.jobs.set(info.id, { owned, running })
      if (info.kind === "subagent") owner.children.set(info.childSessionID, owned)
    }
    if (event.type === "session.step.started")
      owner.steps.set(event.data.assistantMessageID, ownsSession(event.data.sessionID))
    if (!("sessionID" in event.data) || event.data.sessionID !== input.sessionID) return
    if (terminalOutcome(event)) owner.idle = true
    if (event.type === "session.inbox.enqueued" && event.data.item.type !== "user") {
      const metadata = event.data.item.type === "synthetic" ? event.data.item.payload.metadata : undefined
      owner.notices.set(event.data.inboxID, metadata?.jobID ?? metadata?.shellID ?? metadata?.childID)
    }
    if (event.type !== "session.inbox.delivered") return
    if (!owner.notices.has(event.data.inboxID)) {
      owner.turn = event.data.inboxID === messageID
      owner.idle = false
      return
    }
    const job = owner.jobs.get(String(owner.notices.get(event.data.inboxID)))
    if (!job || !owner.idle) return
    owner.turn = job.owned
    owner.idle = false
  }

  const replyPermission = async (request: PermissionRequest) => {
    const approve = input.auto && request.metadata?.required !== true
    if (!approve)
      UI.println(
        UI.Style.TEXT_WARNING_BOLD + "!",
        UI.Style.TEXT_NORMAL +
          `permission requested: ${request.action} (${request.resources.join(", ")}); auto-rejecting`,
      )
    await input.client.permission
      .reply({
        sessionID: request.sessionID,
        requestID: request.id,
        decision: approve ? "once" : "reject",
        ...(approve ? {} : { message: PERMISSION_REJECTED_FEEDBACK }),
      })
      .catch(() => {})
  }

  // A cancelled question lets the model continue; any other input request fails the run.
  // MCP elicitations belong to the "global" sentinel rather than a session; on a shared server they
  // may belong to another client.
  const ownsForm = (form: Pick<FormInfo, "sessionID">, location: LocationRef | undefined) =>
    form.sessionID === "global"
      ? input.standalone && location?.directory === input.location.directory
      : ownsSession(form.sessionID)

  const cancelForm = async (form: Pick<FormInfo, "id" | "sessionID" | "title" | "metadata">) => {
    const question = form.metadata?.kind === "question"
    await input.client.session.form
      .cancel(
        { sessionID: form.sessionID, formID: form.id, ...(question ? { message: QUESTION_CANCELLED_FEEDBACK } : {}) },
        // A global form is found through its location.
        ...(form.sessionID === "global"
          ? [{ headers: { "x-opencode-directory": encodeURIComponent(input.location.directory) } }]
          : []),
      )
      .catch((error) => {
        if (!formAlreadySettled(error)) throw error
      })
    if (!question)
      state.failure ??= {
        type: "unknown",
        message: `Cancelled a request for input this run cannot answer: ${form.title}`,
      }
  }

  const consume = async () => {
    while (true) {
      const next = await stream.next().catch((error) => {
        if (controller.signal.aborted) return { done: true as const, value: undefined }
        throw error
      })
      if (next.done) {
        if (controller.signal.aborted) return
        throw new Error("Event stream disconnected during prompt execution")
      }
      const event = next.value
      trackOwner(event)
      if (event.type === "permission.asked") {
        if (ownsPermission(event.data)) await replyPermission(event.data)
        continue
      }
      if (event.type === "form.created") {
        if (ownsForm(event.data.form, event.location)) await cancelForm(event.data.form)
        continue
      }
      if (!("sessionID" in event.data)) continue
      const sessionID = event.data.sessionID
      const terminal = terminalOutcome(event)
      if (state.jobSessions.has(sessionID)) {
        if (event.type === "session.execution.started") {
          if (state.phase === "cancelling") void input.client.session.interrupt({ sessionID }).catch(() => {})
          state.started.resolve()
          state.started = deferred()
        }
        if (terminal) {
          state.ended.resolve()
          state.ended = deferred()
        }
      }
      if (sessionID !== input.sessionID) continue
      if (event.type === "session.inbox.delivered" && event.data.inboxID === messageID) state.promoted = true
      // A busy period that ends before this prompt is delivered leaves the prompt queued for good.
      if (terminal && !state.promoted && terminal.error) state.failure ??= terminal.error
      if (terminal && state.promoted) state.outcomes.push(terminal)
      if (state.promoted && state.phase === "running") await render.event(event)
    }
  }

  // Older jobs, and those another client's turn started since, belong to someone else.
  const ownsJob = (job: Job, since: number) =>
    job.time.started >= since && (input.standalone || owner.jobs.get(job.id)?.owned !== false)

  // The jobs this prompt started, or `[]` while one of their wakes
  // is queued or running. Work moves job → inbox → active, so reading in that order can't miss it.
  const background = async () => {
    // Any execution in the tree starting or ending from here on means queued work is moving.
    const moved = Promise.race([state.started.promise, state.ended.promise])
    const since = (await state.admission)?.time.created
    if (since === undefined) return undefined
    const jobs = await input.client.experimental.job
      .list({ sessionID: input.sessionID, descendants: true })
      .catch((error) => {
        // Servers older than the job list endpoint answer 404 with no JSON body; they have no jobs to report.
        if (error instanceof ClientError && error.reason === "UnsupportedContentType") return []
        throw error
      })
    // A persistent shell outlives the task on purpose; waiting on it would keep the run open forever.
    const running = jobs.filter((job) => ownsJob(job, since) && !(job.kind === "shell" && job.persistent === true))
    running.forEach((job) => {
      state.jobSessions.add(job.sessionID)
      if (job.kind === "subagent") state.jobSessions.add(job.childSessionID)
    })
    if (running.length > 0) return running
    const inboxes = await Promise.all(
      [...state.jobSessions].map((sessionID) => input.client.session.inbox.list({ sessionID })),
    )
    // Only tracked sessions wake this wait. An older child may itself be waiting for this run to exit.
    const active = await input.client.session.active()
    if (Object.keys(active).some((sessionID) => state.jobSessions.has(sessionID))) return running
    if (!inboxes.some((inbox) => inbox.length > 0)) return undefined
    // A woken inbox item starts its execution within moments. One admitted with `resume: false` after the
    // Session went idle waits for a wake this run never sends, so waiting on it would never end.
    return (await within(moved, input.inboxGrace ?? INBOX_GRACE_MS)) ? running : undefined
  }

  // Persistent shells outlive the turn by design; stop this run's remaining ones before the process exits.
  const stopPersistentShells = async () => {
    const since = (await state.admission?.catch(() => undefined))?.time.created
    if (since === undefined) return
    const jobs = await input.client.experimental.job
      .list({ sessionID: input.sessionID, descendants: true })
      .catch(() => [])
    await Promise.all(
      jobs
        .filter((job) => ownsJob(job, since) && job.kind === "shell" && job.persistent === true)
        .map((job) => input.client.experimental.job.cancel({ id: job.id, quiet: true }).catch(() => {})),
    )
  }

  const lifecycle = async () => {
    // admitting
    if (input.agent) await input.client.session.switchAgent({ sessionID: input.sessionID, agent: input.agent })
    if (input.model) await input.client.session.switchModel({ sessionID: input.sessionID, model: input.model })
    const pending = () =>
      Promise.all([
        input.client.permission.list({ sessionID: input.sessionID }).catch(() => []),
        input.client.session.form.list({ sessionID: input.sessionID }).catch(() => []),
      ])
    // Requests from before this prompt belong to another client's turn, which this prompt waits behind.
    const others = input.standalone ? 0 : (await pending()).flat().length
    if (input.signal.aborted) return
    // A failed stream rejects whatever wait is pending, since no further end could be seen.
    consume().catch((error) => state.ended.reject(error))
    state.admission = input.client.session.prompt({
      sessionID: input.sessionID,
      id: messageID,
      text: input.message,
      files: input.files,
      delivery: "steer",
    })
    await state.admission
    if (others > 0)
      UI.println(
        UI.Style.TEXT_WARNING_BOLD + "!",
        UI.Style.TEXT_NORMAL +
          `waiting for another client to answer ${others} pending request${others === 1 ? "" : "s"}`,
      )
    if (input.standalone) {
      const [[permissions, forms], globals] = await Promise.all([
        pending(),
        input.client.form.list({ location: { directory: input.location.directory } }).catch(() => undefined),
      ])
      await Promise.all([
        ...permissions.map(replyPermission),
        ...forms.map(cancelForm),
        ...(globals?.data.filter((form) => ownsForm(form, globals.location)) ?? []).map(cancelForm),
      ])
    }

    // running → settling → waiting for this prompt's jobs
    let waited = false
    let shown = 0
    while (true) {
      const ended = state.ended.promise
      await input.client.experimental.session.wait({ sessionID: input.sessionID })
      if (input.signal.aborted) return
      const projected = await projectedMessages(input.client, input.sessionID, messageID)
      if (state.failure || state.outcomes.length > 0 || projected.messages.some((item) => item.type === "idle")) {
        const pending = state.failure ? undefined : await background()
        if (!pending) return { ...projected, background: waited }
        if (pending.length > 0 && pending.length !== shown) render.waiting(pending)
        shown = pending.length || shown
        waited = true
      }
      await ended
    }
  }

  // cancelling: a wake can still start after the interrupt (the notice each cancelled job queues),
  // so the consumer interrupts every execution that starts until the tree is quiet.
  const cancel = async () => {
    state.phase = "cancelling"
    // Before any request: a signal's shutdown deadline can end the process while the cancellation waits.
    await render.flush()
    if (!(await state.admission?.catch(() => undefined))) return
    if (!state.promoted)
      await input.client.session.inbox.cancel({ sessionID: input.sessionID, inboxID: messageID }).catch(() => {})
    const running = (await background().catch(() => undefined)) ?? []
    await Promise.all([
      input.client.session.interrupt({ sessionID: input.sessionID }).catch(() => {}),
      ...running.map((job) =>
        (job.kind === "shell"
          ? input.client.shell.remove({ id: job.shellID, location: { directory: input.location.directory } })
          : job.kind === "subagent"
            ? input.client.session.interrupt({ sessionID: job.childSessionID })
            : job.kind === "codemode"
              ? input.client.experimental.job.cancel({ id: job.id })
              : Promise.resolve()
        ).catch(() => {}),
      ),
    ])
    while (true) {
      const ended = state.ended.promise
      await input.client.experimental.session.wait({ sessionID: input.sessionID })
      const pending = await background()
      // Image and video jobs can't be cancelled through the API, so waiting on them would only hold the exit.
      if (!pending || (pending.length > 0 && pending.every((job) => job.kind === "image" || job.kind === "video")))
        return
      await ended
    }
  }

  try {
    const running = lifecycle()
    const aborted = new Promise<undefined>((resolve) =>
      input.signal.addEventListener("abort", () => resolve(undefined), { once: true }),
    )
    const settled = await Promise.race([running, aborted])
    // Requests failing during or after cancellation (e.g. the private server shutting down) are ignored.
    if (!settled) {
      running.catch(() => {})
      return await cancel().catch(() => {})
    }
    state.phase = "settled"
    await render.reconcile(settled.messages)
    const error = finalError(settled, state)
    if (!error) return
    process.exitCode = 1
    await render.error(error)
  } finally {
    controller.abort()
    void stream.return?.(undefined).catch(() => {})
    // A run that throws never reconciles, so print what its open step still holds.
    await render.flush()
    await stopPersistentShells()
  }
}

/** The run's exit code comes from here alone: the first stored idle marker after this run's prompt. */
function finalError(
  run: { found: boolean; messages: SessionMessageInfo[]; background: boolean },
  state: { failure?: RunError; outcomes: Outcome[] },
) {
  if (state.failure) return state.failure
  if (!run.found) return { type: "unknown", message: "Prompt was not promoted" }
  const idles = run.messages.filter((message) => message.type === "idle")
  const recorded = idles.length > 0 ? idles : state.outcomes
  // The first marker closes this prompt's turn. Later ones count only as replies woken by this
  // prompt's background jobs; otherwise they belong to other prompts, possibly from another client.
  const turns = run.background ? recorded : recorded.slice(0, 1)
  const final = turns.find((turn) => turn.outcome !== "succeeded") ?? turns[0]
  if (!final) return { type: "unknown", message: "Session ended without a recorded outcome" }
  if (final.outcome === "succeeded") return
  const fallback = { type: final.outcome === "failed" ? "unknown" : "aborted", message: `Session ${final.outcome}` }
  return final.error ?? state.outcomes.find((turn) => turn.id === final.id)?.error ?? fallback
}

function terminalOutcome(event: Event): Outcome | undefined {
  const id = SessionMessage.ID.fromEvent(event.id)
  if (event.type === "session.execution.succeeded") return { id, outcome: "succeeded" }
  if (event.type === "session.execution.failed") return { id, outcome: "failed", error: event.data.error }
  if (event.type !== "session.execution.interrupted") return undefined
  return {
    id,
    outcome: "interrupted",
    error: { type: "aborted", message: `Session interrupted: ${event.data.reason}` },
  }
}

async function projectedMessages(client: OpenCodeClient, sessionID: string, messageID: string) {
  const messages: SessionMessageInfo[] = []
  let cursor: string | undefined
  while (true) {
    const page = await client.message.list(
      cursor ? { sessionID, limit: 200, cursor } : { sessionID, limit: 200, order: "desc" },
    )
    for (const message of page.data) {
      if (message.id === messageID) return { found: true, messages: messages.toReversed() }
      messages.push(message)
    }
    cursor = page.cursor.next ?? undefined
    if (!cursor) return { found: false, messages: [] }
  }
}

function renderer(input: Input) {
  const starts = new Map<string, { id: string; timestamp: number }>()
  const tools = new Map<string, Tool>()
  const steps = new Map<string, "started" | "ended" | "failed">()
  const retried = new Set<string>()
  // The session can go idle before the last live events arrive; reconcile prints what they missed.
  const printed = new Map<string, string>()
  // Uncommitted default-format output (text, reasoning, and hosted/uncalled tools) of a step that has not
  // ended yet. A failed step is retried as a new assistant message, so its held output is dropped once the
  // retry is scheduled (or seen superseded in reconcile) instead of reaching stdout.
  const held = new Map<string, Array<{ id: string; previous: string | undefined; write: () => void | Promise<void> }>>()

  const hold = (messageID: string, id: string, previous: string | undefined, write: () => void | Promise<void>) => {
    const entries = held.get(messageID)
    if (entries) return void entries.push({ id, previous, write })
    held.set(messageID, [{ id, previous, write }])
  }

  const drop = (messageID: string) => {
    const entries = held.get(messageID)
    if (!entries) return
    held.delete(messageID)
    // Restore printed state so reconcile can still emit a kept prefix if a local tool.called event was missed.
    for (const entry of entries.toReversed()) {
      if (entry.previous === undefined) {
        printed.delete(entry.id)
        continue
      }
      printed.set(entry.id, entry.previous)
    }
  }

  const flush = async (messageID: string) => {
    const entries = held.get(messageID)
    if (!entries) return
    held.delete(messageID)
    for (const entry of entries) await entry.write()
  }

  const flushAll = async () => {
    for (const messageID of [...held.keys()]) await flush(messageID)
  }

  const isSuperseded = (
    messages: SessionMessageInfo[],
    index: number,
    message: Extract<SessionMessageInfo, { type: "assistant" }>,
  ) => {
    // A retry before any output reuses the same message ID, so an error-free message is never superseded.
    if (!message.error || message.error.type === "aborted") return false
    if (retried.has(message.id)) return true
    for (let next = index + 1; next < messages.length; next++) {
      const item = messages[next]!
      if (item.type === "idle") return false
      if (item.type === "assistant") return true
    }
    return false
  }

  const emit = (type: string, timestamp: number, data: Record<string, unknown>) => {
    if (input.format !== "json") return false
    process.stdout.write(JSON.stringify({ type, timestamp, sessionID: input.sessionID, ...data }) + EOL)
    return true
  }

  const block = (line: string) => {
    UI.empty()
    UI.println(line)
    UI.empty()
  }

  const text = (
    part: {
      kind: "text" | "reasoning"
      id: string
      messageID: string
      ordinal: number
      text: string
      metadata?: unknown
    },
    start: number,
    end: number,
  ) => {
    if (part.kind === "reasoning" && !input.thinking) return
    const id = key(part.kind, part.messageID, part.ordinal)
    const previous = printed.get(id)
    if (previous !== undefined && (previous === part.text || !part.text.startsWith(previous))) return
    printed.set(id, part.text)
    const value = part.text.slice(previous?.length ?? 0)
    const json = {
      id: part.id,
      sessionID: input.sessionID,
      messageID: part.messageID,
      type: part.kind,
      text: value,
      ...(part.kind === "reasoning" ? { metadata: part.metadata } : {}),
      time: { start, end },
    }
    if (emit(part.kind, end, { part: json })) return
    const trimmed = value.trim()
    if (!trimmed) return
    const line = part.kind === "text" ? trimmed : `Thinking: ${trimmed}`
    const write = () => {
      if (!process.stdout.isTTY) return void process.stdout.write(line + EOL)
      block(part.kind === "text" ? line : `${UI.Style.TEXT_DIM}\u001b[3m${line}\u001b[0m${UI.Style.TEXT_NORMAL}`)
    }
    if (steps.get(part.messageID) !== "started") return write()
    hold(part.messageID, id, previous, write)
  }

  const tool = async (
    partID: string,
    messageID: string,
    item: SessionMessageAssistantTool & { state: { status: "completed" | "error" } },
    metadata: Record<string, unknown>,
    timestamp: number,
    mode: "commit" | "now" | "hold",
  ) => {
    const id = key(messageID, item.id)
    if (printed.has(id)) return
    printed.set(id, "")
    const time = { start: item.time.ran ?? item.time.created, end: item.time.completed ?? timestamp }
    const state =
      item.state.status === "completed"
        ? {
            status: "completed" as const,
            input: item.state.input,
            output: toolOutputText(item.name, item.state.content),
            title: item.name,
            metadata,
            time,
          }
        : { status: "error" as const, input: item.state.input, error: item.state.error.message, metadata, time }
    const part = {
      partID,
      sessionID: input.sessionID,
      messageID,
      type: "tool" as const,
      id: item.id,
      tool: item.name,
      state,
    }
    if (emit("tool_use", timestamp, { part: part satisfies MiniToolPart })) return
    const write = async () => {
      if (item.state.status === "completed") return input.renderTool(item)
      if (item.state.content && toolOutputText(item.name, item.state.content).trim())
        await input.renderTool({
          ...item,
          state: {
            status: "completed",
            input: item.state.input,
            metadata: item.state.metadata,
            content: item.state.content,
          },
        })
      await input.renderToolError(item)
      UI.error(item.state.error.message)
    }
    if (mode === "hold" && steps.get(messageID) === "started") return hold(messageID, id, undefined, write)
    if (mode === "commit") await flush(messageID)
    return write()
  }

  const step = (type: "step-start" | "step-finish", timestamp: number, id: string, messageID: string, rest: object) => {
    steps.set(messageID, type === "step-start" ? "started" : "ended")
    const part = { id, sessionID: input.sessionID, messageID, type, ...rest }
    return emit(type === "step-start" ? "step_start" : "step_finish", timestamp, { part })
  }

  return {
    flush: flushAll,

    error: async (error: RunError) => {
      await flushAll()
      if (!emit("error", Date.now(), { error })) UI.error(error.message)
    },

    waiting: (jobs: Job[]) => {
      const list = jobs.map((job) => ({ id: job.id, kind: job.kind, title: job.title }))
      if (emit("background_wait", Date.now(), { jobs: list })) return
      UI.println(
        UI.Style.TEXT_DIM +
          `waiting for ${jobs.length} background job${jobs.length === 1 ? "" : "s"}` +
          UI.Style.TEXT_NORMAL,
      )
    },

    event: async (event: Event) => {
      const time = "created" in event ? event.created : Date.now()
      // A failed step's text stays held until its retry is scheduled (dropped), or until the run errors or
      // reconciles (printed if not superseded). Other events, like usage updates, can arrive in between.
      if (event.type === "session.step.failed") {
        if (steps.get(event.data.assistantMessageID) !== "ended") steps.set(event.data.assistantMessageID, "failed")
        return
      }
      if (event.type === "session.retry.scheduled") {
        retried.add(event.data.assistantMessageID)
        drop(event.data.assistantMessageID)
        const retry = {
          messageID: event.data.assistantMessageID,
          attempt: event.data.attempt,
          nextRetryAt: event.data.at,
          error: event.data.error,
        }
        if (emit("retry", time, retry)) return
        UI.println(
          UI.Style.TEXT_WARNING_BOLD + "!",
          UI.Style.TEXT_NORMAL + `retrying (attempt ${retry.attempt}): ${retry.error.message}`,
        )
        return
      }
      // A retry before any output reuses the same message ID; clear its prior retry flag.
      if (event.type === "session.step.started") {
        const messageID = event.data.assistantMessageID
        retried.delete(messageID)
        if (steps.has(messageID)) return
        const rest = { snapshot: event.data.snapshot }
        if (!step("step-start", time, partID(event.id), messageID, rest))
          block(`> ${event.data.agent} · ${event.data.model.id}`)
        return
      }
      if (event.type === "session.step.ended") {
        const data = event.data
        const rest = { reason: data.finish, snapshot: data.snapshot, cost: data.cost, tokens: data.tokens }
        step("step-finish", time, partID(event.id), data.assistantMessageID, rest)
        await flush(data.assistantMessageID)
        return
      }
      if (event.type === "session.text.started" || event.type === "session.reasoning.started") {
        const kind = event.type === "session.text.started" ? "text" : "reasoning"
        starts.set(key(kind, event.data.assistantMessageID, event.data.ordinal), {
          id: partID(event.id),
          timestamp: time,
        })
        return
      }
      if (event.type === "session.text.ended" || event.type === "session.reasoning.ended") {
        const kind = event.type === "session.text.ended" ? ("text" as const) : ("reasoning" as const)
        const started = starts.get(key(kind, event.data.assistantMessageID, event.data.ordinal))
        const metadata = event.type === "session.reasoning.ended" ? event.data.native : undefined
        const part = {
          kind,
          messageID: event.data.assistantMessageID,
          ordinal: event.data.ordinal,
          text: event.data.text,
        }
        return text({ ...part, id: started?.id ?? partID(event.id), metadata }, started?.timestamp ?? time, time)
      }
      if (event.type === "session.tool.input.started" || event.type === "session.tool.called") {
        const id = key(event.data.assistantMessageID, event.data.id)
        const current = tools.get(id)
        tools.set(id, {
          id: current?.id ?? partID(event.id),
          timestamp: current?.timestamp ?? time,
          name: event.type === "session.tool.input.started" ? event.data.name : (current?.name ?? "tool"),
          input: event.type === "session.tool.called" ? event.data.input : {},
          raw: current?.raw,
          call:
            event.type === "session.tool.called"
              ? { executed: event.data.executed, state: event.data.native }
              : undefined,
          metadata: {},
        })
        // A local tool call commits output emitted before it (not output emitted after it, nor hosted/uncalled tools).
        if (event.type === "session.tool.called" && event.data.executed !== true)
          await flush(event.data.assistantMessageID)
        return
      }
      if (
        event.type === "session.tool.input.delta" ||
        event.type === "session.tool.input.ended" ||
        event.type === "session.tool.progress"
      ) {
        const current = tools.get(key(event.data.assistantMessageID, event.data.id))
        if (!current) return
        if (event.type === "session.tool.input.delta") current.raw = (current.raw ?? "") + event.data.delta
        if (event.type === "session.tool.input.ended") current.raw = event.data.text
        if (event.type === "session.tool.progress") current.metadata = event.data.metadata
        return
      }
      if (event.type !== "session.tool.success" && event.type !== "session.tool.failed") return
      const current = tools.get(key(event.data.assistantMessageID, event.data.id)) ?? {
        id: partID(event.id),
        timestamp: time,
        name: "tool",
        input: {},
        metadata: {},
      }
      const call = {
        providerCall: current.call,
        providerResult: { executed: event.data.executed, state: event.data.native },
        rawInput: current.raw,
      }
      const item = {
        type: "tool" as const,
        id: event.data.id,
        name: current.name,
        executed: event.data.executed,
        native: event.data.native ? { ...current.call?.state, ...event.data.native } : current.call?.state,
        time: { created: current.timestamp, ran: current.timestamp, completed: time },
      }
      const success = event.type === "session.tool.success"
      const metadata = success ? { metadata: event.data.metadata, content: event.data.content, ...call } : call
      const state = success
        ? {
            status: "completed" as const,
            input: current.input,
            metadata: event.data.metadata,
            content: event.data.content,
          }
        : {
            status: "error" as const,
            input: current.input,
            metadata: event.data.metadata ?? current.metadata,
            content: event.data.content,
            error: event.data.error,
          }
      const mode = event.data.executed === true ? "hold" : current.call ? "now" : success ? "commit" : "hold"
      return tool(current.id, event.data.assistantMessageID, { ...item, state }, metadata, time, mode)
    },

    reconcile: async (messages: SessionMessageInfo[]) => {
      const ranLocal = (item: Extract<SessionMessageInfo, { type: "assistant" }>["content"][number]) =>
        item.type === "tool" &&
        item.executed !== true &&
        (item.time.ran !== undefined || item.state.status === "completed")
      for (let index = 0; index < messages.length; index++) {
        const message = messages[index]!
        if (message.type !== "assistant") continue
        const timestamp = message.time.completed ?? message.time.created
        const seen = steps.get(message.id)
        const superseded = input.format !== "json" && isSuperseded(messages, index, message)
        // Match to-llm-message.ts: a retried failed step keeps only what preceded and included its last local tool
        // call that ran; trailing partial output is dropped in default format.
        const kept = superseded
          ? message.content.slice(0, message.content.findLastIndex(ranLocal) + 1)
          : message.content
        if (superseded) drop(message.id)
        if (!superseded && seen === "failed") await flush(message.id)
        const id = (part: string) => projectedPartID(message.id, part)
        if (!seen)
          step("step-start", message.time.created, id("step-start"), message.id, { snapshot: message.snapshot?.start })
        const ordinals = { text: 0, reasoning: 0 }
        for (const item of kept) {
          if (item.type === "tool") {
            if (item.state.status === "streaming" || item.state.status === "running") continue
            const metadata = { metadata: item.state.metadata, content: item.state.content }
            const done = { ...item, state: item.state }
            await tool(id(`tool-${item.id}`), message.id, done, metadata, timestamp, ranLocal(item) ? "commit" : "hold")
            continue
          }
          const ordinal = ordinals[item.type]++
          // A part never printed live and still empty has nothing to show.
          if (!item.text && !printed.has(key(item.type, message.id, ordinal))) continue
          const metadata = item.type === "reasoning" ? item.native : undefined
          text(
            {
              kind: item.type,
              id: id(`${item.type}-${ordinal}`),
              messageID: message.id,
              ordinal,
              text: item.text,
              metadata,
            },
            message.time.created,
            timestamp,
          )
        }
        if (seen !== "ended" && message.finish && message.tokens)
          step("step-finish", timestamp, id("step-finish"), message.id, {
            reason: message.finish,
            snapshot: message.snapshot?.end,
            cost: message.cost ?? 0,
            tokens: message.tokens,
          })
        await flush(message.id)
      }
      await flushAll()
    },
  }
}

/** Whether `signal` settles within `ms`. A rejection counts: the waiter that follows surfaces it. */
function within(signal: Promise<void>, ms: number) {
  return new Promise<boolean>((resolve) => {
    const timer = setTimeout(() => resolve(false), ms)
    const settle = () => {
      clearTimeout(timer)
      resolve(true)
    }
    signal.then(settle, settle)
  })
}

function deferred() {
  const result = Promise.withResolvers<void>()
  result.promise.catch(() => {})
  return result
}

function formAlreadySettled(error: unknown) {
  return !!error && typeof error === "object" && "_tag" in error && error._tag === "FormAlreadySettledError"
}

function key(...parts: Array<string | number>) {
  return parts.join("\u0000")
}

function partID(eventID: string) {
  return `prt_${eventID.replace(/^evt_/, "")}`
}

function projectedPartID(messageID: string, part: string) {
  return `prt_${messageID.replace(/^msg_/, "")}_${part}`
}
