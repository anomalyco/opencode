// Client data layer: apply server events and cache API reads into a Solid store.
// Prefer straightforward projection. Invalidated reads revalidate serially so an older
// response cannot commit after its replacement. Reconnect invalidates cached reads;
// active UI owners decide what to sync again.

import type {
  AgentInfo,
  CommandInfo,
  ConfigEntry,
  SessionFormCancelInput,
  FormInfo,
  SessionFormReplyInput,
  IntegrationInfo,
  JobInfo,
  LocationRef,
  LocationGetOutput,
  McpResource,
  McpServer,
  ModelInfo,
  ModelRef,
  PermissionSavedInfo,
  PermissionRequest,
  PermissionReplyInput,
  PluginInfo,
  Project,
  ProviderInfo,
  ReferenceInfo,
  SessionMessageInfo,
  SessionMessageAssistant,
  SessionMessageAssistantTool,
  SessionInfo,
  SessionListInput,
  SessionInboxInfo,
  SessionInboxCompaction,
  ShellInfo,
  SkillInfo,
  ToolContent,
  UsageLimitsInfo,
  VcsInfo,
  OpenCodeEvent,
  OpenCodeClient,
  WebSearchProvider,
} from "../promise"
import { Worktree } from "@opencode/schema/worktree"
import { SessionID } from "@opencode/schema/session-id"
import { SessionMessage } from "@opencode/schema/session-message"
import {
  ClientError,
  isFormAlreadySettledError,
  isFormNotFoundError,
  isMessageNotFoundError,
  isPermissionNotFoundError,
  isSessionNotFoundError,
  type SessionPromptInput,
} from "../promise"
import { createStore, produce, reconcile } from "solid-js/store"
import type { SessionInbox } from "@opencode/schema/session-inbox"
import { batch, createEffect, createMemo, createSignal, onCleanup } from "solid-js"

export type DataSessionStatus = "idle" | "running"
/**
 * Where a pending user prompt stands relative to the runner: `starting` is promoted at the next idle boundary,
 * `steering` waits for the next step boundary of an execution that already delivered input, `stranded` outlived an
 * execution that ended without delivering it, and `queued` waits for every steer to drain.
 */
export type DataPendingStatus = "starting" | "steering" | "stranded" | "queued"
type OpenCodeEventMap = { [Type in OpenCodeEvent["type"]]: Extract<OpenCodeEvent, { type: Type }> }

export type CreateDataInput = {
  readonly api: () => OpenCodeClient
  readonly directory: string
  /** Raw-message window used for an initial transcript read. Older pages retain their normal size. */
  readonly initialMessageLimit?: () => number
  readonly event: {
    readonly on: <Type extends OpenCodeEvent["type"]>(
      type: Type,
      handler: (event: OpenCodeEventMap[Type]) => void,
    ) => () => void
    readonly listen: (handler: (event: { name: OpenCodeEvent["type"]; details: OpenCodeEvent }) => void) => () => void
  }
  readonly connection?: {
    readonly status: () => "connected" | "connecting" | "reconnecting"
  }
  /** Receives failed event-driven reads. Explicit reads still reject to their caller. */
  readonly onError?: (error: unknown) => void
  /**
   * Drops the payload of inline `data:` files in tool results before they enter the store. For clients that never
   * render tool-result files: a session full of screenshots otherwise keeps hundreds of MB of base64 alive. A function
   * is read for each message and event, so a client can follow a setting that changes while it runs.
   */
  readonly omitToolFileData?: boolean | (() => boolean)
}

const messagePageLimit = 20
// Sizes of the older pages that a new read of the newest page may read to reach the loaded history. They grow: a
// short gap costs one small page, and the longest gap that is closed costs three requests.
const bridgePageLimits = [20, 40, 140]
// Trailing window for event bursts that each ask for the same refetch.
export const settleMs = 150

// Global MCP elicitations temporarily use "global" instead of a real session ID, so the
// server cannot recover their Location when settling them. Preserve the event Location
// until MCP elicitations carry session ownership.
export type FormWithLocation = FormInfo & { readonly location?: LocationRef }
type ShellWithLocation = ShellInfo & { readonly location: LocationRef }

type LocationData = {
  info?: LocationGetOutput
  vcs?: VcsInfo
  agent?: AgentInfo[]
  command?: CommandInfo[]
  config?: ConfigEntry[]
  integration?: IntegrationInfo[]
  mcpServer?: McpServer[]
  mcpResource?: McpResource[]
  model?: ModelInfo[]
  plugin?: PluginInfo[]
  provider?: ProviderInfo[]
  catalogReady?: boolean
  reference?: ReferenceInfo[]
  websearch?: WebSearchProvider[]
  // The Go allowance and Console budgets of the OpenCode Console workspace the location is signed in to; null when it
  // isn't signed in.
  usageLimits?: UsageLimitsInfo | null
  // Currently running shell commands for this location, keyed by shell id. Entries are removed
  // once the command exits or is deleted, so this only ever holds in-flight shells.
  shell?: Record<string, ShellWithLocation>
  skill?: SkillInfo[]
  // Resolved feature flags the server reports for clients; a flag not listed is off.
  flags?: Record<string, boolean>
}

type Store = {
  session: {
    info: Record<string, SessionInfo>
    missing: Record<string, true | undefined>
    // Family index keyed by a family's root (or furthest-known-ancestor when the
    // true root is not yet loaded). The value is a flat deduplicated list of every
    // session ID in that family, including the key itself once its info arrives.
    family: Record<string, string[]>
    active: Record<string, DataSessionStatus>
    message: Record<string, SessionMessageInfo[]>
    messageCursor: Record<string, string | undefined>
    messageLoading: Record<string, boolean>
    pending: Record<string, SessionInboxInfo[]>
    permission: Record<string, PermissionRequest[]>
    // Pending forms keyed by owner: a session ID or the temporary "global" elicitation sentinel.
    form: Record<string, FormWithLocation[]>
  }
  project: {
    info: Record<string, Project>
    permission: Record<string, PermissionSavedInfo[]>
  }
  location: Record<string, LocationData>
  // Running background jobs keyed by job id, for the session trees that synced them. Settled jobs are removed.
  job: Record<string, JobInfo>
  // Job ids the server listed for each synced tree root (it filters descendants itself), plus ids that events added
  // for owners known to be in the tree. Loaded session info only reaches direct children, so walking parents alone
  // would drop a grandchild's jobs.
  jobTree: Record<string, Record<string, true>>
}

export function locationKey(location: LocationRef) {
  return JSON.stringify([location.directory, location.workspaceID])
}

const catalogEvents = [
  "provider.updated",
  "model.updated",
  "agent.updated",
  "command.updated",
  "skill.updated",
] as const
type CatalogEvent = (typeof catalogEvents)[number]

function isCatalogEvent(type: string): type is CatalogEvent {
  return catalogEvents.some((catalog) => catalog === type)
}

function locationQuery(ref: LocationRef) {
  return { directory: ref.directory }
}

function optimisticFiles(files: SessionPromptInput["files"]) {
  const items = files?.flatMap((file) => {
    if (!file.uri.startsWith("data:")) return []
    const comma = file.uri.indexOf(",")
    if (comma < 0) return []
    const header = file.uri.slice(5, comma)
    const parts = header.split(";")
    if (!parts.slice(1).some((part) => part.toLowerCase() === "base64")) return []
    const item: NonNullable<Extract<SessionInboxInfo, { type: "user" }>["payload"]["files"]>[number] = {
      data: file.uri.slice(comma + 1),
      mime: parts[0] || "application/octet-stream",
      source: { type: "inline" },
    }
    if (file.name !== undefined) item.name = file.name
    if (file.description !== undefined) item.description = file.description
    if (file.mention !== undefined) item.mention = { ...file.mention }
    return [item]
  })
  return items?.length ? items : undefined
}

// Keeps an empty `data:<mime>;base64,` URI so the item still says what it was. It is built from `mime` because any
// slice of the original URI is a V8 sliced string that keeps the whole payload alive.
function omitFileData(content: [ToolContent, ...ToolContent[]]): [ToolContent, ...ToolContent[]] {
  const omit = (item: ToolContent): ToolContent =>
    item.type === "file" && item.uri.startsWith("data:") ? { ...item, uri: `data:${item.mime};base64,` } : item
  return [omit(content[0]), ...content.slice(1).map(omit)]
}

const hasFileData = (part: Extract<SessionMessageInfo, { type: "assistant" }>["content"][number]) =>
  part.type === "tool" &&
  "content" in part.state &&
  !!part.state.content?.some((item) => item.type === "file" && item.uri.startsWith("data:"))

// A tool file whose `data:` payload `omitFileData` emptied.
const isDroppedFile = (item: ToolContent) => item.type === "file" && item.uri === `data:${item.mime};base64,`

const hasDroppedFileData = (message: SessionMessageInfo) =>
  message.type === "assistant" &&
  message.content.some(
    (part) => part.type === "tool" && "content" in part.state && !!part.state.content?.some(isDroppedFile),
  )

// A message that later events still change. A client that missed those events holds it as it was.
const unsettled = (message: SessionMessageInfo) =>
  message.type === "assistant"
    ? !message.time.completed ||
      message.content.some(
        (part) => part.type === "tool" && (part.state.status === "streaming" || part.state.status === "running"),
      )
    : (message.type === "shell" || message.type === "compaction") && message.status === "running"

// Whether messages lie between the loaded history and a newer read of the transcript, both oldest first: neither
// starts inside the other.
function apart(history: SessionMessageInfo[], fetched: SessionMessageInfo[]) {
  const oldest = history[0]
  const first = fetched[0]
  if (!oldest || !first) return false
  return !history.some((item) => item.id === first.id) && !fetched.some((item) => item.id === oldest.id)
}

// The loaded messages older than a newer read of the transcript, or undefined when the read does not start inside
// the loaded history.
function before(history: SessionMessageInfo[], fetched: SessionMessageInfo[]) {
  const at = history.findIndex((item) => item.id === fetched[0]?.id)
  return at < 0 ? undefined : history.slice(0, at)
}

type PartChange = "updated" | "ended" | "progress"

// A read can miss a live transition and still know more about a sibling part. Match the same
// identities as the stream: a tool call ID, or a zero-based ordinal within text or reasoning.
function mergeAssistant(
  server: SessionMessageAssistant,
  current: SessionMessageAssistant,
  changes: ReadonlyMap<string, PartChange>,
): SessionMessageAssistant {
  const parts = (row: SessionMessageAssistant) => {
    const ordinal = { text: 0, reasoning: 0 }
    return new Map(
      row.content.map((part) => [
        part.type === "tool" ? `tool:${part.id}` : `${part.type}:${ordinal[part.type]++}`,
        part,
      ]),
    )
  }
  const content = parts(server)
  for (const [key, part] of parts(current)) {
    const change = changes.get(`${current.id}:${key}`)
    if (!change) continue
    const read = content.get(key)
    if (!read) {
      content.set(key, part)
      continue
    }
    if (read.type === "tool" && part.type === "tool") {
      if (read.state.status === "completed" || read.state.status === "error") continue
      if (
        part.state.status === "streaming" &&
        (read.state.status === "running" || read.state.input.length > part.state.input.length)
      )
        continue
      if (part.state.status === "running" && read.state.status === "running") {
        if (change === "progress")
          content.set(key, { ...read, state: { ...read.state, metadata: part.state.metadata } })
        continue
      }
      content.set(key, part)
      continue
    }
    if (read.type === "tool" || part.type === "tool") continue
    if (read.type === "reasoning" && read.time?.completed !== undefined) continue
    if (server.time.completed !== undefined) continue
    if (change === "ended" || part.text.length > read.text.length) content.set(key, part)
  }
  const latest = server.time.completed === undefined ? current : server
  return {
    ...latest,
    // A retry can be scheduled or cleared after the failed step has already settled.
    retry: current.time.completed !== undefined ? current.retry : latest.retry,
    time: {
      ...latest.time,
      firstToken: server.time.firstToken ?? current.time.firstToken,
      streamed: server.time.streamed ?? current.time.streamed,
    },
    content: [...content.values()],
  }
}

// Returns the same message when there is nothing to drop, so the store keeps its objects.
function omitMessageFileData(message: SessionMessageInfo): SessionMessageInfo {
  if (message.type !== "assistant" || !message.content.some(hasFileData)) return message
  return {
    ...message,
    content: message.content.map((part) =>
      part.type === "tool" && "content" in part.state && part.state.content
        ? { ...part, state: { ...part.state, content: omitFileData(part.state.content) } }
        : part,
    ),
  }
}

function formRequestOptions(sessionID: string, ref?: LocationRef) {
  if (sessionID !== "global" || !ref) return undefined
  return {
    headers: {
      "x-opencode-directory": encodeURIComponent(ref.directory),
    },
  }
}

function createSync() {
  // `started` is false while a reload waits for the load it replaces. Invalidations that land in
  // that window are already covered, since the reload has not read anything yet.
  type Pending = { promise: Promise<void>; invalidated: boolean; started: boolean }
  const state = new Map<string, true | Pending>()
  const start = (key: string, load: () => Promise<void>, wait?: Promise<void>) => {
    const entry: Pending = { promise: Promise.resolve(), invalidated: false, started: !wait }
    state.set(key, entry)
    const run = () => {
      if (state.get(key) !== entry) return Promise.resolve()
      entry.started = true
      return load()
    }
    entry.promise = (wait ? wait.catch(() => undefined).then(run) : run())
      .then(() => {
        if (state.get(key) === entry && !entry.invalidated) state.set(key, true)
      })
      .finally(() => {
        if (state.get(key) === entry) state.delete(key)
      })
    return entry.promise
  }
  return {
    run(key: string, load: () => Promise<void>) {
      const active = state.get(key)
      if (active === true) return Promise.resolve()
      if (!active) return start(key, load)
      if (!active.invalidated) return active.promise
      return start(key, load, active.promise)
    },
    complete(key: string) {
      if (state.has(key)) return
      state.set(key, true)
    },
    has(key: string) {
      return state.has(key)
    },
    pending(key: string) {
      const active = state.get(key)
      return active !== undefined && active !== true
    },
    forget(key: string) {
      state.delete(key)
    },
    invalidate(key?: string) {
      if (key) {
        const active = state.get(key)
        if (active === true) state.delete(key)
        if (active !== undefined && active !== true && active.started) active.invalidated = true
        return
      }
      state.forEach((active, current) => {
        if (active === true) state.delete(current)
        if (active !== true && active.started) active.invalidated = true
      })
    },
  }
}

const CHILD_PAGE = 200
// TODO: `sequence` and SEQUENCE_HANDOFF_MS patch a rare ordering race: a
// `!shell` or `/command` sent behind a prompt that waits on a gate (the
// desktop browser's attachment) must not reach the server before it. That is
// fine for now and needs no core, server or protocol change. `session.prompt`
// and `session.compact` already return on durable admission: core's
// SessionInbox.admit and admitCompaction publish `session.inbox.enqueued`
// (one `session_inbox` row), SessionExecution.wake starts the work, and its
// progress arrives as events. `session.shell` and `session.command` do not:
// Session.shell joins its fiber until the process exits, publishing
// `session.shell.started` and `session.shell.ended` on the way, and
// SessionCommand.execute runs the command, whose template may run shell,
// before it prompts, so their POST stays open for the whole run. Admitting
// both through the inbox, returning on admission and streaming output and
// completion as events would make this chain as deterministic as prompt and
// compact, and both could then go. The gate exists because the browser
// plugin's `attach` RPC needs an existing session; `session.create` already
// takes `permissions`, but nothing attaches at creation today.
// How long a sequenced request that stays open holds its session's send chain
// once it has left: time to reach the server before the next send does.
const SEQUENCE_HANDOFF_MS = 250
const DELETED_SESSION_LIMIT = 512

export function createData(config: CreateDataInput) {
  const api = config.api
  let disposed = false
  onCleanup(() => (disposed = true))

  function refresh(load: () => Promise<unknown>) {
    if (disposed || (config.connection && config.connection.status() !== "connected")) return
    void load().catch(refreshFailed)
  }

  // Copies back only the emptied tool files: live events may have moved the message on since the server read it.
  function restoreMessageFiles(sessionID: string, messageID: string) {
    return api()
      .session.message.get({ sessionID, messageID })
      .then((item) => {
        if (item.type !== "assistant" || omitFiles()) return
        message.editAssistant(sessionID, item.id, (assistant) => {
          assistant.content.forEach((part) => {
            if (part.type !== "tool" || !("content" in part.state) || !part.state.content?.some(isDroppedFile)) return
            const fetched = item.content.findLast((other) => other.type === "tool" && other.id === part.id)
            if (fetched?.type === "tool" && "content" in fetched.state && fetched.state.content)
              part.state.content = fetched.state.content
          })
        })
      })
  }

  function refreshFailed(error: unknown) {
    if (disposed || (config.connection && config.connection.status() !== "connected")) return
    if (isSessionNotFoundError(error)) {
      markDeleted(error.sessionID)
      return
    }
    if (isMessageNotFoundError(error)) return
    if (config.onError) return config.onError(error)
    console.error("Failed to refresh client data", error)
  }

  // Runs `load` once a burst of same-key events goes quiet, so N events cost one refetch.
  const settling = new Map<string, ReturnType<typeof setTimeout>>()
  onCleanup(() => settling.forEach((timer) => clearTimeout(timer)))
  function settle(key: string, load: () => Promise<unknown>) {
    clearTimeout(settling.get(key))
    settling.set(
      key,
      setTimeout(() => {
        settling.delete(key)
        refresh(load)
      }, settleMs),
    )
  }

  const [store, setStore] = createStore<Store>({
    session: {
      info: {},
      missing: {},
      family: {},
      active: {},
      message: {},
      messageCursor: {},
      messageLoading: {},
      pending: {},
      permission: {},
      form: {},
    },
    project: {
      info: {},
      permission: {},
    },
    location: {},
    job: {},
    jobTree: {},
  })

  const [defaultLocation, setDefaultLocation] = createSignal<LocationRef>({ directory: config.directory })
  const sessions = createMemo(() =>
    Object.values(store.session.info).toSorted((a, b) => b.time.updated - a.time.updated),
  )
  const messageIndex = new Map<string, Map<string, number>>()
  // A compaction keeps its start ID when it settles, so the index alone cannot recognize a replay.
  const compactionSeq = new Map<string, number>()
  // Sessions whose transcript starts at a known place in the server's: a page read, or the session's creation.
  // Only these keep their older pages when the newest page is read again. A transcript that events alone built
  // has no cursor to the messages before it.
  const anchored = new Set<string>()
  // Inputs by session that an inbox read stopped listing: delivered or cancelled while the event was missed. Their
  // rows stay where they were admitted until a transcript read places or drops them.
  const stranded = new Map<string, Set<string>>()
  const omitFiles = () =>
    typeof config.omitToolFileData === "function" ? config.omitToolFileData() : config.omitToolFileData === true
  const stored = (message: SessionMessageInfo) => (omitFiles() ? omitMessageFileData(message) : message)
  const sync = createSync()
  let activeUpdates: Map<string, DataSessionStatus | undefined> | undefined
  // Job events that arrive while a tree's list is in flight, applied over its response: the latest info, or undefined
  // once settled.
  const jobUpdates = new Map<string, Map<string, JobInfo | undefined>>()
  const pendingUpdates = new Map<string, Map<string, SessionInboxInfo | SessionInbox.Delivery | undefined>>()
  const formUpdates = new Map<string, Map<string, FormInfo | undefined>>()
  // Only new rows sit outside the history window. Updates to existing rows keep their place.
  type MessageRead = {
    rows: Map<string, "added" | "updated">
    parts: Map<string, PartChange>
    fallback?: string
    missed?: boolean
  }
  const messageReads = new Map<string, MessageRead>()
  // A move may race any number of family reads before we know which children they include.
  type Move = Pick<SessionInfo, "location" | "projectID" | "subpath">
  const sessionReads = new Set<Map<string, Move>>()

  function setSessionActive(sessionID: string, status: DataSessionStatus) {
    activeUpdates?.set(sessionID, status)
    setStore("session", "active", sessionID, status)
  }

  function removePending(sessionID: string, inboxID?: string) {
    if (!inboxID) return
    pendingUpdates.get(sessionID)?.set(inboxID, undefined)
    if (store.session.pending[sessionID]?.some((item) => item.id === inboxID))
      setStore(
        "session",
        "pending",
        sessionID,
        (store.session.pending[sessionID] ?? []).filter((item) => item.id !== inboxID),
      )
  }

  function removePermission(sessionID: string, requestID: string) {
    const requests = store.session.permission[sessionID]
    if (!requests?.some((request) => request.id === requestID)) return
    setStore(
      "session",
      "permission",
      sessionID,
      requests.filter((request) => request.id !== requestID),
    )
  }

  function removeForm(sessionID: string, formID: string, ref?: LocationRef) {
    formUpdates.get(sessionID)?.set(formID, undefined)
    const forms = store.session.form[sessionID]
    if (!forms) return false
    const location = ref && locationKey(ref)
    const next = forms.filter((form) => {
      if (form.id !== formID) return true
      if (sessionID !== "global" || !location) return false
      return !form.location || locationKey(form.location) !== location
    })
    if (next.length === forms.length) return false
    setStore("session", "form", sessionID, next)
    return true
  }

  function settleForm(input: SessionFormCancelInput, ref: LocationRef | undefined, request: Promise<void>) {
    return request
      .catch((error: unknown) => {
        if ((!isFormNotFoundError(error) && !isFormAlreadySettledError(error)) || error.id !== input.formID) throw error
      })
      .then(() => {
        if (!removeForm(input.sessionID, input.formID, ref)) return
        result.session.form.invalidate(input.sessionID, ref)
        void result.session.form.sync(input.sessionID, ref).catch(() => undefined)
      })
  }

  function updatePending(sessionID: string, inboxID: string, delivery: SessionInbox.Delivery) {
    const index = store.session.pending[sessionID]?.findIndex((item) => item.id === inboxID) ?? -1
    const item = store.session.pending[sessionID]?.[index]
    pendingUpdates.get(sessionID)?.set(inboxID, item ? { ...item, delivery } : delivery)
    if (index < 0 || !item || item.delivery === delivery) return
    setStore("session", "pending", sessionID, index, { ...item, delivery })
  }

  // Inbox IDs of optimistic admissions awaiting acknowledgement, so rejection
  // only rolls back unacknowledged rows and a pending re-fetch cannot wipe a
  // row the server does not know about yet. Prompts clear on their durable
  // echo, positive pending read, or rollback; compactions also reconcile the
  // POST's canonical ID.
  const outbox = new Set<string>()

  // Session IDs of optimistic create admissions still awaiting acknowledgement
  // (the session.created echo or the create response itself). A failed create
  // only rolls back a session the server never acknowledged. Unlike
  // `creating`, this clears on the echo rather than request settlement.
  const sessionOutbox = new Set<string>()

  // In-flight optimistic creates by session ID. prompt() gates its POST on
  // this so a prompt sent to a still-creating session waits for the session
  // to exist server-side instead of failing with "not found".
  const creating = new Map<string, Promise<unknown>>()

  // Per-session send chain: prompts, compactions and the requests a caller
  // puts in it with `sequence` must reach the server in submission order.
  // Each waits for the previous POST to settle, so one failure does not block
  // the next.
  const sending = new Map<string, Promise<unknown>>()
  const messageLoads = new Map<string, Promise<unknown>>()
  const compacting = new Map<string, { id: string; observed: Set<string>; request: Promise<SessionInboxCompaction> }>()
  onCleanup(() => compacting.clear())

  // Register `promise` under `key` until it settles. A later registration
  // replaces an earlier one; settlement only clears its own entry.
  function track(map: Map<string, Promise<unknown>>, key: string, promise: Promise<unknown>) {
    map.set(key, promise)
    const settle = () => {
      if (map.get(key) === promise) map.delete(key)
    }
    void promise.then(settle, settle)
  }

  // Capture creation before settlement clears its entry, so dependent RPCs still see a failed create. The chain's
  // link is the request itself, or `link` of it for a request that stays open after the server has it.
  function sendAdmission<Value>(
    sessionID: string,
    send: () => Promise<Value>,
    gate?: Promise<unknown>,
    link?: (request: Promise<Value>) => Promise<unknown>,
  ) {
    const created = creating.get(sessionID)
    const previous = sending.get(sessionID)
    const request = Promise.resolve()
      .then(() => Promise.all([gate, created, previous]))
      .then(send)
    track(
      sending,
      sessionID,
      (link?.(request) ?? request).catch(() => undefined),
    )
    return request
  }

  // Upsert an admitted inbox item into pending and (for user and synthetic
  // items) the visible transcript. Used by the inbox.enqueued
  // handler and by optimistic admission; the upsert is what reconciles
  // the durable echo with an optimistic placeholder — the durable payload and
  // times replace the client's guess.
  function admitLocal(item: SessionInboxInfo) {
    batch(() => {
      const pending = store.session.pending[item.sessionID] ?? []
      const at = pending.findIndex((entry) => entry.id === item.id)
      setStore(
        "session",
        "pending",
        item.sessionID,
        at < 0 ? [...pending, item] : pending.map((entry, index) => (index === at ? item : entry)),
      )
      if (item.type === "compaction") return
      materializeInboxMessage(item)
    })
  }

  function materializeInboxMessage(item: SessionInboxInfo) {
    if (item.type !== "user" && item.type !== "synthetic") return
    message.update(item.sessionID, (draft, index) => {
      const row =
        item.type === "user"
          ? { id: item.id, type: "user" as const, ...item.payload, time: { created: item.time.created } }
          : { id: item.id, type: "synthetic" as const, ...item.payload, time: { created: item.time.created } }
      const position = index.get(item.id)
      if (position === undefined) return message.append(draft, index, row)
      draft[position] = row
    })
  }

  // Remove an inbox item from pending, input, and the visible transcript.
  // Used by the inbox.cancelled handler and by optimistic rollback.
  function retractLocal(sessionID: string, inboxID: string) {
    batch(() => {
      removePending(sessionID, inboxID)
      if (!messageIndex.get(sessionID)?.has(inboxID)) return
      message.update(sessionID, (draft, index) => {
        const position = index.get(inboxID)
        if (position === undefined) return
        draft.splice(position, 1)
        index.delete(inboxID)
        message.reindex(draft, index, position)
      })
    })
  }

  // Text and reasoning parts whose start this client saw. A part already open when its message was
  // read comes back empty and missed its earlier deltas, so it waits for its ended event's full text.
  // A part that arrives with text already has its prefix, so later deltas still extend it.
  const streaming = new Map<string, "live" | "reloaded">()
  const streamKey = (kind: string, data: { assistantMessageID: string; ordinal: number }) =>
    `${data.assistantMessageID}:${kind}:${data.ordinal}`
  const clearStreaming = (sessionID: string, keep?: (id: string, key: string) => boolean | undefined) => {
    const ids = messageIndex.get(sessionID)
    if (!ids) return
    for (const key of streaming.keys()) {
      const id = key.slice(0, key.indexOf(":"))
      if (!ids.has(id)) continue
      const state = keep?.(id, key)
      if (state === undefined) streaming.delete(key)
      if (state === false) streaming.set(key, "reloaded")
    }
  }
  const message = {
    changed(sessionID: string, id: string) {
      const read = messageReads.get(sessionID)?.rows
      if (read && !read.has(id)) read.set(id, messageIndex.get(sessionID)?.has(id) ? "updated" : "added")
    },
    update(sessionID: string, fn: (messages: SessionMessageInfo[], index: Map<string, number>) => void) {
      setStore(
        "session",
        "message",
        produce((draft) => {
          fn((draft[sessionID] ??= []), index(sessionID))
        }),
      )
    },
    append(messages: SessionMessageInfo[], index: Map<string, number>, item: SessionMessageInfo) {
      if (index.has(item.id)) return
      index.set(item.id, messages.length)
      messages.push(item)
    },
    insert(sessionID: string, item: SessionMessageInfo) {
      message.update(sessionID, (draft, index) => {
        if (!index.has(item.id)) messageReads.get(sessionID)?.rows.set(item.id, "added")
        message.append(draft, index, item)
      })
    },
    // Missing rows stay unloaded; a concurrent transcript read revalidates missed durable events.
    editAssistant(sessionID: string, messageID: string, fn: (assistant: SessionMessageAssistant) => void) {
      if (!messageIndex.get(sessionID)?.has(messageID)) return
      message.update(sessionID, (draft, index) => {
        const position = index.get(messageID)
        const item = position === undefined ? undefined : draft[position]
        if (item?.type !== "assistant") return
        message.changed(sessionID, messageID)
        fn(item)
      })
    },
    editTool(
      event: Extract<OpenCodeEvent, { type: `session.tool.${string}` }>,
      fn: (tool: SessionMessageAssistantTool) => PartChange | void,
    ) {
      message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
        const tool = assistant.content.findLast(
          (item): item is SessionMessageAssistantTool => item.type === "tool" && item.id === event.data.id,
        )
        if (!tool) {
          if ("durable" in event && event.durable) message.missed(event.data.sessionID)
          return
        }
        const change = fn(tool)
        if (change) messageReads.get(event.data.sessionID)?.parts.set(`${assistant.id}:tool:${tool.id}`, change)
      })
    },
    // A reconnect may have missed the assistant, a part start or the call preceding a result.
    // Re-read once after the in-flight snapshot when a durable event cannot be applied.
    missed(sessionID: string) {
      const read = messageReads.get(sessionID)
      if (!read || read.missed) return
      read.missed = true
      result.session.message.invalidate(sessionID)
      refresh(() => result.session.message.sync(sessionID))
    },
    activeAssistant(messages: SessionMessageInfo[]) {
      const item = messages.findLast((item) => item.type === "assistant" && !item.time.completed)
      return item?.type === "assistant" ? item : undefined
    },
    clearRetry(sessionID: string, messages: SessionMessageInfo[]) {
      const item = messages.findLast((item) => item.type === "assistant")
      if (item?.type !== "assistant" || !item.retry) return
      message.changed(sessionID, item.id)
      item.retry = undefined
    },
    shell(messages: SessionMessageInfo[], shellID: string) {
      const item = messages.findLast((item) => item.type === "shell" && item.shellID === shellID)
      return item?.type === "shell" ? item : undefined
    },
    compaction(messages: SessionMessageInfo[]) {
      const item = messages.findLast((item) => item.type === "compaction" && item.status === "running")
      return item?.type === "compaction" ? item : undefined
    },
    reindex(messages: SessionMessageInfo[], index: Map<string, number>, start: number) {
      for (let position = start; position < messages.length; position++) {
        const item = messages[position]
        if (item) index.set(item.id, position)
      }
    },
  }

  function index(sessionID: string) {
    const existing = messageIndex.get(sessionID)
    if (existing) return existing
    const created = new Map<string, number>()
    messageIndex.set(sessionID, created)
    return created
  }

  // Every direct subagent, not only the server's default first page, so a root's family cost
  // counts all of them. Pages stay newest first, the order the family index has always used.
  async function listChildren(input: SessionListInput): Promise<SessionInfo[]> {
    const page = await api().session.list(input)

    if (page.data.length < CHILD_PAGE || !page.cursor.next) return page.data

    return [...page.data, ...(await listChildren({ cursor: page.cursor.next, limit: CHILD_PAGE }))]
  }

  // Walk parentID upward through loaded session info to the family root. When a
  // parent's info is missing, that missing ID is the furthest-known ancestor and
  // is returned so orphan subtrees group under it until the parent arrives. A
  // seen set guards against parent cycles, stopping at the last non-repeating
  // ancestor.
  function resolveRoot(sessionID: string) {
    let current = sessionID
    let parentID = store.session.info[sessionID]?.parentID
    const seen = new Set([sessionID])
    while (parentID) {
      if (seen.has(parentID)) break
      seen.add(parentID)
      current = parentID
      parentID = store.session.info[parentID]?.parentID
    }
    return current
  }

  // Register one session into the family index. Idempotent: syncing an
  // existing session never duplicates its ID. When a tentative family keyed by
  // sessionID exists (descendants arrived while sessionID's own info was
  // absent) but sessionID turns out to have a parent, fold the orphan subtree
  // into the resolved root's family and drop the tentative entry.
  function registerSession(sessionID: string) {
    const info = store.session.info[sessionID]
    if (!info) return
    const rootID = resolveRoot(sessionID)
    setStore(
      "session",
      "family",
      produce((draft) => {
        if (sessionID !== rootID && draft[sessionID]) {
          const members = (draft[rootID] ??= [])
          for (const id of draft[sessionID]) {
            if (!members.includes(id)) members.push(id)
          }
          delete draft[sessionID]
        }
        const family = (draft[rootID] ??= [])
        if (!family.includes(sessionID)) family.push(sessionID)
      }),
    )
  }

  function syncMessages(sessionID: string, read: (live: MessageRead) => Promise<void>) {
    return sync.run(`session.message:${sessionID}`, async () => {
      const live: MessageRead = { rows: new Map(), parts: new Map() }
      messageReads.set(sessionID, live)
      try {
        await read(live)
      } finally {
        if (messageReads.get(sessionID) === live) messageReads.delete(sessionID)
      }
    })
  }

  function clearTranscript(sessionID: string) {
    sync.forget(`session.message:${sessionID}`)
    messageReads.delete(sessionID)
    messageLoads.delete(sessionID)
    compactionSeq.delete(sessionID)
    clearStreaming(sessionID)
    messageIndex.delete(sessionID)
    anchored.delete(sessionID)
    stranded.delete(sessionID)
  }

  function evictSession(sessionID: string) {
    if (sessionOutbox.has(sessionID)) return
    sync.invalidate(`session.pending:${sessionID}`)
    clearTranscript(sessionID)
    // Keep unacknowledged submissions until their echo or rollback settles them.
    const pending = store.session.pending[sessionID]?.filter((item) => outbox.has(item.id)) ?? []
    const messages = store.session.message[sessionID]?.filter((item) => outbox.has(item.id)) ?? []
    if (messages.length) messageIndex.set(sessionID, new Map(messages.map((item, index) => [item.id, index])))
    setStore(
      "session",
      produce((draft) => {
        delete draft.message[sessionID]
        delete draft.messageCursor[sessionID]
        delete draft.messageLoading[sessionID]
        delete draft.pending[sessionID]
        if (messages.length) draft.message[sessionID] = messages
        if (pending.length) draft.pending[sessionID] = pending
      }),
    )
  }

  let deletionEpoch = 0
  const deletedAt = new Map<string, number>()

  function clearDeleted(sessionID: string) {
    deletedAt.delete(sessionID)
    if (store.session.missing[sessionID]) setStore("session", "missing", sessionID, undefined)
  }

  function markDeleted(sessionID: string) {
    if (sessionOutbox.has(sessionID)) return
    batch(() => {
      deletedAt.delete(sessionID)
      deletedAt.set(sessionID, ++deletionEpoch)
      if (deletedAt.size > DELETED_SESSION_LIMIT) {
        const oldest = deletedAt.keys().next().value
        if (oldest !== undefined) {
          deletedAt.delete(oldest)
          setStore("session", "missing", oldest, undefined)
        }
      }
      setStore("session", "missing", sessionID, true)
      removeSession(sessionID)
    })
  }

  function evictMissing(error: unknown): never {
    if (isSessionNotFoundError(error)) markDeleted(error.sessionID)
    throw error
  }

  function removeSession(sessionID: string) {
    activeUpdates?.set(sessionID, undefined)
    removeJobTree(sessionID)
    store.session.pending[sessionID]?.forEach((item) => outbox.delete(item.id))
    clearTranscript(sessionID)
    formUpdates.delete(sessionID)
    sync.invalidate(`session:${sessionID}`)
    sync.invalidate(`session.family:${sessionID}`)
    sync.invalidate(`session.pending:${sessionID}`)
    sync.invalidate(`session.permission:${sessionID}`)
    sync.invalidate(`session.form:${sessionID}:`)
    setStore(
      "session",
      produce((draft) => {
        delete draft.info[sessionID]
        delete draft.active[sessionID]
        delete draft.message[sessionID]
        delete draft.messageCursor[sessionID]
        delete draft.messageLoading[sessionID]
        delete draft.pending[sessionID]
        delete draft.permission[sessionID]
        delete draft.form[sessionID]
        for (const [rootID, family] of Object.entries(draft.family)) {
          const next = family.filter((id) => id !== sessionID)
          if (next.length === 0) delete draft.family[rootID]
          else draft.family[rootID] = next
        }
      }),
    )
  }

  function handleEvent(event: OpenCodeEvent) {
    if (
      "durable" in event &&
      event.durable &&
      event.type !== "session.step.started" &&
      "assistantMessageID" in event.data &&
      !messageIndex.get(event.data.sessionID)?.has(event.data.assistantMessageID)
    )
      message.missed(event.data.sessionID)
    if (event.type === "session.compaction.ended" || event.type === "session.compaction.failed") {
      if ((compactionSeq.get(event.data.sessionID) ?? -1) >= event.durable.seq) return
      compactionSeq.set(event.data.sessionID, event.durable.seq)
    }
    switch (event.type) {
      case "server.connected": {
        const updates = new Map<string, DataSessionStatus | undefined>()
        activeUpdates = updates
        refresh(() =>
          api()
            .session.active()
            .then((active) => {
              if (activeUpdates !== updates) return
              // Lifecycle events received during hydration supersede the snapshot.
              const snapshot = new Map<string, DataSessionStatus>(Object.keys(active).map((id) => [id, "running"]))
              updates.forEach((status, id) => {
                if (status === undefined) return snapshot.delete(id)
                snapshot.set(id, status)
              })
              activeUpdates = undefined
              setStore("session", "active", reconcile(Object.fromEntries(snapshot)))
              // Sessions created before this connection (while disconnected, or before the client started)
              // never delivered `session.created`; without their info a running child never joins its root's family.
              snapshot.forEach((status, id) => {
                if (status === "running" && !store.session.info[id]) refresh(() => result.session.sync(id))
              })
            })
            .catch(() => {
              if (activeUpdates === updates) activeUpdates = undefined
            }),
        )
        refresh(() =>
          api()
            .location.get({ location: locationQuery(defaultLocation()) })
            .then((location) => {
              const key = locationKey(location)
              setStore("location", key, { info: location })
            }),
        )
        refresh(() => result.location.vcs.sync())
        refresh(() => result.project.sync())
        Object.entries(store.location).forEach(([key, data]) => {
          if (data.flags === undefined || dormantFlags.has(key)) return
          const ref = JSON.parse(key) as [string, string | null]
          const location = { directory: ref[0], workspaceID: ref[1] ?? undefined }
          flags.invalidate(location)
          refresh(() => flags.sync(location))
        })
        Object.keys(store.jobTree).forEach((sessionID) => {
          result.job.invalidate(sessionID)
          refresh(() => result.job.sync(sessionID))
        })
        return
      }
      case "experimental.job.updated": {
        const info = event.data.info
        const running = info.status === "running"
        jobUpdates.forEach((updates) => updates.set(info.id, running ? info : undefined))
        if (!running) {
          if (!store.job[info.id]) return
          setStore(
            produce((draft) => {
              delete draft.job[info.id]
              Object.values(draft.jobTree).forEach((members) => delete members[info.id])
            }),
          )
          return
        }
        setStore(
          produce((draft) => {
            draft.job[info.id] = info
            Object.entries(draft.jobTree).forEach(([rootID, members]) => {
              if (jobWithin(info, rootID)) members[info.id] = true
            })
          }),
        )
        return
      }
      case "project.updated":
        setStore("project", "info", event.data.id, reconcile(event.data))
        return
      case "session.created":
        clearDeleted(event.data.sessionID)
        sessionOutbox.delete(event.data.sessionID)
        result.session.invalidate(event.data.sessionID)
        refresh(() => result.session.sync(event.data.sessionID))
        // Band-aid: a newly created session starts empty, so live events can be its source of truth.
        // Fetching pending inputs and projected messages separately lets promotion move an input between snapshots,
        // causing both requests to miss it and overwrite event-built state. Skip those racy initial reads until
        // hydration can load pending and projected messages atomically.
        sync.complete(`session.pending:${event.data.sessionID}`)
        sync.complete(`session.message:${event.data.sessionID}`)
        anchored.add(event.data.sessionID)
        return
      case "session.deleted":
        markDeleted(event.data.sessionID)
        return
      case "session.usage.updated":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, {
            cost: event.data.cost,
            tokens: event.data.tokens,
          })
        return
      case "session.agent.selected": {
        const previous = store.session.info[event.data.sessionID]?.agent
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "agent", event.data.agent)
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "agent-switched",
          agent: event.data.agent,
          previous,
          time: { created: event.created },
        })
        return
      }
      case "session.model.selected": {
        const current = store.session.info[event.data.sessionID]?.model
        const previous = event.data.previous ?? (current ? { ...current } : undefined)
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "model", reconcile(event.data.model))
        if (!store.session.message[event.data.sessionID]) return
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "model-switched",
          model: event.data.model,
          previous,
          time: { created: event.created },
        })
        refresh(() =>
          api()
            .session.message.get({ sessionID: event.data.sessionID, messageID: SessionMessage.ID.fromEvent(event.id) })
            .then((item) => {
              message.update(event.data.sessionID, (draft, index) => {
                const position = index.get(item.id)
                if (position === undefined) return message.append(draft, index, item)
                draft[position] = item
              })
            }),
        )
        return
      }
      case "session.renamed": {
        // Preserve the live title when it races the session's initial read.
        refresh(() => {
          const family = sync.pending(`session.family:${event.data.sessionID}`)
            ? result.session.sync(event.data.sessionID, { children: true })
            : Promise.resolve()
          return Promise.all([result.session.sync(event.data.sessionID), family]).then(() => {
            if (store.session.info[event.data.sessionID])
              setStore("session", "info", event.data.sessionID, "title", event.data.title)
          })
        })
        return
      }
      case "session.permissions":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "permissions", event.data.permissions)
        return
      case "session.metadata.updated":
        // The event carries the whole record, so keys it drops must go too.
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "metadata", reconcile(event.data.metadata))
        return
      case "session.archived":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "time", "archived", event.created)
        return
      case "session.unarchived":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "time", "archived", undefined)
        return
      case "session.moved": {
        const move = {
          location: event.data.location,
          projectID: event.data.projectID,
          subpath: event.data.subpath,
        }
        sessionReads.forEach((moves) => moves.set(event.data.sessionID, move))
        const current = store.session.info[event.data.sessionID]
        if (current) {
          const previous = {
            location: { ...current.location },
            projectID: current.projectID,
            subpath: current.subpath,
          }
          setStore("session", "info", event.data.sessionID, move)
          message.insert(event.data.sessionID, {
            id: SessionMessage.ID.fromEvent(event.id),
            type: "location-switched",
            ...move,
            previous,
            time: { created: event.created },
          })
        }
        return
      }
      case "worktree.resolved": {
        for (const [sessionID, info] of Object.entries(store.session.info)) {
          const explicit = event.data.adopted?.includes(info.projectID)
          const directory = explicit ? store.project.info[info.projectID]?.canonical : info.location.directory
          if (!directory) {
            result.session.invalidate(sessionID)
            refresh(() => result.session.sync(sessionID))
            continue
          }
          const adopted = Worktree.adopt(
            {
              projectID: info.projectID,
              directory,
            },
            event.data,
          )
          if (!adopted) continue
          setStore("session", "info", sessionID, "projectID", adopted.projectID)
          setStore("session", "info", sessionID, "subpath", adopted.subpath)
        }
        return
      }
      case "session.inbox.delivered": {
        const admitted = result.session.input.has(event.data.sessionID, event.data.inboxID)
        removePending(event.data.sessionID, event.data.inboxID)
        message.update(event.data.sessionID, (draft, index) => {
          const position = index.get(event.data.inboxID)
          if (position === undefined) return
          const existing = draft[position]
          if (!existing || !admitted) return
          messageReads.get(event.data.sessionID)?.rows.set(existing.id, "added")
          existing.time.created = event.created
          draft.splice(position, 1)
          draft.push(existing)
          message.reindex(draft, index, position)
        })
        compacting.get(event.data.sessionID)?.observed.add(event.data.inboxID)
        return
      }
      case "session.inbox.delivery.changed":
        updatePending(event.data.sessionID, event.data.inboxID, event.data.delivery)
        return
      case "session.inbox.cancelled": {
        retractLocal(event.data.sessionID, event.data.inboxID)
        compacting.get(event.data.sessionID)?.observed.add(event.data.inboxID)
        return
      }
      case "session.inbox.enqueued": {
        outbox.delete(event.data.inboxID)
        const item = {
          id: event.data.inboxID,
          sessionID: event.data.sessionID,
          time: { created: event.created },
          ...event.data.item,
        }
        pendingUpdates.get(item.sessionID)?.set(item.id, item)
        admitLocal(item)
        if (event.data.item.type === "compaction") {
          const active = compacting.get(event.data.sessionID)
          active?.observed.add(event.data.inboxID)
          if (active && active.id !== event.data.inboxID && outbox.delete(active.id))
            removePending(event.data.sessionID, active.id)
        }
        return
      }
      case "session.instructions.updated":
        // Mirror the projector: the initial baseline and empty-rendering deltas carry no text
        // and produce no transcript message.
        const updateText = event.data.text
        if (updateText === undefined) return
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "system",
          text: updateText,
          description: `Instructions updated: ${Object.keys(event.data.delta).join(", ")}`,
          metadata: event.metadata,
          time: { created: event.created },
        })
        return
      case "session.synthetic":
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "synthetic",
          text: event.data.text,
          description: event.data.description,
          metadata: event.data.metadata,
          time: { created: event.created },
        })
        return
      case "session.shell.started":
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "shell",
          shellID: event.data.shell.id,
          command: event.data.shell.command,
          status: event.data.shell.status,
          exit: event.data.shell.exit,
          metadata:
            event.data.shell.metadata.background === true ? { ...event.metadata, background: true } : event.metadata,
          time: { created: event.created },
        })
        return
      case "session.shell.ended":
        if (!store.session.message[event.data.sessionID]) return
        message.update(event.data.sessionID, (draft) => {
          const match = message.shell(draft, event.data.shell.id)
          if (!match) return
          match.status = event.data.shell.status
          match.exit = event.data.shell.exit
          match.output = event.data.output
          match.time.completed = event.created
        })
        return
      case "session.step.started":
        message.update(event.data.sessionID, (draft, index) => {
          const position = index.get(event.data.assistantMessageID)
          const existing = position === undefined ? undefined : draft[position]
          if (
            existing?.type === "assistant" &&
            (existing.time.completed !== undefined || event.data.started <= existing.time.created)
          )
            return
          message.changed(event.data.sessionID, event.data.assistantMessageID)
          if (existing?.type === "assistant") {
            existing.agent = event.data.agent
            existing.model = event.data.model
            existing.credentialID = event.data.credentialID
            existing.retry = undefined
            existing.error = undefined
            existing.finish = undefined
            existing.rawFinish = undefined
            existing.native = undefined
            existing.time.created = event.data.started
            existing.time.firstToken = undefined
            existing.time.streamed = undefined
            existing.time.completed = undefined
            if (event.data.snapshot) existing.snapshot = { ...existing.snapshot, start: event.data.snapshot }
            return
          }
          const currentAssistant = message.activeAssistant(draft)
          if (currentAssistant) {
            message.changed(event.data.sessionID, currentAssistant.id)
            currentAssistant.time.completed = event.created
          }
          // A failed stream can project retry state onto an assistant that already completed.
          message.clearRetry(event.data.sessionID, draft)
          message.append(draft, index, {
            id: event.data.assistantMessageID,
            type: "assistant",
            agent: event.data.agent,
            model: event.data.model,
            credentialID: event.data.credentialID,
            metadata: event.metadata,
            content: [],
            snapshot: event.data.snapshot ? { start: event.data.snapshot } : undefined,
            time: { created: event.data.started },
          })
        })
        return
      case "session.step.streamed":
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          assistant.time.streamed = event.created
        })
        return
      case "session.step.first-token":
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          assistant.time.firstToken = event.created
        })
        return
      case "session.step.ended": {
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          assistant.time.completed = event.created
          assistant.finish = event.data.finish
          assistant.rawFinish = event.data.rawFinish
          assistant.native = event.data.native
          assistant.cost = event.data.cost
          assistant.tokens = event.data.tokens
          if (event.data.snapshot) assistant.snapshot = { ...assistant.snapshot, end: event.data.snapshot }
        })
        return
      }
      case "session.step.failed":
        // A budget refusal means the cached usage limits are out of date, which is what the refusal sends people to.
        if (
          event.location &&
          (event.data.error.type === "provider.budget-limit" || event.data.error.type === "provider.model-budget-limit")
        )
          refreshUsageLimits(event.location)
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          assistant.time.completed = event.created
          assistant.finish = event.data.finish ?? "error"
          assistant.rawFinish = event.data.rawFinish
          assistant.native = event.data.native
          assistant.error = event.data.error
          assistant.retry = undefined
          if (event.data.cost !== undefined && event.data.tokens !== undefined) {
            assistant.cost = event.data.cost
            assistant.tokens = event.data.tokens
          }
        })
        return
      case "session.text.started":
      case "session.reasoning.started":
      case "session.text.delta":
      case "session.reasoning.delta":
      case "session.text.ended":
      case "session.reasoning.ended":
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          const kind = event.type.startsWith("session.text.") ? "text" : "reasoning"
          const parts =
            kind === "text"
              ? assistant.content.filter((part) => part.type === "text")
              : assistant.content.filter((part) => part.type === "reasoning")
          const key = streamKey(kind, event.data)
          const changes = messageReads.get(event.data.sessionID)?.parts
          if (event.type === "session.text.started" || event.type === "session.reasoning.started") {
            if (event.data.ordinal < parts.length) return
            if (event.data.ordinal > parts.length) return message.missed(event.data.sessionID)
            streaming.set(key, "live")
            changes?.set(key, "updated")
            assistant.content.push(
              event.type === "session.text.started"
                ? { type: "text", text: "" }
                : { type: "reasoning", text: "", native: event.data.native, time: { created: event.created } },
            )
            return
          }
          const part = parts[event.data.ordinal]
          if (part?.type === "reasoning" && part.time?.completed !== undefined) return
          if (event.type === "session.text.delta" || event.type === "session.reasoning.delta") {
            if (!part || assistant.time.completed !== undefined || event.data.ordinal !== parts.length - 1) return
            if (streaming.get(key) !== "live" && part.text === "") return
            part.text += event.data.delta
            changes?.set(key, "updated")
            return
          }
          const reloaded = streaming.get(key) === "reloaded"
          streaming.delete(key)
          if (!part) {
            // A reload can replace a stream we saw start with just its empty placeholder.
            const last = parts.at(-1)
            if (reloaded && !messageReads.has(event.data.sessionID) && last?.type === "text" && last.text === "")
              last.text = event.data.text
            return message.missed(event.data.sessionID)
          }
          part.text = event.data.text
          changes?.set(key, "ended")
          if (part.type === "text") return
          part.time = { created: part.time?.created ?? event.created, completed: event.created }
          if (event.data.native !== undefined) part.native = event.data.native
        })
        return
      case "session.tool.input.started":
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          if (assistant.content.some((part) => part.type === "tool" && part.id === event.data.id)) return
          messageReads.get(event.data.sessionID)?.parts.set(`${assistant.id}:tool:${event.data.id}`, "updated")
          assistant.content.push({
            type: "tool",
            id: event.data.id,
            name: event.data.name,
            time: { created: event.created },
            state: { status: "streaming", input: "" },
          })
        })
        return
      case "session.tool.input.delta":
        message.editTool(event, (tool) => {
          if (tool.state.status !== "streaming") return
          tool.state.input += event.data.delta
          return "updated"
        })
        return
      case "session.tool.input.ended":
        message.editTool(event, (tool) => {
          if (tool.state.status !== "streaming") return
          tool.state.input = event.data.text
          return "ended"
        })
        return
      case "session.tool.called":
        message.editTool(event, (tool) => {
          if (tool.state.status !== "streaming") return
          tool.time.ran = event.created
          tool.executed = event.data.executed
          tool.native = event.data.native
          tool.state = { status: "running", input: event.data.input, metadata: {} }
          return "updated"
        })
        return
      case "session.tool.progress":
        message.editTool(event, (tool) => {
          if (tool.state.status !== "running") return
          tool.state.metadata = event.data.metadata
          return "progress"
        })
        return
      case "session.tool.success":
        message.editTool(event, (tool) => {
          if (tool.state.status === "streaming") return message.missed(event.data.sessionID)
          if (tool.state.status !== "running") return
          tool.state = {
            status: "completed",
            input: tool.state.input,
            metadata: event.data.metadata,
            content: omitFiles() ? omitFileData(event.data.content) : [...event.data.content],
          }
          tool.executed = event.data.executed || tool.executed === true
          if (event.data.native) tool.native = { ...tool.native, ...event.data.native }
          tool.time.completed = event.created
          return "ended"
        })
        return
      case "session.tool.failed":
        message.editTool(event, (tool) => {
          if (tool.state.status !== "streaming" && tool.state.status !== "running") return
          tool.state = {
            status: "error",
            error: event.data.error,
            input: typeof tool.state.input === "string" ? {} : tool.state.input,
            metadata: event.data.metadata,
            content: omitFiles() && event.data.content ? omitFileData(event.data.content) : event.data.content,
          }
          tool.executed = event.data.executed || tool.executed === true
          if (event.data.native) tool.native = { ...tool.native, ...event.data.native }
          tool.time.completed = event.created
          return "ended"
        })
        return
      case "session.retry.scheduled":
        message.editAssistant(event.data.sessionID, event.data.assistantMessageID, (assistant) => {
          assistant.retry = { attempt: event.data.attempt, at: event.data.at, error: event.data.error }
        })
        return
      case "session.execution.started":
        setSessionActive(event.data.sessionID, "running")
        // Revalidate so `time.busy` follows the projected execution start.
        if (!store.session.info[event.data.sessionID] && !sync.has(`session:${event.data.sessionID}`)) return
        result.session.invalidate(event.data.sessionID)
        refresh(() => result.session.sync(event.data.sessionID))
        return
      case "session.compaction.started": {
        if (event.data.inputID) removePending(event.data.sessionID, event.data.inputID)
        const id = event.data.inputID ?? SessionMessage.ID.fromEvent(event.id)
        message.insert(event.data.sessionID, {
          id,
          type: "compaction",
          status: "running",
          reason: event.data.reason,
          summary: "",
          time: { created: event.created },
        })
        if (event.data.inputID) compacting.get(event.data.sessionID)?.observed.add(event.data.inputID)
        return
      }
      case "session.execution.succeeded":
      case "session.execution.failed":
      case "session.execution.interrupted":
        setSessionActive(event.data.sessionID, "idle")
        message.update(event.data.sessionID, (draft) => message.clearRetry(event.data.sessionID, draft))
        if (event.type === "session.execution.interrupted" && event.data.reason === "shutdown") return
        // Mirror the projected idle marker so turn boundaries match before the next message read.
        message.insert(event.data.sessionID, {
          id: SessionMessage.ID.fromEvent(event.id),
          type: "idle",
          outcome:
            event.type === "session.execution.succeeded"
              ? "succeeded"
              : event.type === "session.execution.failed"
                ? "failed"
                : "interrupted",
          ...(event.type === "session.execution.failed" ? { error: event.data.error } : {}),
          time: { created: event.created },
        })
        if (
          store.session.message[event.data.sessionID]?.some(
            (item) =>
              item.type === "assistant" &&
              item.content.some(
                (part) =>
                  part.type === "tool" && (part.state.status === "streaming" || part.state.status === "running"),
              ),
          )
        ) {
          sync.invalidate(`session.message:${event.data.sessionID}`)
          refresh(() => result.session.message.sync(event.data.sessionID))
        }
        // An event can overtake the first read; queue a revalidation when that read is still active.
        if (!store.session.info[event.data.sessionID] && !sync.has(`session:${event.data.sessionID}`)) return
        result.session.invalidate(event.data.sessionID)
        refresh(() => result.session.sync(event.data.sessionID))
        return
      case "session.viewed":
        if (!store.session.info[event.data.sessionID] && !sync.has(`session:${event.data.sessionID}`)) return
        result.session.invalidate(event.data.sessionID)
        refresh(() => result.session.sync(event.data.sessionID))
        return
      case "session.revert.staged":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "revert", event.data.revert)
        return
      case "session.revert.cleared":
        if (store.session.info[event.data.sessionID])
          setStore("session", "info", event.data.sessionID, "revert", undefined)
        return
      case "session.revert.committed":
        if (store.session.info[event.data.sessionID]) {
          setStore("session", "info", event.data.sessionID, "revert", undefined)
        }
        // The projector also deletes inbox items enqueued at or after the boundary without a cancel event. Prompt IDs
        // minted by `ascending()` sort in admission order, so this hides those at once; other IDs (automation prompts
        // are `msg_aut_*`) do not, in either direction, so read the inbox again to settle what is left.
        const pending = store.session.pending[event.data.sessionID] ?? []
        if (pending.length) {
          setStore(
            "session",
            "pending",
            event.data.sessionID,
            pending.filter((item) => item.id < event.data.to),
          )
          sync.invalidate(`session.pending:${event.data.sessionID}`)
          refresh(() => result.session.pending.sync(event.data.sessionID))
        }
        // IDs don't follow the transcript: a queued or steered prompt keeps the ID it was admitted with and moves to the
        // end on delivery, and automation prompts are `msg_aut_*`. So cut at the boundary's place.
        if (messageIndex.get(event.data.sessionID)?.has(event.data.to)) {
          message.update(event.data.sessionID, (draft, index) => {
            const position = index.get(event.data.to)
            if (position === undefined) return
            for (const item of draft.splice(position)) index.delete(item.id)
          })
          return
        }
        // The boundary is older than the loaded history, so all of it was reverted: keep only inputs and read again.
        if (!store.session.message[event.data.sessionID]?.length) return
        anchored.delete(event.data.sessionID)
        message.update(event.data.sessionID, (draft, index) => {
          const inputs = new Set(result.session.input.list(event.data.sessionID))
          const remaining = draft.filter((item) => outbox.has(item.id) || inputs.has(item.id))
          draft.splice(0, draft.length, ...remaining)
          index.clear()
          remaining.forEach((item, position) => index.set(item.id, position))
        })
        sync.invalidate(`session.message:${event.data.sessionID}`)
        refresh(() => result.session.message.sync(event.data.sessionID))
        return
      case "session.compaction.delta":
        if (!store.session.message[event.data.sessionID]) return
        message.update(event.data.sessionID, (draft) => {
          const current = message.compaction(draft)
          if (current?.status === "running") current.summary += event.data.text
        })
        return
      case "session.compaction.ended":
        message.update(event.data.sessionID, (draft, index) => {
          const position = draft.findLastIndex((item) => item.type === "compaction" && item.status === "running")
          const current = draft[position]
          const id = current?.id ?? SessionMessage.ID.fromEvent(event.id)
          message.changed(event.data.sessionID, id)
          if (current?.type === "compaction") {
            Object.assign(current, {
              status: "completed",
              reason: event.data.reason,
              model: event.data.model,
              credentialID: event.data.credentialID,
              native: event.data.native,
              summary: event.data.text,
              cost: event.data.cost,
              tokens: event.data.tokens,
            })
            return
          }
          const read = messageReads.get(event.data.sessionID)
          if (read) read.fallback ??= id
          message.append(draft, index, {
            id,
            type: "compaction",
            status: "completed",
            reason: event.data.reason,
            model: event.data.model,
            credentialID: event.data.credentialID,
            native: event.data.native,
            summary: event.data.text,
            cost: event.data.cost,
            tokens: event.data.tokens,
            time: { created: event.created },
          })
        })
        return
      case "session.compaction.failed":
        if (event.data.inputID) removePending(event.data.sessionID, event.data.inputID)
        message.update(event.data.sessionID, (draft, index) => {
          const position = draft.findLastIndex((item) => item.type === "compaction" && item.status === "running")
          const current = draft[position]
          const failed: Extract<SessionMessageInfo, { type: "compaction"; status: "failed" }> = {
            id: current?.id ?? event.data.inputID ?? SessionMessage.ID.fromEvent(event.id),
            type: "compaction",
            status: "failed",
            reason: event.data.reason,
            error: event.data.error,
            metadata: current?.type === "compaction" ? current.metadata : event.metadata,
            cost: event.data.cost,
            tokens: event.data.tokens,
            time: current?.type === "compaction" ? current.time : { created: event.created },
          }
          message.changed(event.data.sessionID, failed.id)
          if (current?.type === "compaction") {
            draft[position] = failed
            return
          }
          const read = messageReads.get(event.data.sessionID)
          if (read && !event.data.inputID) read.fallback ??= failed.id
          message.append(draft, index, failed)
        })
        if (event.data.inputID) compacting.get(event.data.sessionID)?.observed.add(event.data.inputID)
        return
      case "permission.asked":
        if (store.session.permission[event.data.sessionID]?.some((request) => request.id === event.data.id)) return
        setStore("session", "permission", event.data.sessionID, [
          ...(store.session.permission[event.data.sessionID] ?? []),
          event.data,
        ])
        return
      case "permission.replied":
        removePermission(event.data.sessionID, event.data.requestID)
        return
      case "form.replied":
      case "form.cancelled":
        removeForm(event.data.sessionID, event.data.id, event.location)
        return
    }

    if (event.type === "credential.updated" || event.type === "credential.switched") {
      Object.keys(store.location).forEach((key) => {
        const ref = JSON.parse(key) as [string, string | null]
        const location = { directory: ref[0], workspaceID: ref[1] ?? undefined }
        refreshUsageLimits(location)
        if (event.type === "credential.updated") {
          refreshLocation("integration", result.location.integration, location)
          return
        }
        if (store.location[key]?.integration)
          setStore("location", key, (data) => ({
            integration: data?.integration?.map((integration) => {
              if (integration.id !== event.data.integrationID) return integration
              const active = integration.connections.find(
                (connection) => connection.type === "credential" && connection.id === event.data.credentialID,
              )
              if (!active) return integration
              return {
                ...integration,
                connections: [active, ...integration.connections.filter((connection) => connection !== active)],
              }
            }),
          }))
        const active =
          hasLocation("integration", location) || hasLocation("model", location) || hasLocation("provider", location)
        result.location.model.invalidate(location)
        result.location.provider.invalidate(location)
        if (active)
          refresh(() => Promise.all([result.location.model.sync(location), result.location.provider.sync(location)]))
      })
      return
    }

    if (!event.location) {
      // A catalog change published outside a Location's context (a plugin's deferred registration) carries no
      // location, and the catalog publishes no further event once it settles. It may belong to any Location here.
      const type = event.type
      if (type === "plugin.updated")
        Object.keys(store.location).forEach((key) => {
          const ref = JSON.parse(key) as [string, string | null]
          refreshPlugins({ directory: ref[0], workspaceID: ref[1] ?? undefined })
        })
      if (isCatalogEvent(type))
        Object.keys(store.location).forEach((key) => {
          const ref = JSON.parse(key) as [string, string | null]
          refreshCatalog(type, { directory: ref[0], workspaceID: ref[1] ?? undefined })
        })
      return
    }
    const location = event.location
    switch (event.type) {
      case "provider.updated":
      case "model.updated":
      case "agent.updated":
      case "command.updated":
      case "skill.updated":
        refreshCatalog(event.type, location)
        break
      case "plugin.updated":
        refreshPlugins(location)
        break
      case "vcs.branch.updated":
        // The event names only the current branch. Reload the rest: the default branch and provider can change with
        // it, and a read served before the location's VCS provider loaded has neither.
        refreshLocation("vcs", result.location.vcs, location)
        break
      case "form.created":
        formUpdates.get(event.data.form.sessionID)?.set(event.data.form.id, event.data.form)
        if (store.session.form[event.data.form.sessionID]?.some((form) => form.id === event.data.form.id)) break
        setStore("session", "form", event.data.form.sessionID, [
          ...(store.session.form[event.data.form.sessionID] ?? []),
          event.data.form.sessionID === "global" ? { ...event.data.form, location } : event.data.form,
        ])
        break
      case "shell.created":
        setStore("location", locationKey(location), (data) => ({
          shell: {
            ...data?.shell,
            [event.data.info.id]: { ...event.data.info, location },
          },
        }))
        break
      case "shell.exited":
      case "shell.deleted":
        if (!store.location[locationKey(location)]?.shell?.[event.data.id]) break
        setStore("location", locationKey(location), (data) => ({
          shell: Object.fromEntries(Object.entries(data?.shell ?? {}).filter(([id]) => id !== event.data.id)),
        }))
        break
      case "reference.updated":
        refreshLocation("reference", result.location.reference, location)
        break
      case "integration.updated": {
        refreshUsageLimits(location)
        const active =
          hasLocation("integration", location) || hasLocation("model", location) || hasLocation("provider", location)
        result.location.integration.invalidate(location)
        result.location.model.invalidate(location)
        result.location.provider.invalidate(location)
        if (active)
          refresh(() =>
            Promise.all([
              result.location.integration.sync(location),
              result.location.model.sync(location),
              result.location.provider.sync(location),
            ]),
          )
        break
      }
      case "config.updated":
        refreshLocation("config", result.location.config, location)
        // Only a running location reports config.updated, so refetching its flags boots nothing.
        dormantFlags.delete(locationKey(location))
        refreshLocation("flags", flags, location)
        if (hasLocation("websearch", location)) refresh(() => result.location.websearch.refresh(location))
        break
      case "websearch.updated":
        if (hasLocation("websearch", location)) refresh(() => result.location.websearch.refresh(location))
        break
      // Authenticating an MCP integration reconnects its server, which emits mcp.status.changed,
      // so the mcp list syncs here rather than off integration.updated. The server emits one event
      // per MCP server as each settles, so a location booting nine servers emitted nine refetches.
      case "mcp.status.changed": {
        const active = hasLocation("mcpServer", location)
        result.location.mcp.server.invalidate(location)
        if (active) settle(`mcp.status:${locationKey(location)}`, () => result.location.mcp.server.sync(location))
        break
      }
      case "mcp.resources.changed":
        refreshLocation("mcpResource", result.location.mcp.resource, location)
        break
      // Fetching here would boot the location again, so a location that was evicted for being idle never stays
      // down. Its flags keep their last value until the next sync of the location.
      case "location.shutdown":
        dormantFlags.add(locationKey(location))
        flags.invalidate(location)
        bumpCatalog(location)
        result.location.plugin.invalidate(location)
        result.location.model.invalidate(location)
        result.location.provider.invalidate(location)
        result.location.agent.invalidate(location)
        result.location.config.invalidate(location)
        break
    }
  }

  function hasLocation<Field extends keyof LocationData>(field: Field, ref?: LocationRef) {
    const id = locationKey(ref ?? defaultLocation())
    return store.location[id]?.[field] !== undefined || sync.has(`location.${field}:${id}`)
  }

  function refreshCatalog(type: CatalogEvent, location: LocationRef) {
    if (type === "provider.updated") return refreshLocation("provider", result.location.provider, location)
    if (type === "model.updated") return refreshLocation("model", result.location.model, location)
    if (type === "agent.updated") return refreshLocation("agent", result.location.agent, location)
    if (type === "command.updated") return refreshLocation("command", result.location.command, location)
    refreshLocation("skill", result.location.skill, location)
  }

  const catalogGeneration = new Map<string, number>()
  function catalogKeys(ref?: LocationRef) {
    const location = ref ?? defaultLocation()
    const id = locationKey(location)
    const canonical = locationKey(canonicalRef(location))
    return canonical === id ? [id] : [id, canonical]
  }
  function currentCatalogGeneration(ref?: LocationRef) {
    const location = ref ?? defaultLocation()
    return catalogGeneration.get(locationKey(location)) ?? 0
  }
  function bumpCatalog(ref?: LocationRef, options?: { clear?: boolean }) {
    const clear = options?.clear ?? true
    for (const key of catalogKeys(ref)) {
      catalogGeneration.set(key, (catalogGeneration.get(key) ?? 0) + 1)
      if (clear && store.location[key]?.catalogReady) setStore("location", key, { catalogReady: false })
    }
  }
  function settleCatalog(ref?: LocationRef, expectedGeneration?: number) {
    const location = ref ?? defaultLocation()
    const id = locationKey(location)
    if (expectedGeneration !== undefined && currentCatalogGeneration(location) !== expectedGeneration) return false
    const entry = store.location[id]
    const ready =
      entry?.model !== undefined &&
      entry.agent !== undefined &&
      entry.config !== undefined &&
      entry.plugin !== undefined &&
      entry.plugin.length > 0
    if (!ready) return false
    for (const key of catalogKeys(location)) {
      setStore("location", key, { catalogReady: true })
    }
    return true
  }

  function refreshPlugins(location: LocationRef) {
    if (!hasLocation("plugin", location)) return
    const unsettled = store.location[locationKey(location)]?.catalogReady !== true
    const loadModel = unsettled || hasLocation("model", location)
    const loadProvider = hasLocation("provider", location)
    const loadAgent = unsettled || hasLocation("agent", location)
    const loadConfig = unsettled || hasLocation("config", location)
    bumpCatalog(location, { clear: false })
    const gen = currentCatalogGeneration(location)
    result.location.plugin.invalidate(location)
    refresh(async () => {
      // Read the updated plugin inventory first; once plugins are active, refresh the catalog
      // lists against that post-activation state before marking the location catalog ready.
      await result.location.plugin.sync(location)
      const plugins = result.location.plugin.list(location)
      if (!plugins || plugins.length === 0) return
      const catalog: Promise<void>[] = []
      if (loadModel) {
        result.location.model.invalidate(location)
        catalog.push(result.location.model.sync(location))
      }
      if (loadProvider) {
        result.location.provider.invalidate(location)
        catalog.push(result.location.provider.sync(location))
      }
      if (loadAgent) {
        result.location.agent.invalidate(location)
        catalog.push(result.location.agent.sync(location))
      }
      if (loadConfig) {
        result.location.config.invalidate(location)
        catalog.push(result.location.config.sync(location))
      }
      if (catalog.length) await Promise.all(catalog)
      settleCatalog(location, gen)
    })
  }

  function refreshLocation<Field extends keyof LocationData>(
    field: Field,
    resource: { invalidate: (ref?: LocationRef) => void; sync: (ref?: LocationRef) => Promise<void> },
    location: LocationRef,
  ) {
    const active = hasLocation(field, location)
    resource.invalidate(location)
    if (active) refresh(() => resource.sync(location))
  }

  // A cached per-location catalog. `sync` loads once per invalidation, keyed by the
  // effective location, and publishes under the server's canonical location; `alias`
  // also publishes under the requested key when the two differ.
  // Reloads usage limits only where something has read them, since each load asks OpenCode Console.
  function refreshUsageLimits(location: LocationRef) {
    const loaded =
      store.location[locationKey(location)]?.usageLimits !== undefined ||
      sync.has(`location.usageLimits:${locationKey(location)}`)
    usageLimits.invalidate(location)
    if (loaded) refresh(() => usageLimits.sync(location))
  }

  function locationResource<Field extends keyof LocationData>(
    field: Field,
    load: (location: ReturnType<typeof locationQuery>) => Promise<{ location: LocationRef; data: LocationData[Field] }>,
    options?: { alias?: boolean },
  ) {
    const publish = (key: string, value: LocationData[Field]) => setStore("location", key, { [field]: value })
    return {
      list: (ref?: LocationRef) => store.location[locationKey(ref ?? defaultLocation())]?.[field],
      sync: (ref?: LocationRef) => {
        const location = ref ?? defaultLocation()
        const id = locationKey(location)
        return sync.run(`location.${field}:${id}`, async () => {
          const response = await load(locationQuery(location))
          const key = locationKey(response.location)
          publish(key, response.data)
          if (options?.alias && key !== id) publish(id, response.data)
        })
      },
      invalidate: (ref?: LocationRef) => sync.invalidate(`location.${field}:${locationKey(ref ?? defaultLocation())}`),
    }
  }

  const vcs = locationResource("vcs", (location) => api().vcs.get({ location }))
  const usageLimits = locationResource("usageLimits", (location) => api().experimental.usage.limits({ location }))
  // Locations whose flags were invalidated by location.shutdown; reconnects skip them until something syncs them again.
  const dormantFlags = new Set<string>()
  const [canonicalDirectory, setCanonicalDirectory] = createStore<Record<string, string>>({})
  const canonicalRef = (location: LocationRef) => {
    const directory = canonicalDirectory[location.directory]
    return directory ? { directory, workspaceID: location.workspaceID } : location
  }
  // A server older than the flag endpoint answers it with a 404 and no JSON body: every flag is off there.
  const flagResource = locationResource("flags", (location) =>
    api()
      .experimental.flag.get({ location })
      .catch((error) => {
        if (!missingEndpoint(error)) throw error
        return { location: { directory: location.directory }, data: {} }
      }),
  )
  const flags = {
    list: (ref?: LocationRef) => {
      const location = ref ?? defaultLocation()
      return flagResource.list(location) ?? flagResource.list(canonicalRef(location))
    },
    sync: (ref?: LocationRef) => {
      const location = canonicalRef(ref ?? defaultLocation())
      dormantFlags.delete(locationKey(location))
      return flagResource.sync(location)
    },
    invalidate: (ref?: LocationRef) => flagResource.invalidate(canonicalRef(ref ?? defaultLocation())),
  }
  const shells = locationResource("shell", async (location) => {
    const response = await api().shell.list({ location })
    const ref = { directory: response.location.directory }
    return {
      location: response.location,
      data: Object.fromEntries(response.data.map((info) => [info.id, { ...info, location: ref }])),
    }
  })

  // Whether a session is the ancestor or one of its descendants, by the parents in loaded session info.
  function withinTree(sessionID: string, ancestorID: string) {
    const seen = new Set<string>()
    let current: string | undefined = sessionID
    while (current && !seen.has(current)) {
      if (current === ancestorID) return true
      seen.add(current)
      current = store.session.info[current]?.parentID
    }
    return false
  }

  // A subagent job's session is the parent of the child it runs, so either can place it in a tree.
  function jobWithin(job: JobInfo, ancestorID: string) {
    return (
      withinTree(job.sessionID, ancestorID) || (job.kind === "subagent" && withinTree(job.childSessionID, ancestorID))
    )
  }

  function removeJobTree(rootID: string) {
    jobUpdates.delete(rootID)
    sync.invalidate(`job:${rootID}`)
    const members = store.jobTree[rootID]
    if (!members) return
    setStore(
      produce((draft) => {
        Object.keys(members).forEach((id) => delete draft.job[id])
        delete draft.jobTree[rootID]
      }),
    )
  }

  const result = {
    on: config.event.on,
    listen: config.event.listen,
    session: {
      list() {
        return sessions()
      },
      get(sessionID: string) {
        return store.session.info[sessionID]
      },
      missing(sessionID: string) {
        return Boolean(store.session.missing[sessionID])
      },
      forget(sessionID: string) {
        markDeleted(sessionID)
      },
      creating(sessionID: string) {
        return creating.has(sessionID)
      },
      remember(info: SessionInfo) {
        batch(() => {
          clearDeleted(info.id)
          setStore("session", "info", info.id, reconcile(info))
          sync.complete(`session:${info.id}`)
          registerSession(info.id)
        })
      },
      setStatus(sessionID: string, status: DataSessionStatus) {
        setSessionActive(sessionID, status)
      },
      root(sessionID: string) {
        return resolveRoot(sessionID)
      },
      family(sessionID: string) {
        return store.session.family[resolveRoot(sessionID)] ?? []
      },
      /** Clear heavy cached data for the root and all known descendants. */
      evict(sessionID: string) {
        const root = resolveRoot(sessionID)
        batch(() => {
          for (const id of new Set([root, sessionID, ...(store.session.family[root] ?? [])])) evictSession(id)
        })
      },
      cost(sessionID: string) {
        const session = store.session.info[sessionID]
        if (!session) return 0
        if (session.parentID) return session.cost
        return (store.session.family[sessionID] ?? [sessionID]).reduce(
          (total, id) => total + (store.session.info[id]?.cost ?? 0),
          0,
        )
      },
      status(sessionID: string) {
        return store.session.active[sessionID] ?? "idle"
      },
      active() {
        return Object.entries(store.session.active).flatMap(([sessionID, status]) =>
          status === "running" ? [sessionID] : [],
        )
      },
      // Inputs are the pending user and synthetic items; compactions are control items.
      input: {
        list(sessionID: string) {
          return (store.session.pending[sessionID] ?? []).flatMap((item) =>
            item.type === "compaction" ? [] : [item.id],
          )
        },
        has(sessionID: string, inboxID: string) {
          return (
            store.session.pending[sessionID]?.some((item) => item.id === inboxID && item.type !== "compaction") ?? false
          )
        },
      },
      pending: {
        list(sessionID: string) {
          return store.session.pending[sessionID] ?? []
        },
        // An execution's idle boundary promotes every pending steer at once, so a steer only waits behind work
        // once the current execution has delivered input.
        status(sessionID: string, inboxID: string): DataPendingStatus | undefined {
          const pending = store.session.pending[sessionID] ?? []
          const item = pending.find((entry) => entry.id === inboxID && entry.type === "user")
          if (!item) return undefined
          if (item.delivery === "queue") return "queued"
          const messages = store.session.message[sessionID] ?? []
          const boundary = messages.findLastIndex((entry) => entry.type === "idle")
          if ((store.session.active[sessionID] ?? "idle") === "idle")
            return boundary >= 0 && item.time.created <= messages[boundary].time.created ? "stranded" : "starting"
          return messages
            .slice(boundary + 1)
            .some((entry) => entry.type === "user" && !pending.some((other) => other.id === entry.id))
            ? "steering"
            : "starting"
        },
        sync(sessionID: string) {
          return sync.run(`session.pending:${sessionID}`, async () => {
            const started = deletionEpoch
            const updates = new Map<string, SessionInboxInfo | SessionInbox.Delivery | undefined>()
            pendingUpdates.set(sessionID, updates)
            try {
              const snapshot = await api().session.inbox.list({ sessionID }).catch(evictMissing)
              if ((deletedAt.get(sessionID) ?? 0) > started) return
              // Events can overtake this HTTP response on a remote connection.
              // Reconcile them before an older snapshot can resurrect delivered input.
              const current = new Map(snapshot.map((item) => [item.id, item]))
              updates.forEach((item, id) => {
                if (item === undefined) current.delete(id)
                else if (typeof item === "string") {
                  const existing = current.get(id)
                  if (existing) current.set(id, { ...existing, delivery: item })
                } else current.set(id, item)
              })
              const pending = [...current.values()]
              // A positive read acknowledges admission even when its SSE echo is delayed.
              pending.forEach((item) => outbox.delete(item.id))
              // Compactions also coalesce by Session, not just by the proposed ID.
              if (pending.some((item) => item.type === "compaction"))
                store.session.pending[sessionID]
                  ?.filter((item) => item.type === "compaction")
                  .forEach((item) => outbox.delete(item.id))
              // Keep optimistic rows still awaiting their echo: this fetch may
              // have raced ahead of an in-flight admission the server does not
              // know about yet.
              const inflight = (store.session.pending[sessionID] ?? []).filter((item) => outbox.has(item.id))
              const merged = inflight.length === 0 ? pending : [...pending, ...inflight]
              const listed = new Set(merged.map((item) => item.id))
              const dropped = result.session.input.list(sessionID).filter((id) => !listed.has(id))
              if (dropped.length > 0) stranded.set(sessionID, new Set([...(stranded.get(sessionID) ?? []), ...dropped]))
              batch(() => {
                setStore("session", "pending", sessionID, reconcile(merged))
                merged.forEach(materializeInboxMessage)
              })
            } finally {
              if (pendingUpdates.get(sessionID) === updates) pendingUpdates.delete(sessionID)
            }
          })
        },
        invalidate(sessionID: string) {
          sync.invalidate(`session.pending:${sessionID}`)
        },
      },
      // Optimistic session creation: admit a local record under a
      // client-minted ID so a session view can mount immediately, then create
      // the session on the server. The session.created echo re-syncs the
      // record by ID, so the durable payload replaces the client's guess.
      // Returns the ID synchronously along with the in-flight request:
      // callers gate session-dependent sends on the request (prompt() gates
      // itself on any in-flight create of its session automatically).
      create(input: {
        id?: string
        title?: string
        agent?: string
        model?: ModelRef
        location?: LocationRef
        projectID?: string
      }) {
        const { projectID, ...payload } = input
        const id = payload.id ?? SessionID.create()
        const location = payload.location ?? defaultLocation()
        const fresh = !store.session.info[id]
        clearDeleted(id)
        if (fresh) {
          const now = Date.now()
          sessionOutbox.add(id)
          result.session.remember({
            id,
            projectID: projectID ?? store.location[locationKey(location)]?.info?.project.id ?? "",
            agent: payload.agent,
            model: payload.model,
            cost: 0,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            time: { created: now, updated: now },
            title: payload.title,
            location,
          })
          // A mounted optimistic session must not fetch its empty collections
          // before creation settles. The session.created echo re-syncs info.
          sync.complete(`session.family:${id}`)
          sync.complete(`session.pending:${id}`)
          sync.complete(`session.message:${id}`)
          anchored.add(id)
        }
        // Wrapped so even a synchronous client failure reaches the rollback.
        const request = Promise.resolve()
          .then(() => api().session.create({ ...payload, id, location }))
          .then((info) => {
            sessionOutbox.delete(id)
            result.session.remember(info)
            return info
          })
          .catch((error) => {
            // Roll back only a record this call admitted and neither the echo
            // nor the response has acknowledged: anything else is server state.
            if (fresh && sessionOutbox.delete(id)) removeSession(id)
            throw error
          })
        if (fresh) track(creating, id, request)
        return { id, request }
      },
      compact(input: { sessionID: string; model?: ModelRef }) {
        const active = compacting.get(input.sessionID)
        if (active) return active.request
        // A known pending control ID may be consumed while setup waits. Propose
        // a fresh ID and let the server coalesce, without duplicating its row.
        const id = SessionMessage.ID.create()
        if (!store.session.pending[input.sessionID]?.some((item) => item.type === "compaction")) {
          outbox.add(id)
          admitLocal({
            id,
            sessionID: input.sessionID,
            time: { created: Date.now() },
            type: "compaction",
            delivery: "steer",
            payload: {},
          })
        }
        // Compaction admission can coalesce onto a different ID. Retire the
        // speculative row on an echo, and remember consumed IDs until the POST
        // settles so its older response cannot resurrect a queued row.
        const observed = new Set<string>()
        const request = sendAdmission(input.sessionID, async () => {
          if (input.model) await api().session.switchModel({ sessionID: input.sessionID, model: input.model })
          return api().session.compact({ sessionID: input.sessionID, id })
        })
          .then((item) => {
            batch(() => {
              outbox.delete(id)
              if (item.id !== id) removePending(input.sessionID, id)
              if (!observed.has(item.id) && !messageIndex.get(input.sessionID)?.has(item.id)) admitLocal(item)
            })
            return item
          })
          .catch((error) => {
            if (outbox.delete(id)) removePending(input.sessionID, id)
            throw error
          })
          .finally(() => {
            if (compacting.get(input.sessionID)?.request === request) compacting.delete(input.sessionID)
          })
        compacting.set(input.sessionID, { id, observed, request })
        return request
      },
      // Runs a session request this layer does not model, such as a shell or a
      // server command, in the session's send chain: `prepare` and then `send`
      // start once the prompts, compactions and sequenced requests made before
      // it have left, so the server receives them in the order they were made.
      // The chain keeps the order in which requests leave, not the work they
      // start: such a request can stay open for as long as that work runs, as a
      // shell command's does until its process exits. Its link therefore ends
      // when the request settles or has had `SEQUENCE_HANDOFF_MS` to reach the
      // server, whichever is first.
      sequence<Value>(sessionID: string, send: () => Promise<Value>, prepare?: () => Promise<unknown>) {
        const left = Promise.withResolvers<void>()
        return sendAdmission(
          sessionID,
          async () => {
            await prepare?.()
            const request = send()
            left.resolve()
            return request
          },
          undefined,
          (request) =>
            Promise.race([
              request,
              left.promise.then(() => new Promise((resolve) => setTimeout(resolve, SEQUENCE_HANDOFF_MS))),
            ]),
        )
      },
      // Optimistic prompt admission: render the prompt immediately under a
      // client-minted ID, send it, and let the durable inbox.enqueued echo
      // upsert that same ID with the server's payload. Server admission is
      // idempotent per ID, so retrying with the identical payload cannot
      // double-admit.
      prompt(input: SessionPromptInput & { gate?: Promise<unknown>; prepare?: () => Promise<unknown> }) {
        const { gate, prepare, ...request } = input
        const id = request.id ?? SessionMessage.ID.create()
        // A retry may reuse an ID that is already rendered — and possibly
        // already durable. Admit optimistically only for new IDs so a failed
        // retry cannot roll back acknowledged state.
        const fresh =
          !messageIndex.get(request.sessionID)?.has(id) &&
          !store.session.pending[request.sessionID]?.some((item) => item.id === id)
        if (fresh) {
          const files = optimisticFiles(request.files)
          const payload: Extract<SessionInboxInfo, { type: "user" }>["payload"] = {
            text: request.text,
            agents: request.agents?.map((agent) => ({ ...agent })),
            metadata: request.metadata,
          }
          if (files) payload.files = files
          outbox.add(id)
          admitLocal({
            id,
            sessionID: request.sessionID,
            time: { created: Date.now() },
            type: "user",
            delivery: request.delivery ?? "steer",
            // File-URI attachments and skills stay off the optimistic row: their durable
            // forms are server-loaded (content, mime, resolution), so they
            // fill in when the echo upserts the row. Inline data URLs already carry
            // their mime and base64 payload, so they render immediately.
            payload,
          })
        }
        return sendAdmission(
          request.sessionID,
          async () => {
            await prepare?.()
            return api().session.prompt({ ...request, id })
          },
          gate,
        ).catch((error) => {
          // Roll back only rows this call admitted and the server has not
          // acknowledged: anything else is server state.
          if (fresh && outbox.delete(id)) retractLocal(request.sessionID, id)
          throw error
        })
      },
      sync(sessionID: string, options?: { children?: boolean }) {
        return sync.run(options?.children ? `session.family:${sessionID}` : `session:${sessionID}`, async () => {
          const started = deletionEpoch
          const moves = new Map<string, Move>()
          sessionReads.add(moves)
          try {
            const [info, children] = await Promise.all([
              api().session.get({ sessionID }).catch(evictMissing),
              options?.children ? listChildren({ parentID: sessionID, order: "desc", limit: CHILD_PAGE }) : [],
            ])
            const sessions = [info, ...children].filter((session) => (deletedAt.get(session.id) ?? 0) <= started)
            batch(() => {
              setStore(
                "session",
                "info",
                produce((draft) => {
                  for (const session of sessions) {
                    const move = moves.get(session.id)
                    draft[session.id] = move ? { ...session, ...move } : session
                  }
                }),
              )
              for (const session of sessions) {
                clearDeleted(session.id)
                sync.complete(`session:${session.id}`)
                registerSession(session.id)
              }
            })
          } finally {
            sessionReads.delete(moves)
          }
        })
      },
      invalidate(sessionID: string) {
        sync.invalidate(`session:${sessionID}`)
      },
      message: {
        list(sessionID: string) {
          return store.session.message[sessionID] ?? []
        },
        get(sessionID: string, messageID: string) {
          const messages = store.session.message[sessionID]
          const position = messageIndex.get(sessionID)?.get(messageID)
          return position === undefined ? undefined : messages?.[position]
        },
        /** Re-reads every loaded message whose tool file data was dropped, for a client that starts showing tool files. */
        restoreFiles() {
          const sessions = Object.entries(store.session.message).flatMap(([sessionID, messages]) => {
            const ids = (messages ?? []).filter(hasDroppedFileData).map((item) => item.id)
            return ids.length === 0 ? [] : [{ sessionID, ids }]
          })
          // Each session's messages are re-read one at a time, so many screenshots don't fan out at once.
          return Promise.all(
            sessions.map((session) =>
              session.ids.reduce(
                (previous, messageID) =>
                  previous.then(() => restoreMessageFiles(session.sessionID, messageID).catch(refreshFailed)),
                Promise.resolve(),
              ),
            ),
          )
        },
        sync(sessionID: string) {
          return syncMessages(sessionID, async (live) => {
            // The loaded messages that are where the server has them, oldest first. An input's row sits where it was
            // admitted until its delivery moves it, so it is not history.
            const history = () => {
              if (!anchored.has(sessionID)) return []
              const inputs = new Set(result.session.input.list(sessionID))
              return (store.session.message[sessionID] ?? []).filter(
                (item) =>
                  live.rows.get(item.id) !== "added" &&
                  !outbox.has(item.id) &&
                  !inputs.has(item.id) &&
                  !stranded.get(sessionID)?.has(item.id),
              )
            }
            const newest = await api()
              .message.list({
                sessionID,
                limit: config.initialMessageLimit?.() ?? messagePageLimit,
                order: "desc",
              })
              .catch(evictMissing)
            if (messageReads.get(sessionID) !== live) return
            const pages = [newest]
            const read = () => pages.flatMap((page) => page.data).toReversed()
            // More than one page arrived while its events were missed, so messages lie between the newest page and
            // the loaded history. Older pages close the gap. After a longer absence only the newest messages stay,
            // as on a first read: the transcript never skips messages.
            for (const limit of bridgePageLimits) {
              const next = pages.at(-1)?.cursor.next
              if (!next || !apart(history(), read())) break
              pages.push(await api().message.list({ sessionID, limit, cursor: next }).catch(evictMissing))
              if (messageReads.get(sessionID) !== live) return
            }
            const fetched = read().map(stored)
            // A kept message that was still running may have changed while its events were missed.
            const refreshed = new Map(
              (
                await Promise.all(
                  (before(history(), fetched) ?? []).filter(unsettled).map((item) =>
                    api()
                      .session.message.get({ sessionID, messageID: item.id })
                      .then(stored)
                      .catch((error) => (isMessageNotFoundError(error) ? undefined : evictMissing(error))),
                  ),
                )
              ).flatMap((item) => (item ? [[item.id, item] as const] : [])),
            )
            if (messageReads.get(sessionID) !== live) return
            // A late join can see the settlement before the running compaction is indexed.
            // Keep the start's identity and position, just as an in-place settlement would.
            if (live.fallback) {
              const settled = result.session.message.get(sessionID, live.fallback)
              const row = fetched.findLast((item) => item.type === "compaction")
              if (row?.status === "running" && settled?.type === "compaction" && settled.status !== "running") {
                fetched[fetched.indexOf(row)] = {
                  ...settled,
                  id: row.id,
                  time: row.time,
                  metadata: row.metadata ?? settled.metadata,
                }
                live.rows.delete(settled.id)
              } else if (
                row &&
                settled?.type === "compaction" &&
                row.id !== settled.id &&
                row.reason === settled.reason &&
                ((row.status === "completed" && settled.status === "completed" && row.summary === settled.summary) ||
                  (row.status === "failed" && settled.status === "failed" && row.error.type === settled.error.type))
              ) {
                // A previous compaction can have the same outcome. Let a fresh page resolve the identity.
                live.rows.delete(settled.id)
                message.missed(sessionID)
              }
            }
            // Same protection as the pending sync: a re-fetch racing an
            // admission must not wipe its local transcript row.
            const ids = new Set(fetched.map((item) => item.id))
            const admitted = new Set(
              (store.session.pending[sessionID] ?? []).flatMap((item) =>
                item.type === "user" || item.type === "synthetic" ? [item.id] : [],
              ),
            )
            const local = (store.session.message[sessionID] ?? []).filter(
              (item) =>
                !ids.has(item.id) &&
                (outbox.has(item.id) || admitted.has(item.id) || live.rows.get(item.id) === "added"),
            )
            // The pages the reader loaded stay when the fetched messages start inside them: the messages before
            // that point cannot have been removed, since a revert removes from its boundary to the end.
            const kept = before(history(), fetched)
            const latest = (item: SessionMessageInfo) => {
              if (!live.rows.has(item.id)) return item
              const current = result.session.message.get(sessionID, item.id)
              if (item.type === "assistant" && current?.type === "assistant") {
                // A missed retry start means the live events may belong to a newer attempt.
                // Revalidate once instead of merging content across attempts.
                if (item.time.created > current.time.created) {
                  message.missed(sessionID)
                  // Keep an answer that already settled on screen until the fresh read arrives.
                  return item.time.completed === undefined && current.time.completed !== undefined ? current : item
                }
                if (item.time.created < current.time.created) return current
                return mergeAssistant(item, current, live.parts)
              }
              if (item.type === "compaction" && item.status === "running" && current?.type === "compaction")
                return current
              return item
            }
            const messages = [
              ...(kept ?? []).map((item) => {
                const read = refreshed.get(item.id)
                return read ? latest(read) : item
              }),
              ...fetched.map(latest),
              ...local,
            ]
            // The transcript only holds delivered input, so a pending row it contains missed its
            // inbox.delivered event (and maybe its enqueued echo) while the event stream was down.
            const delivered = [...admitted].filter((id) => ids.has(id))
            batch(() => {
              delivered.forEach((id) => {
                outbox.delete(id)
                removePending(sessionID, id)
              })
              anchored.add(sessionID)
              stranded.delete(sessionID)
              // Reloaded streams wait for full values. Streams updated during the read retain their prefixes.
              const next = new Map(messages.map((message, index) => [message.id, index]))
              clearStreaming(sessionID, (id, key) => {
                const item = messages[next.get(id) ?? -1]
                if (item?.type === "assistant" && item.time.completed === undefined) return live.parts.has(key)
              })
              messageIndex.set(sessionID, next)
              setStore("session", "message", sessionID, reconcile(messages))
              // Kept pages keep the cursor to the page before them.
              if (!kept) setStore("session", "messageCursor", sessionID, pages.at(-1)?.cursor.next ?? undefined)
            })
          })
        },
        more(sessionID: string) {
          return store.session.messageCursor[sessionID] !== undefined
        },
        loading(sessionID: string) {
          return store.session.messageLoading[sessionID] ?? false
        },
        async loadMore(
          sessionID: string,
          options?: {
            all?: boolean
            signal?: AbortSignal
            /** Runs synchronously inside the store-publication batch. */
            beforePublish?: () => void
          },
        ) {
          const signal = options?.signal
          if (signal?.aborted) return
          while (messageLoads.has(sessionID)) {
            const published = await (() => {
              const pending = messageLoads.get(sessionID)
              if (!signal) return pending
              const aborted = Promise.withResolvers<void>()
              const cancel = () => aborted.resolve()
              signal.addEventListener("abort", cancel, { once: true })
              return Promise.race([pending, aborted.promise])
                .catch((error) => {
                  if (!signal.aborted) throw error
                })
                .finally(() => signal.removeEventListener("abort", cancel))
            })()
            if ((!options?.all && published) || signal?.aborted) return
          }
          const cursor = store.session.messageCursor[sessionID]
          if (!cursor || signal?.aborted) return
          setStore("session", "messageLoading", sessionID, true)
          const owns = (): boolean => messageLoads.get(sessionID) === request
          const request = (async () => {
            const fetched: SessionMessageInfo[] = []
            let next: string | undefined = cursor
            do {
              const response = await api().message.list(
                {
                  sessionID,
                  limit: options?.all ? 200 : messagePageLimit,
                  cursor: next,
                },
                { signal },
              )
              if (signal?.aborted || !owns()) return
              fetched.push(...response.data.map(stored))
              next = response.cursor.next ?? undefined
              if (!options?.all) break
            } while (next)
            // A newer read replaced the transcript this page continues, so the page no longer adjoins it.
            if (store.session.messageCursor[sessionID] !== cursor) return
            // A jump through history publishes once, not once per page of offscreen messages.
            const existing = store.session.message[sessionID] ?? []
            const ids = new Set(existing.map((item) => item.id))
            const messages = [...fetched.reverse().filter((item) => !ids.has(item.id)), ...existing]
            batch(() => {
              options?.beforePublish?.()
              messageIndex.set(sessionID, new Map(messages.map((item, position) => [item.id, position])))
              setStore("session", "message", sessionID, reconcile(messages))
              setStore("session", "messageCursor", sessionID, next)
            })
            return true
          })()
            .catch((error) => {
              if (!signal?.aborted) throw error
            })
            .finally(() => {
              if (owns()) setStore("session", "messageLoading", sessionID, false)
            })
          track(messageLoads, sessionID, request)
          await request
        },
        invalidate(sessionID: string) {
          sync.invalidate(`session.message:${sessionID}`)
        },
      },
      permission: {
        list(sessionID: string) {
          return store.session.permission[sessionID]
        },
        sessions() {
          return Object.entries(store.session.permission).flatMap(([sessionID, requests]) =>
            requests.length > 0 ? [sessionID] : [],
          )
        },
        sync(sessionID: string) {
          return sync.run(`session.permission:${sessionID}`, async () => {
            const started = deletionEpoch
            const list = await api().permission.list({ sessionID }).catch(evictMissing)
            if ((deletedAt.get(sessionID) ?? 0) > started) return
            // Most synced sessions have nothing pending; storing an empty list still wakes every family reader.
            if (list.length === 0 && !store.session.permission[sessionID]?.length) return
            setStore("session", "permission", sessionID, list)
          })
        },
        invalidate(sessionID: string) {
          sync.invalidate(`session.permission:${sessionID}`)
        },
        async reply(input: PermissionReplyInput) {
          await api()
            .permission.reply(input)
            .catch((error: unknown) => {
              if (!isPermissionNotFoundError(error)) throw error
            })
          removePermission(input.sessionID, input.requestID)
        },
      },
      form: {
        list(sessionID: string, ref?: LocationRef) {
          const forms = store.session.form[sessionID]
          if (sessionID !== "global") return forms
          if (!ref) return
          const key = locationKey(ref)
          return forms?.filter((form) => form.location && locationKey(form.location) === key)
        },
        sessions() {
          return Object.entries(store.session.form).flatMap(([sessionID, forms]) =>
            sessionID !== "global" && forms.length > 0 ? [sessionID] : [],
          )
        },
        sync(sessionID: string, ref?: LocationRef) {
          const key = `session.form:${sessionID}:${sessionID === "global" ? locationKey(ref ?? defaultLocation()) : ""}`
          return sync.run(key, async () => {
            if (sessionID === "global") {
              const response = await api().form.list({
                location: locationQuery(ref ?? defaultLocation()),
              })
              const location = {
                directory: response.location.directory,
              }
              const locationID = locationKey(location)
              setStore("session", "form", sessionID, [
                ...(store.session.form[sessionID] ?? []).filter(
                  (form) => form.location && locationKey(form.location) !== locationID,
                ),
                ...response.data.filter((form) => form.sessionID === "global").map((form) => ({ ...form, location })),
              ])
              return
            }
            const updates = new Map<string, FormInfo | undefined>()
            formUpdates.set(sessionID, updates)
            try {
              const list = await api().session.form.list({ sessionID }).catch(evictMissing)
              if (formUpdates.get(sessionID) !== updates) return
              if (!list.length && !updates.size && !store.session.form[sessionID]?.length) return
              const forms = new Map(list.map((item) => [item.id, item]))
              updates.forEach((form, id) => {
                if (form) forms.set(id, form)
                else forms.delete(id)
              })
              setStore("session", "form", sessionID, [...forms.values()])
            } finally {
              formUpdates.delete(sessionID)
            }
          })
        },
        invalidate(sessionID: string, ref?: LocationRef) {
          sync.invalidate(
            `session.form:${sessionID}:${sessionID === "global" ? locationKey(ref ?? defaultLocation()) : ""}`,
          )
        },
        reply(input: SessionFormReplyInput, ref?: LocationRef) {
          return settleForm(input, ref, api().session.form.reply(input, formRequestOptions(input.sessionID, ref)))
        },
        cancel(input: SessionFormCancelInput, ref?: LocationRef) {
          return settleForm(input, ref, api().session.form.cancel(input, formRequestOptions(input.sessionID, ref)))
        },
      },
    },
    project: {
      list() {
        return Object.values(store.project.info)
          .filter((project) => project.time.archived === undefined)
          .toSorted((a, b) => b.time.active - a.time.active)
      },
      get(projectID: string) {
        return store.project.info[projectID]
      },
      sync() {
        return sync.run("project", async () => {
          const projects = await api().project.list()
          setStore("project", "info", reconcile(Object.fromEntries(projects.map((project) => [project.id, project]))))
        })
      },
      invalidate() {
        sync.invalidate("project")
      },
      permission: {
        list(projectID: string) {
          return store.project.permission[projectID]
        },
        sync(projectID: string) {
          return sync.run(`project.permission:${projectID}`, async () => {
            setStore("project", "permission", projectID, await api().permission.saved.list({ projectID }))
          })
        },
        invalidate(projectID: string) {
          sync.invalidate(`project.permission:${projectID}`)
        },
      },
    },
    shell: {
      list(location?: LocationRef) {
        return Object.values(shells.list(location) ?? {})
      },
      listBySession(sessionID: string) {
        return Object.values(store.location)
          .flatMap((data) => Object.values(data.shell ?? {}))
          .filter((shell) => shell.metadata.sessionID === sessionID)
      },
      get(id: string) {
        return Object.values(store.location)
          .map((data) => data.shell?.[id])
          .find((shell) => shell !== undefined)
      },
      sync: shells.sync,
      invalidate: shells.invalidate,
    },
    job: {
      // Running jobs owned by the session or any session below it: a synced tree's listed members, plus jobs whose
      // owner loaded session info places below it.
      list(sessionID: string) {
        const members = store.jobTree[sessionID]
        return Object.values(store.job).filter((job) => members?.[job.id] || jobWithin(job, sessionID))
      },
      sync(sessionID: string) {
        return sync.run(`job:${sessionID}`, async () => {
          const updates = new Map<string, JobInfo | undefined>()
          jobUpdates.set(sessionID, updates)
          const list = await api()
            .experimental.job.list({ sessionID, descendants: true, status: "running" })
            .catch((error: unknown) => {
              if (jobUpdates.get(sessionID) === updates) jobUpdates.delete(sessionID)
              return evictMissing(error)
            })
          if (jobUpdates.get(sessionID) !== updates) return
          jobUpdates.delete(sessionID)
          const listed = new Map(list.map((job) => [job.id, job]))
          const next = new Map(listed)
          updates.forEach((info, id) => {
            if (!info) return next.delete(id)
            if (listed.has(id) || jobWithin(info, sessionID)) next.set(id, info)
          })
          const previous = store.jobTree[sessionID] ?? {}
          setStore(
            produce((draft) => {
              Object.values(draft.job).forEach((job) => {
                if (next.has(job.id)) return
                if (previous[job.id] || jobWithin(job, sessionID)) delete draft.job[job.id]
              })
              next.forEach((job, id) => (draft.job[id] = job))
              draft.jobTree[sessionID] = Object.fromEntries([...next.keys()].map((id) => [id, true as const]))
            }),
          )
        })
      },
      invalidate(sessionID: string) {
        sync.invalidate(`job:${sessionID}`)
      },
    },
    location: {
      info(ref?: LocationRef) {
        return store.location[locationKey(ref ?? defaultLocation())]?.info
      },
      default() {
        return defaultLocation()
      },
      syncInfo(ref?: LocationRef) {
        const current = ref ?? defaultLocation()
        return sync.run(`location:${locationKey(current)}`, async () => {
          const location = await api().location.get({ location: locationQuery(current) })
          const key = locationKey(location)
          if (!store.location[key]) setStore("location", key, {})
          setStore("location", key, "info", location)
          if (location.directory !== current.directory) setCanonicalDirectory(current.directory, location.directory)
          if (!ref) {
            setDefaultLocation({ directory: location.directory })
          }
        })
      },
      async sync(ref?: LocationRef) {
        await result.location.syncInfo(ref)
        const location = ref ?? defaultLocation()
        await Promise.all([
          flags.sync(location),
          result.location.vcs.sync(location),
          result.location.agent.sync(location),
          result.location.command.sync(location),
          result.location.integration.sync(location),
          result.location.mcp.server.sync(location),
          result.location.mcp.resource.sync(location),
          result.location.model.sync(location),
          result.location.provider.sync(location),
          result.location.reference.sync(location),
          result.location.skill.sync(location),
          result.shell.sync(location),
          result.session.form.sync("global", location),
        ])
      },
      invalidate(ref?: LocationRef) {
        const location = ref ?? defaultLocation()
        bumpCatalog(location)
        sync.invalidate(`location:${locationKey(location)}`)
        result.location.vcs.invalidate(location)
        result.location.agent.invalidate(location)
        result.location.command.invalidate(location)
        result.location.config.invalidate(location)
        result.location.integration.invalidate(location)
        result.location.mcp.server.invalidate(location)
        result.location.mcp.resource.invalidate(location)
        result.location.model.invalidate(location)
        result.location.plugin.invalidate(location)
        result.location.provider.invalidate(location)
        result.location.reference.invalidate(location)
        result.location.skill.invalidate(location)
        flags.invalidate(location)
        result.shell.invalidate(location)
        result.session.form.invalidate("global", location)
      },
      catalogReady(ref?: LocationRef) {
        return store.location[locationKey(ref ?? defaultLocation())]?.catalogReady === true
      },
      catalogGeneration(ref?: LocationRef) {
        return currentCatalogGeneration(ref)
      },
      settleCatalog(ref?: LocationRef, expectedGeneration?: number) {
        return settleCatalog(ref, expectedGeneration)
      },
      vcs: { info: vcs.list, sync: vcs.sync, invalidate: vcs.invalidate },
      flag(key: string, ref?: LocationRef) {
        return flags.list(ref)?.[key] === true
      },
      flags: { list: flags.list, sync: flags.sync, invalidate: flags.invalidate },
      usage: { limits: usageLimits.list, sync: usageLimits.sync, invalidate: usageLimits.invalidate },
      agent: locationResource("agent", (location) => api().agent.list({ location })),
      command: locationResource("command", (location) => api().command.list({ location })),
      config: locationResource(
        "config",
        async (location) => ({
          location: { directory: location.directory },
          data: await api().config.get({ location }),
        }),
        { alias: true },
      ),
      integration: locationResource("integration", (location) => api().integration.list({ location })),
      mcp: {
        server: locationResource("mcpServer", (location) => api().mcp.list({ location })),
        resource: locationResource("mcpResource", async (location) => {
          const response = await api().mcp.resource.catalog({ location })
          return { location: response.location, data: response.data.resources }
        }),
      },
      model: locationResource("model", (location) => api().model.list({ location }), { alias: true }),
      plugin: locationResource("plugin", (location) => api().plugin.list({ location }), { alias: true }),
      provider: locationResource("provider", (location) => api().provider.list({ location }), { alias: true }),
      reference: locationResource("reference", (location) => api().reference.list({ location })),
      websearch: {
        list(location?: LocationRef) {
          return store.location[locationKey(location ?? defaultLocation())]?.websearch
        },
        async refresh(ref?: LocationRef) {
          const input = { location: locationQuery(ref ?? defaultLocation()) }
          const providers = await api().websearch.providers(input)
          const key = locationKey(providers.location)
          setStore("location", key, { websearch: providers.data })
        },
      },
      skill: locationResource("skill", (location) => api().skill.list({ location })),
    },
  }

  createEffect(() => {
    if (config.connection?.status() === "connected") return
    sync.invalidate()
    for (const key of Object.keys(store.location)) {
      catalogGeneration.set(key, (catalogGeneration.get(key) ?? 0) + 1)
      if (store.location[key]?.catalogReady) setStore("location", key, { catalogReady: false })
    }
  })

  onCleanup(
    config.event.listen(({ details }) => {
      handleEvent(details)
    }),
  )

  return result
}

export type Data = ReturnType<typeof createData>

// 404 is a declared status, so the client parses its body as a tagged error and fails on the old server's empty,
// non-JSON body before it can report the status. Undeclared statuses such as 500 or 502 fail as UnexpectedStatus.
function missingEndpoint(error: unknown) {
  if (!(error instanceof ClientError)) return false
  if (error.reason === "UnexpectedStatus") return (error.cause as { status?: number } | undefined)?.status === 404
  return error.reason === "UnsupportedContentType"
}
