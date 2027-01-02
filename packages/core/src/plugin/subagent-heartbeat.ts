export * as SubagentHeartbeatPlugin from "./subagent-heartbeat.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Event } from "@opencode/schema/job"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Cause, Clock, Context, Effect, Layer, Schema, Stream } from "effect"
import { Bus } from "../bus.js"
import { Flag } from "../flag.js"
import { Form } from "../form.js"
import { Job } from "../job.js"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { SessionEvent } from "../session/event.js"
import type { SessionMessage } from "../session/message.js"
import { SessionSchema } from "../session/schema.js"
import { SessionStore } from "../session/store.js"
import { SubagentCompletion } from "../session/subagent-completion.js"

export const SOURCE = "subagent-heartbeat"
export const MIN_AGE_MS = 2 * 60_000
export const INTERVAL_MS = 3 * 60_000
export const QUIET_MS = 5 * 60_000
export const BLOCKED_DWELL_MS = 15_000
export const MAX_ENTRIES = 10

const MAX_PARENTS_CACHE = 512

type SubagentRecovery = Extract<Job.Recovery, { kind: "subagent" }>
type Phase = "running" | "tool" | "permission" | "question" | "retrying" | "compacting" | "held"
type StatusKey = "ok" | "permission" | "question" | "quiet"
type Wait =
  | { readonly kind: "permission"; readonly id: Permission.ID; readonly owner: SessionSchema.ID; readonly location?: string; readonly since: number }
  | { readonly kind: "question"; readonly id: Form.ID; readonly owner: SessionSchema.ID; readonly since: number }
type ActiveWait = { readonly kind: "permission" | "question"; readonly since: number }
type Reported = { readonly generation: number; readonly status: StatusKey }
type LocationRef = { readonly directory: string; readonly workspaceID?: string }
type LocationHandle = {
  readonly key: string
  readonly enabled: boolean
  readonly hasPermission: (id: Permission.ID) => Effect.Effect<boolean>
}

type ChildState = {
  generation: number
  parentID: SessionSchema.ID
  locationKey?: string
  lastActivityAt: number
  steps: number
  lastAssistantID?: SessionMessage.ID
  retrying: boolean
  compacting: boolean
  held: boolean
  tools: Map<string, { name: string; called: boolean }>
  lastProgress?: string
}

type Entry = {
  readonly id: SessionSchema.ID
  readonly generation: number
  readonly agent: string
  readonly description: string
  readonly startedAt: number
  readonly quietMs?: number
  readonly steps: number
  readonly phase: Phase
  readonly tool?: string
  readonly shownKey: StatusKey
  readonly ready: boolean
}

export interface LocationRegistration {
  readonly location: LocationRef
  readonly enabled: boolean
  readonly hasPermission: (id: Permission.ID) => Effect.Effect<boolean>
  readonly pendingPermissions?: Effect.Effect<ReadonlyArray<Pick<Permission.Request, "id" | "sessionID">>>
  readonly pendingForms?: Effect.Effect<ReadonlyArray<Pick<Form.Info, "id" | "sessionID">>>
}

export interface TrackerInterface {
  /** Registers, updates, or (with `undefined`) removes one loaded Location's flag and interaction handle. */
  readonly setLocation: (token: symbol, registration: LocationRegistration | undefined) => Effect.Effect<void>
  /** Returns a compact `<system-update>` block when a parent step is due for a passive heartbeat. */
  readonly notice: (parentID: SessionSchema.ID) => Effect.Effect<string | undefined>
}

/** Process-global tracker so one Bus subscription observes subagents across all Locations and reloads. */
export class Tracker extends Context.Service<Tracker, TrackerInterface>()("@opencode/SubagentHeartbeat.Tracker") {}

const isSessionID = Schema.is(SessionSchema.ID)
const locationKey = (ref: LocationRef) => `${ref.workspaceID ?? ""}\0${ref.directory}`
const waitKey = (kind: "p" | "f", owner: SessionSchema.ID, id: string) => `${kind}:${owner}\0${id}`
const BOUNDARY = new Set([
  "session.tool.success",
  "session.tool.failed",
  "session.execution.started",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.step.started",
  "session.step.ended",
  "session.step.failed",
])

const PHASE_LABEL: Record<Exclude<Phase, "tool">, string> = {
  permission: "waiting on permission",
  question: "waiting on question",
  compacting: "compacting",
  retrying: "retrying",
  held: "waiting on background work",
  running: "thinking",
}

const WATCHED = [
  Event.Updated,
  SessionEvent.Deleted,
  SessionEvent.Moved,
  SessionEvent.Execution.Started,
  SessionEvent.Execution.Succeeded,
  SessionEvent.Execution.Failed,
  SessionEvent.Execution.Interrupted,
  SessionEvent.Step.Started,
  SessionEvent.Step.FirstToken,
  SessionEvent.Step.Streamed,
  SessionEvent.Step.Ended,
  SessionEvent.Step.Failed,
  SessionEvent.Text.Started,
  SessionEvent.Text.Delta,
  SessionEvent.Text.Ended,
  SessionEvent.Reasoning.Started,
  SessionEvent.Reasoning.Delta,
  SessionEvent.Reasoning.Ended,
  SessionEvent.Tool.Input.Started,
  SessionEvent.Tool.Called,
  SessionEvent.Tool.Progress,
  SessionEvent.Tool.Success,
  SessionEvent.Tool.Failed,
  SessionEvent.RetryScheduled,
  SessionEvent.Compaction.Started,
  SessionEvent.Compaction.Delta,
  SessionEvent.Compaction.Ended,
  SessionEvent.Compaction.Failed,
  Permission.Event.Asked,
  Permission.Event.Replied,
  Form.Event.Created,
  Form.Event.Replied,
  Form.Event.Cancelled,
] as const

const makeTracker = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const jobs = yield* Job.Service
  const store = yield* SessionStore.Service

  const locations = new Map<symbol, LocationHandle>()
  const children = new Map<SessionSchema.ID, ChildState>()
  // Stored globally by request so a child that gains a held job later still sees prior descendant waits.
  const waits = new Map<string, Wait>()
  const emitted = new Map<SessionSchema.ID, { at: number; states: Map<SessionSchema.ID, Reported> }>()
  const parents = new Map<SessionSchema.ID, SessionSchema.ID | null>()

  // Latest registration wins so a reloaded instance overrides a draining predecessor; undefined means unloaded.
  const locationEnabled = (key: string | undefined): boolean | undefined => {
    if (key === undefined) return undefined
    let result: boolean | undefined
    for (const handle of locations.values()) if (handle.key === key) result = handle.enabled
    return result
  }

  const cacheParent = (id: SessionSchema.ID, parentID: SessionSchema.ID | null) => {
    if (parents.size >= MAX_PARENTS_CACHE && !parents.has(id)) {
      const oldest = parents.keys().next().value
      if (oldest !== undefined) parents.delete(oldest)
    }
    parents.set(id, parentID)
  }

  const parentOf = Effect.fnUntraced(function* (id: SessionSchema.ID) {
    if (parents.has(id)) return parents.get(id) ?? undefined
    const session = yield* store.get(id)
    if (!session) return undefined
    cacheParent(id, session.parentID ?? null)
    return session.parentID
  })

  const ancestorsOf = Effect.fnUntraced(function* (id: SessionSchema.ID) {
    if (parents.get(id) === null) return []
    const found: Array<readonly [SessionSchema.ID, ChildState]> = []
    const seen = new Set<SessionSchema.ID>([id])
    let current = yield* parentOf(id)
    while (current !== undefined && !seen.has(current)) {
      seen.add(current)
      const state = children.get(current)
      if (state) found.push([current, state])
      current = yield* parentOf(current)
    }
    return found
  })

  const descends = Effect.fnUntraced(function* (from: SessionSchema.ID, ancestor: SessionSchema.ID) {
    if (from === ancestor) return true
    const seen = new Set<SessionSchema.ID>([from])
    let current = yield* parentOf(from)
    while (current !== undefined && !seen.has(current)) {
      if (current === ancestor) return true
      seen.add(current)
      current = yield* parentOf(current)
    }
    return false
  })

  const waitOf = Effect.fnUntraced(function* (id: SessionSchema.ID): Effect.fn.Return<ActiveWait | undefined> {
    if (waits.size === 0) return undefined
    let permissionSince: number | undefined
    let questionSince: number | undefined
    for (const wait of waits.values()) {
      if (!(yield* descends(wait.owner, id))) continue
      if (wait.kind === "permission") {
        permissionSince = permissionSince === undefined ? wait.since : Math.min(permissionSince, wait.since)
        continue
      }
      questionSince = questionSince === undefined ? wait.since : Math.min(questionSince, wait.since)
    }
    if (permissionSince !== undefined) return { kind: "permission", since: permissionSince }
    if (questionSince !== undefined) return { kind: "question", since: questionSince }
    return undefined
  })

  // Permission.assert drops interrupted asks without publishing permission.replied, while backgrounded
  // Code Mode scripts keep theirs alive across tool/step/execution boundaries; check the live service.
  const reconcilePermissions = Effect.fnUntraced(function* (filter?: {
    readonly owner?: SessionSchema.ID
    readonly location?: string
  }) {
    if (waits.size === 0 || locations.size === 0) return false
    let removed = false
    for (const [key, wait] of [...waits]) {
      if (wait.kind !== "permission") continue
      if (filter?.owner !== undefined && wait.owner !== filter.owner) continue
      if (filter?.location !== undefined && wait.location !== filter.location) continue
      const handles = [...locations.values()].filter((h) => wait.location === undefined || h.key === wait.location)
      // Keep the wait while its Location has no registered handle (e.g. during a plugin reload gap).
      if (handles.length === 0) continue
      let alive = false
      for (const handle of handles) {
        if (yield* handle.hasPermission(wait.id)) {
          alive = true
          break
        }
      }
      if (!alive) {
        waits.delete(key)
        removed = true
      }
    }
    return removed
  })

  const removeChild = (id: SessionSchema.ID, parentID: SessionSchema.ID) => {
    children.delete(id)
    const prev = emitted.get(parentID)
    if (prev) {
      prev.states.delete(id)
      if (![...children.values()].some((child) => child.parentID === parentID)) emitted.delete(parentID)
    }
    if (children.size === 0) parents.clear()
  }

  const syncProgress = Effect.fnUntraced(function* (id: SessionSchema.ID, state: ChildState) {
    const on = locationEnabled(state.locationKey)
    if (on === undefined) return
    if (!on) {
      if (state.lastProgress === undefined) return
      const current = yield* jobs.currentGeneration(id)
      if (locationEnabled(state.locationKey) !== false || !current?.running || current.generation !== state.generation)
        return
      state.lastProgress = undefined
      yield* jobs.progress(id, undefined)
      return
    }
    const derived = phaseOf(state, yield* waitOf(id))
    if (derived.phase === "running" && state.steps === 0 && state.lastProgress === undefined) return
    const label = phaseLabel(derived.phase, derived.tool)
    const message = state.steps > 0 ? `step ${state.steps} · ${label}` : label
    const key = `${derived.phase}\0${message}`
    if (state.lastProgress === key) return
    const current = yield* jobs.currentGeneration(id)
    // Recheck enablement after waitOf's async lookup so a concurrent disable cannot be overwritten.
    if (locationEnabled(state.locationKey) !== true || !current?.running || current.generation !== state.generation)
      return
    state.lastProgress = key
    // Omit numeric `progress`: clients render it without `total` as a 0..1 percentage.
    yield* jobs.progress(id, { phase: derived.phase, message })
  })

  const syncAll = Effect.suspend(() =>
    Effect.forEach([...children], ([id, state]) => syncProgress(id, state), { discard: true }),
  )

  const track = Effect.fnUntraced(function* (id: SessionSchema.ID, parentID: SessionSchema.ID, now: number) {
    const current = yield* jobs.currentGeneration(id)
    if (!current?.running || children.get(id)?.generation === current.generation) return
    const [held, parent] = yield* Effect.all([jobs.isHeld(id), store.get(parentID)])
    const state: ChildState = {
      generation: current.generation,
      parentID,
      locationKey: parent ? locationKey(parent.location) : undefined,
      // Anchor to observation time so rehydrated jobs are not flagged quiet for downtime before restart.
      lastActivityAt: now,
      steps: 0,
      retrying: false,
      compacting: false,
      held,
      tools: new Map(),
    }
    // Insert before syncProgress so the resulting experimental.job.updated hits the generation guard above.
    children.set(id, state)
    cacheParent(id, parentID)
    yield* syncProgress(id, state)
  })

  const targetsOf = Effect.fnUntraced(function* (id: SessionSchema.ID) {
    const child = children.get(id)
    const ancestors = yield* ancestorsOf(id)
    return child ? [[id, child] as const, ...ancestors] : ancestors
  })

  const handle = Effect.fnUntraced(function* (event: Bus.SubscribePayload<typeof WATCHED>) {
    if (event.type === "experimental.job.updated") {
      const info = event.data.info
      if (info.kind === "codemode" && info.status !== "running") {
        if (yield* reconcilePermissions({ owner: info.sessionID })) {
          for (const [targetID, state] of yield* targetsOf(info.sessionID)) yield* syncProgress(targetID, state)
        }
        return
      }
      if (info.kind !== "subagent") return
      if (info.status === "running") {
        yield* track(info.childSessionID, info.sessionID, yield* Clock.currentTimeMillis)
        return
      }
      // A superseded generation can settle after a newer one replaced it in Job's registry.
      if ((yield* jobs.currentGeneration(info.childSessionID))?.running) return
      removeChild(info.childSessionID, info.sessionID)
      return
    }

    if (event.type === "session.moved") {
      const key = locationKey(event.data.location)
      for (const [id, state] of [...children]) {
        if (state.parentID !== event.data.sessionID) continue
        state.locationKey = key
        yield* syncProgress(id, state)
      }
      return
    }

    // Let blocked or quiet children re-surface once after their prior notice is compacted away.
    if (event.type === "session.compaction.ended") emitted.get(event.data.sessionID)?.states.clear()

    if (event.type === "session.deleted") {
      const id = event.data.sessionID
      const existing = children.get(id)
      if (existing) removeChild(id, existing.parentID)
      emitted.delete(id)
      parents.delete(id)
      let dropped = false
      for (const [key, wait] of waits) {
        if (wait.owner === id) {
          waits.delete(key)
          dropped = true
        }
      }
      if (dropped) yield* syncAll
      return
    }

    // Track permission and form waits even with no active subagent job so later held jobs inherit them.
    if (
      event.type === "permission.asked" ||
      event.type === "permission.replied" ||
      event.type === "form.created" ||
      event.type === "form.replied" ||
      event.type === "form.cancelled"
    ) {
      const rawID = event.type === "form.created" ? event.data.form.sessionID : event.data.sessionID
      if (!isSessionID(rawID)) return
      const now = yield* Clock.currentTimeMillis
      if (event.type === "permission.asked") {
        const loc = event.location ? locationKey(event.location) : undefined
        // Skip unregistered Locations (e.g. plugin removed); a reloading Location re-seeds in setLocation.
        if (loc === undefined ? locations.size > 0 : locationEnabled(loc) !== undefined) {
          waits.set(waitKey("p", rawID, event.data.id), {
            kind: "permission",
            id: event.data.id,
            owner: rawID,
            location: loc,
            since: now,
          })
        }
      }
      if (event.type === "permission.replied") waits.delete(waitKey("p", rawID, event.data.requestID))
      if (event.type === "form.created") {
        waits.set(waitKey("f", rawID, event.data.form.id), {
          kind: "question",
          id: event.data.form.id,
          owner: rawID,
          since: now,
        })
      }
      if (event.type === "form.replied" || event.type === "form.cancelled") {
        waits.delete(waitKey("f", rawID, event.data.id))
      }
      if (children.size === 0) return
      for (const [targetID, state] of yield* targetsOf(rawID)) {
        state.lastActivityAt = now
        yield* syncProgress(targetID, state)
      }
      return
    }

    const id = event.data.sessionID
    const isBoundary = BOUNDARY.has(event.type)

    const child = children.size > 0 ? children.get(id) : undefined
    const ancestors = children.size > 0 ? yield* ancestorsOf(id) : []
    if (!child && ancestors.length === 0) {
      if (isBoundary) yield* reconcilePermissions({ owner: id })
      return
    }

    const now = yield* Clock.currentTimeMillis
    const targets = child ? [[id, child] as const, ...ancestors] : ancestors
    for (const [, state] of targets) state.lastActivityAt = now

    if (isBoundary) {
      const changed = yield* reconcilePermissions({ owner: id })
      if (event.type === "session.tool.success" || event.type === "session.tool.failed") {
        child?.tools.delete(event.data.id)
        if (changed) {
          for (const [targetID, state] of targets) yield* syncProgress(targetID, state)
          return
        }
        if (child) yield* syncProgress(id, child)
        return
      }
      if (changed) for (const [ancID, anc] of ancestors) yield* syncProgress(ancID, anc)
      if (!child) return
      child.tools.clear()
      if (event.type === "session.execution.started") {
        child.held = false
        child.retrying = false
        child.compacting = false
      }
      if (event.type === "session.step.started") {
        child.held = false
        child.compacting = false
        if (!child.retrying && child.lastAssistantID !== event.data.assistantMessageID) child.steps += 1
        child.lastAssistantID = event.data.assistantMessageID
        child.retrying = false
      }
      if (
        event.type === "session.execution.succeeded" ||
        event.type === "session.execution.failed" ||
        event.type === "session.execution.interrupted"
      ) {
        child.retrying = false
        child.compacting = false
        if (event.type === "session.execution.interrupted" && event.data.reason === "shutdown") return
        const current = yield* jobs.currentGeneration(id)
        if (!current?.running) return removeChild(id, child.parentID)
        if (current.generation !== child.generation) return
        child.held = true
      }
      return yield* syncProgress(id, child)
    }

    if (!child) return
    switch (event.type) {
      case "session.tool.input.started":
        child.tools.set(event.data.id, { name: event.data.name, called: false })
        return
      case "session.tool.called": {
        const name = child.tools.get(event.data.id)?.name ?? "tool"
        child.tools.delete(event.data.id)
        child.tools.set(event.data.id, { name, called: true })
        return yield* syncProgress(id, child)
      }
      case "session.retry.scheduled":
        child.retrying = true
        child.tools.clear()
        return yield* syncProgress(id, child)
      case "session.compaction.started":
        child.compacting = true
        return yield* syncProgress(id, child)
      case "session.compaction.ended":
      case "session.compaction.failed":
        child.compacting = false
        return yield* syncProgress(id, child)
      default:
        return
    }
  })

  yield* bus.subscribe(WATCHED).pipe(
    Stream.runForEach((event) =>
      handle(event).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause)
            : Effect.logWarning("subagent heartbeat event failed", { type: event.type, cause }),
        ),
      ),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )

  // Job cancellation publishes its terminal event before closing the job scope, so recheck dropped asks after settle.
  yield* Effect.acquireRelease(
    jobs.onSettled(() =>
      reconcilePermissions().pipe(Effect.flatMap((changed) => (changed ? syncAll : Effect.void))),
    ),
    (unsubscribe) => unsubscribe,
  )

  // Seed any subagent jobs already running before the subscription attached.
  const boot = yield* Clock.currentTimeMillis
  for (const recovery of yield* jobs.runningBackground) {
    if (recovery.kind === "subagent") yield* track(recovery.childSessionID, recovery.parentSessionID, boot)
  }

  const setLocation: TrackerInterface["setLocation"] = Effect.fnUntraced(function* (token, registration) {
    if (registration === undefined) {
      const prev = locations.get(token)
      locations.delete(token)
      // Drop permission waits no remaining handle can reconcile; a reloading Location re-seeds on mount.
      if (prev && locationEnabled(prev.key) === undefined) {
        for (const [key, wait] of waits) {
          if (wait.kind === "permission" && (wait.location === prev.key || (wait.location === undefined && locations.size === 0)))
            waits.delete(key)
        }
      }
      return
    }
    const key = locationKey(registration.location)
    const isNew = !locations.has(token)
    locations.set(token, { key, enabled: registration.enabled, hasPermission: registration.hasPermission })
    let waitsChanged = false
    if (isNew) {
      const now = yield* Clock.currentTimeMillis
      for (const req of registration.pendingPermissions ? yield* registration.pendingPermissions : []) {
        const id = waitKey("p", req.sessionID, req.id)
        if (waits.has(id)) continue
        waits.set(id, { kind: "permission", id: req.id, owner: req.sessionID, location: key, since: now })
        waitsChanged = true
      }
      for (const form of registration.pendingForms ? yield* registration.pendingForms : []) {
        if (!isSessionID(form.sessionID)) continue
        const id = waitKey("f", form.sessionID, form.id)
        if (waits.has(id)) continue
        waits.set(id, { kind: "question", id: form.id, owner: form.sessionID, since: now })
        waitsChanged = true
      }
      if (yield* reconcilePermissions({ location: key })) waitsChanged = true
    }
    for (const [id, state] of [...children]) {
      if (state.locationKey === key || waitsChanged) yield* syncProgress(id, state)
    }
  })

  const notice: TrackerInterface["notice"] = Effect.fnUntraced(function* (parentID) {
    const running = (yield* jobs.runningBackground).filter(
      (recovery): recovery is SubagentRecovery => recovery.kind === "subagent" && recovery.parentSessionID === parentID,
    )
    if (running.length === 0) {
      emitted.delete(parentID)
      return undefined
    }
    if (yield* reconcilePermissions()) yield* syncAll
    const now = yield* Clock.currentTimeMillis
    const entries: Entry[] = []
    for (const recovery of running) {
      const id = recovery.childSessionID
      const [info, current] = yield* Effect.all([jobs.get(id), jobs.currentGeneration(id)])
      if (!info || info.status !== "running" || !current?.running) continue
      const tracked = children.get(id)
      const state = tracked?.generation === current.generation ? tracked : undefined
      const wait = yield* waitOf(id)
      const derived = phaseOf(state, wait, state ? state.held : yield* jobs.isHeld(id))
      const waiting = derived.phase === "permission" || derived.phase === "question"
      const silentMs = Math.max(0, now - (state?.lastActivityAt ?? now))
      const quietMs = !waiting && silentMs >= QUIET_MS ? silentMs : undefined
      entries.push({
        id,
        generation: current.generation,
        agent: recovery.agent,
        description: recovery.description,
        startedAt: info.started_at,
        quietMs,
        steps: state?.steps ?? 0,
        phase: derived.phase,
        tool: derived.tool,
        shownKey: waiting ? derived.phase : quietMs !== undefined ? "quiet" : "ok",
        ready: !waiting || (wait !== undefined && now - wait.since >= BLOCKED_DWELL_MS),
      })
    }
    if (entries.length === 0) {
      emitted.delete(parentID)
      return undefined
    }

    const prev = emitted.get(parentID)
    const before = (entry: Entry): StatusKey => {
      const prior = prev?.states.get(entry.id)
      return prior?.generation === entry.generation ? prior.status : "ok"
    }
    const sorted = entries.toSorted((a, b) => rank(a) - rank(b) || a.startedAt - b.startedAt || a.id.localeCompare(b.id))
    const shown = sorted.slice(0, MAX_ENTRIES)
    const routineDue =
      entries.some((entry) => now - entry.startedAt >= MIN_AGE_MS) && (prev === undefined || now - prev.at >= INTERVAL_MS)
    const transitioned = shown.some((entry) => entry.ready && entry.shownKey !== before(entry))
    if (!routineDue && !(transitioned && (prev === undefined || now - prev.at >= BLOCKED_DWELL_MS))) return undefined

    // Record only displayed entries so omitted children can still trigger once they move into view.
    const shownIDs = new Set(shown.map((entry) => entry.id))
    const states = new Map<SessionSchema.ID, Reported>()
    for (const entry of entries) {
      if (shownIDs.has(entry.id)) {
        states.set(entry.id, { generation: entry.generation, status: entry.shownKey })
        continue
      }
      const prior = prev?.states.get(entry.id)
      if (prior?.generation === entry.generation) states.set(entry.id, prior)
    }
    emitted.set(parentID, { at: now, states })
    return formatNotice(shown, entries.length, now)
  })

  return Tracker.of({ setLocation, notice })
})

export const trackerNode = makeGlobalNode({
  service: Tracker,
  layer: Layer.effect(Tracker, makeTracker),
  deps: [Bus.node, Job.node, SessionStore.node],
})

export const Plugin = define({
  id: "opencode.subagent-heartbeat",
  effect: Effect.fn("SubagentHeartbeatPlugin")(function* (ctx) {
    const tracker = yield* Tracker
    const flags = yield* Flag.Service
    const location = yield* Location.Service
    const permissions = yield* Permission.Service
    const forms = yield* Form.Service
    const token = Symbol("subagent-heartbeat")
    const hasPermission = (id: Permission.ID) => permissions.get(id).pipe(Effect.map((item) => item !== undefined))
    const sync = flags.enabled("subagent_heartbeat").pipe(
      Effect.flatMap((enabled) =>
        tracker.setLocation(token, {
          location,
          enabled,
          hasPermission,
          pendingPermissions: permissions.list(),
          pendingForms: forms.list(),
        }),
      ),
    )
    yield* Effect.addFinalizer(() => tracker.setLocation(token, undefined))
    yield* flags.changes().pipe(
      Stream.filter((keys) => keys.has("subagent_heartbeat")),
      Stream.runForEach(() => sync),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* sync
    yield* ctx.session.hook("experimental.step", (event) =>
      Effect.gen(function* () {
        if (!(yield* flags.enabled("subagent_heartbeat"))) return
        const text = yield* tracker.notice(event.sessionID)
        if (text === undefined) return
        // Omit description, jobID, and source: "subagent" so TUI, cli-rs, and Desktop keep it out of timelines.
        event.messages.push({ text, metadata: { source: SOURCE } })
      }).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause)
            : Effect.logWarning("failed to record subagent heartbeat", { sessionID: event.sessionID, cause }),
        ),
      ),
    )
  }),
})

function phaseOf(
  state: ChildState | undefined,
  wait: ActiveWait | undefined,
  held = state?.held ?? false,
): { readonly phase: Phase; readonly tool?: string } {
  if (wait) return { phase: wait.kind }
  if (state?.compacting) return { phase: "compacting" }
  if (state?.retrying) return { phase: "retrying" }
  if (held) return { phase: "held" }
  let tool: string | undefined
  if (state) for (const item of state.tools.values()) if (item.called) tool = item.name
  return tool !== undefined ? { phase: "tool", tool } : { phase: "running" }
}

const phaseLabel = (phase: Phase, tool: string | undefined) =>
  phase === "tool" ? plain(tool ?? "tool", 24) || "tool" : PHASE_LABEL[phase]

const plain = (value: string, max: number) =>
  SubagentCompletion.truncate(value.replace(/[\s\p{Cc}\p{Cf}]+/gu, " ").trim(), max)

const escapeXml = (value: string) => value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")

function formatDuration(ms: number): string {
  const minutes = Math.floor(Math.max(0, ms) / 60_000)
  if (minutes === 0) return `${Math.floor(Math.max(0, ms) / 1_000)}s`
  const hours = Math.floor(minutes / 60)
  if (hours === 0) return `${minutes}m`
  const rem = minutes % 60
  return rem === 0 ? `${hours}h` : `${hours}h${rem}m`
}

function rank(entry: Entry): number {
  if (entry.phase === "permission") return 0
  if (entry.phase === "question") return 1
  if (entry.quietMs !== undefined) return 2
  if (entry.phase === "retrying" || entry.phase === "compacting" || entry.phase === "held") return 3
  return 4
}

function formatNotice(shown: readonly Entry[], total: number, now: number): string {
  const quietNote = shown.some((entry) => entry.quietMs !== undefined) ? "; quiet means no recent events, not failure" : ""
  const lines = shown.map((entry) => {
    const details = [
      escapeXml(plain(entry.agent, 24) || "subagent"),
      formatDuration(now - entry.startedAt),
      entry.steps > 0 ? `step ${entry.steps}` : undefined,
      escapeXml(phaseLabel(entry.phase, entry.tool)),
      entry.quietMs !== undefined ? `quiet ${formatDuration(entry.quietMs)}` : undefined,
    ].filter((part): part is string => part !== undefined)
    const description = escapeXml(plain(entry.description, 60))
    const head = `- ${escapeXml(plain(entry.id, 64))} (${details.join(", ")})`
    return description ? `${head}: ${description}` : head
  })
  const extra = total - shown.length
  return [
    "<system-update>",
    `Subagent status (${total} running; passive, do not poll or reply to acknowledge${quietNote}):`,
    ...lines,
    ...(extra > 0 ? [`+${extra} more running`] : []),
    "</system-update>",
  ].join("\n")
}
