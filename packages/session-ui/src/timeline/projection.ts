import type {
  ModelRef,
  SessionMessageAssistant,
  SessionMessageIdle,
  SessionMessageInfo,
  SessionMessageShell,
  SessionMessageUser,
  SessionStatus,
} from "@opencode/client/promise"
import { Effect, Option, Predicate, Schema } from "effect"
import { createComputed, createMemo, createSignal, mapArray, untrack, type Accessor } from "solid-js"
import {
  currentContentDefaultOpen,
  currentToolHasLoadedFiles,
  currentToolMetadata,
} from "../message/current-tool-state"
import { turnCommentary } from "./commentary"
import { goAccess } from "./go-access"
import { TimelineRow, type PartGroup, type PartRef, type TimelineRowMap } from "./timeline-row"
import { timelineNoticeRequired, type TimelineDetail } from "./detail"
import { placeFactOf, toolName, type PlaceFact } from "./facts"
import {
  placeContent,
  placeNotice,
  placer,
  placeScriptChange,
  scriptChangeItems,
  type Place,
  type PlaceFactOf,
} from "./place"
import {
  IDLE_TURN_PHASE,
  isInterruptedError,
  sameTurnPhase,
  transitionTurnPhase,
  viewTurnPhase,
  type TurnErrorInfo,
  type TurnPhase,
  type TurnPhaseEvent,
  type TurnThinkingPlacement,
} from "./turn-phase-machine"

export { TimelineRow, type PartGroup, type PartRef, type TimelineRowMap, type TurnPhase }

export type ReasoningMode = "hidden" | "compact" | "full"

type Notice = Exclude<SessionMessageInfo, { type: "user" | "assistant" | "shell" | "idle" }>

type FailedIdle = SessionMessageIdle & {
  outcome: "failed"
  error: NonNullable<SessionMessageIdle["error"]>
}

type Entry =
  | { type: "assistant"; message: SessionMessageAssistant; run: number }
  | { type: "notice"; message: Notice }
  | { type: "idle"; message: FailedIdle }
  | { type: "diff"; message: SessionMessageIdle; from: string; files: string[] }

type Content = SessionMessageAssistant["content"][number]

type Tool = Extract<Content, { type: "tool" }>

type GroupRow = Extract<TimelineRow.TimelineRow, { _tag: "AssistantPart" }>

type PriorGroup = { index: number; row: GroupRow }

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

const decodeString = Schema.decodeUnknownOption(Schema.String)

// A field of the wrong type decodes as absent, so one bad field does not discard its neighbours.
function lenient<S extends Schema.Top>(schema: S) {
  return Schema.optionalKey(schema.pipe(Schema.catchDecoding(() => Effect.succeedNone)))
}

const decodeLocalAgent = Schema.decodeUnknownOption(Schema.Struct({ agent: Schema.String }))

const decodeLocalModel = Schema.decodeUnknownOption(
  Schema.Struct({
    model: Schema.Struct({
      id: lenient(Schema.String),
      modelID: lenient(Schema.String),
      providerID: Schema.String,
      variant: lenient(Schema.String),
    }),
  }),
)

const decodeErrorEnvelope = Schema.decodeUnknownOption(
  Schema.Struct({ error: Schema.optionalKey(Schema.Unknown), message: lenient(Schema.String) }),
)

const decodeErrorDetails = Schema.decodeUnknownOption(
  Schema.Struct({ type: lenient(Schema.String), message: lenient(Schema.String), code: lenient(Schema.String) }),
)

export type TimelineProjectionInput = {
  sessionMessages: SessionMessageInfo[]
  status: SessionStatus
  reasoningMode: ReasoningMode
  shellToolDefaultOpen?: boolean
  editToolDefaultOpen?: boolean
  timelineDetail?: TimelineDetail
  pendingInputIDs?: ReadonlySet<string>
  queuedCompactionIDs?: readonly string[]
  turnDiffs?: boolean
  previousRows?: TimelineRow.TimelineRow[]
}

export function createTimelineProjection(input: TimelineProjectionInput) {
  const sessionMessageByID = new Map(input.sessionMessages.map((message) => [message.id, message] as const))

  const projection = Timeline.constructSessionMessageRows(
    input.sessionMessages,
    input.reasoningMode !== "hidden",
    input.status,
    input.pendingInputIDs,
    input.shellToolDefaultOpen ?? false,
    input.editToolDefaultOpen ?? false,
    undefined,
    input.timelineDetail,
    input.queuedCompactionIDs,
    input.turnDiffs,
  )

  const rows = reuseTimelineRows(input.previousRows, projection.rows)
  const rowByKey = new Map(rows.map((row) => [TimelineRow.key(row), row] as const))
  const messageRowIndex = new Map<string, number>()
  const messageLastRowIndex = new Map<string, number>()
  const lastAssistantGroupKey = new Map<string, string>()

  rows.forEach((row, index) => {
    if (!messageRowIndex.has(row.userMessageID)) messageRowIndex.set(row.userMessageID, index)
    messageLastRowIndex.set(row.userMessageID, index)

    if (Predicate.isTagged(row, "AssistantPart")) lastAssistantGroupKey.set(row.userMessageID, row.group.key)
  })

  return {
    activeMessageID: projection.activeMessageID,
    turnPhaseByID: projection.turnPhaseByID,
    assistantMessagesByParent: indexAssistantMessages(input.sessionMessages),
    lastAssistantGroupKey,
    messageByID: sessionMessageByID,
    messageRowIndex,
    messageLastRowIndex,
    rowByKey,
    rows,
    sessionMessageByID,
    userContextByID: indexUserContext(input.sessionMessages),
  }
}

export function createReactiveTimelineProjection(input: {
  sessionMessages: Accessor<SessionMessageInfo[]>
  status: Accessor<SessionStatus>
  reasoningMode: Accessor<ReasoningMode>
  shellToolDefaultOpen?: Accessor<boolean>
  editToolDefaultOpen?: Accessor<boolean>
  timelineDetail?: Accessor<TimelineDetail>
  pendingInputIDs?: Accessor<ReadonlySet<string>>
  queuedCompactionIDs?: Accessor<readonly string[]>
  /** Summarize each finished turn's changed files after it. */
  turnDiffs?: Accessor<boolean>
  /** The server's `full_codemode` flag: without it, a script's changes neither show nor count. */
  scriptDiffs?: Accessor<boolean>
}) {
  const sessionMessageByID = createMemo(
    () => new Map(input.sessionMessages().map((message) => [message.id, message] as const)),
  )

  const userContextByID = createMemo(() => indexUserContext(input.sessionMessages()))
  const assistantMessagesByParent = createMemo(() => indexAssistantMessages(input.sessionMessages()))

  // Row structure depends on the empty/non-empty boundary, not each text delta.
  // Keep the original content objects so row renderers still read live text.
  const textParts = mapArray(
    messageParts(input.sessionMessages, (message) =>
      message.type === "assistant" ? message.content.filter((content) => content.type !== "tool") : [],
    ),
    (content) => {
      // A memo here went stale on every streamed delta, which marked the projection below pending; Solid then
      // re-checked each of its thousands of sources to find nothing changed. A signal set from a computation
      // notifies only when visibility actually flips.
      const [visible, setVisible] = createSignal(false)
      createComputed(() => setVisible(!!content.text.trim()))

      return [content, visible] as const
    },
  )

  const textVisible = createMemo(() => new Map<Content, Accessor<boolean>>(textParts()))
  const factOf = placeFacts(input.sessionMessages, input.scriptDiffs)

  const projection = createMemo(() =>
    Timeline.constructSessionMessageRows(
      input.sessionMessages(),
      input.reasoningMode() !== "hidden",
      input.status(),
      input.pendingInputIDs?.(),
      input.shellToolDefaultOpen?.() ?? false,
      input.editToolDefaultOpen?.() ?? false,
      (content, showReasoning, detail, placeOf) =>
        content.type === "tool"
          ? renderable(content, showReasoning, detail, placeOf)
          : (content.type === "text" || (detail ? detail.thinking.placement !== "hidden" : showReasoning)) &&
            textVisible().get(content)!(),
      input.timelineDetail?.(),
      input.queuedCompactionIDs?.(),
      input.turnDiffs?.(),
      factOf,
    ),
  )

  const activeMessageID = createMemo(() => projection().activeMessageID)

  // Rows read their turn's phase, so a recomputed projection that leaves every phase as it was notifies none of them.
  const turnPhaseByID = createMemo(() => projection().turnPhaseByID, undefined, {
    equals: (previous, next) =>
      previous.size === next.size &&
      [...next].every(([id, phase]) => {
        const prior = previous.get(id)

        return !!prior && sameTurnPhase(prior, phase)
      }),
  })

  const rows = createMemo((previous: TimelineRow.TimelineRow[] | undefined) =>
    reuseTimelineRows(previous, projection().rows),
  )

  const rowByKey = createMemo(() => new Map(rows().map((row) => [TimelineRow.key(row), row] as const)))

  const messageRowIndex = createMemo(() => {
    const result = new Map<string, number>()
    rows().forEach((row, index) => {
      if (result.has(row.userMessageID)) return
      result.set(row.userMessageID, index)
    })

    return result
  })

  const messageLastRowIndex = createMemo(() => {
    const result = new Map<string, number>()
    rows().forEach((row, index) => result.set(row.userMessageID, index))

    return result
  })

  const lastAssistantGroupKey = createMemo(() => {
    const result = new Map<string, string>()
    rows().forEach((row) => {
      if (Predicate.isTagged(row, "AssistantPart")) result.set(row.userMessageID, row.group.key)
    })

    return result
  })

  return {
    activeMessageID,
    turnPhaseByID,
    assistantMessagesByParent,
    lastAssistantGroupKey,
    messageByID: sessionMessageByID,
    messageRowIndex,
    messageLastRowIndex,
    rowByKey,
    rows,
    sessionMessageByID,
    userContextByID,
  }
}

export namespace Timeline {
  export function constructSessionMessageRows(
    messages: SessionMessageInfo[],
    showReasoning: boolean,
    status: SessionStatus,
    pendingInputIDs?: ReadonlySet<string>,
    shellToolDefaultOpen = false,
    editToolDefaultOpen = false,
    isRenderable = renderable,
    detail?: TimelineDetail,
    queuedCompactionIDs: readonly string[] = [],
    turnDiffs = false,
    factOf?: PlaceFactOf,
  ) {
    const placeOf = detail ? placer(detail, "current", factOf) : undefined

    const shows = (content: Content, showReasoning: boolean, detail?: TimelineDetail) =>
      isRenderable(content, showReasoning, detail, placeOf)

    type Turn = {
      id: string
      time: { created: number }
      user?: SessionMessageUser
      shell?: SessionMessageShell
      entries: Entry[]
    }

    const turns: Turn[] = []
    const turnByUserID = new Map<string, Turn>()
    const leading: Notice[] = []
    let current: Turn | undefined
    let openRun = 0
    // Everything since the last idle marker is one turn, including prompts steered in meanwhile.
    let execution: { opener: string; turn: Turn; files: Set<string> } | undefined

    messages.forEach((message) => {
      if (isNotice(message)) {
        if (current) current.entries.push({ type: "notice", message })

        if (!current) leading.push(message)

        return
      }

      if (message.type === "shell") {
        const turn: Turn = { id: message.id, time: message.time, shell: message, entries: [] }
        turns.push(turn)
        current = turn

        return
      }

      if (message.type === "user") {
        if (turnByUserID.has(message.id)) return
        const turn: Turn = { id: message.id, time: message.time, user: message, entries: [] }
        turns.push(turn)
        turnByUserID.set(message.id, turn)
        current = turn

        // Undelivered input has not joined the turn yet.
        if (!pendingInputIDs?.has(message.id))
          execution = { opener: execution?.opener ?? message.id, turn, files: execution?.files ?? new Set() }

        return
      }

      if (message.type === "idle") {
        appendIdle(message)
        openRun++

        // The summary follows the turn's last prompt, after any failure the marker reports.
        // Sorted like the diff route's git order, so the list keeps its order when the diffs arrive.
        if (turnDiffs && execution?.files.size)
          execution.turn.entries.push({
            type: "diff",
            message,
            from: execution.opener,
            files: [...execution.files].sort(),
          })
        execution = undefined

        return
      }

      if (message.type !== "assistant") return
      message.snapshot?.files?.forEach((file) => execution?.files.add(file))
      const existing = current?.user ? current : undefined

      if (existing?.user) {
        existing.entries.push({ type: "assistant", message, run: openRun })
        current = existing

        return
      }

      if (current && !current.user && !current.shell) {
        current.entries.push({ type: "assistant", message, run: openRun })

        return
      }

      const turn: Turn = { id: message.id, time: message.time, entries: [{ type: "assistant", message, run: openRun }] }
      turns.push(turn)
      current = turn
    })

    function appendIdle(message: SessionMessageIdle) {
      if (!isFailedIdle(message)) return
      const last = current?.entries.at(-1)

      if (
        last?.type === "notice" &&
        last.message.type === "compaction" &&
        last.message.status === "failed" &&
        !isInterruptedError(last.message.error)
      )
        return

      const lastStep = current?.entries.findLast((entry) => entry.type === "assistant" || entry.type === "idle")

      if (lastStep?.type === "assistant" && lastStep.message.error && !isInterruptedError(lastStep.message.error))
        return

      if (current && !current.shell) {
        current.entries.push({ type: "idle", message })

        return
      }

      const turn: Turn = { id: message.id, time: message.time, entries: [{ type: "idle", message }] }
      turns.push(turn)
      current = turn
    }

    const activeMessageID =
      turns.findLast((turn) => !pendingInputIDs?.has(turn.id) || turn.entries.some((entry) => entry.type === "idle"))
        ?.id ?? turns.at(-1)?.id

    const placement = detail ? detail.thinking.placement : showReasoning ? "separate" : "hidden"

    const turnPhaseByID = new Map(
      turns.map((turn) => [turn.id, turnPhase(turn.entries, turn.id === activeMessageID, status, placement)] as const),
    )

    const phaseOf = (turn: Turn) => turnPhaseByID.get(turn.id) ?? IDLE_TURN_PHASE

    const commentary = new Set(
      detail && detail.commentary.placement !== "separate"
        ? turns.flatMap((turn) =>
            turnCommentary(
              turn.entries.filter((entry) => entry.type === "assistant"),
              openRun,
              viewTurnPhase(phaseOf(turn)).settled,
              (content) => shows(content, showReasoning, detail),
            ),
          )
        : [],
    )

    const visible = (content: Content, showReasoning: boolean, detail?: TimelineDetail) =>
      !(placeOf && commentary.has(content) && placeOf(content, true).placement === "hidden") &&
      shows(content, showReasoning, detail)

    const visibleNotice = (message: Notice) => !detail || placeNotice(message, detail, "current") !== "hidden"

    const visibleTurns = detail
      ? turns.filter((turn) => {
          if (turn.user) return true

          if (turn.shell && (detail.shell.placement !== "hidden" || shellFailed(turn.shell))) return true

          return turn.entries.some((entry) =>
            entry.type === "notice"
              ? visibleNotice(entry.message)
              : entry.type === "idle" ||
                entry.type === "diff" ||
                !!entry.message.error ||
                !!entry.message.retry ||
                entry.message.content.some((content) => visible(content, showReasoning, detail)),
          )
        })
      : turns

    const rows: TimelineRow.TimelineRow[] = [
      ...leading.flatMap((message) =>
        visibleNotice(message)
          ? [new TimelineRow.Notice({ userMessageID: turns[0]?.id ?? message.id, messageID: message.id })]
          : [],
      ),
      ...visibleTurns.flatMap((turn, index) => {
        if (turn.shell)
          return [
            ...(index > 0 ? [new TimelineRow.TurnGap({ userMessageID: turn.id })] : []),
            ...(!detail || detail.shell.placement !== "hidden" || shellFailed(turn.shell)
              ? [new TimelineRow.Shell({ userMessageID: turn.id, messageID: turn.shell.id })]
              : []),
            ...turn.entries.flatMap((entry) =>
              entry.type === "notice" && visibleNotice(entry.message)
                ? [new TimelineRow.Notice({ userMessageID: turn.id, messageID: entry.message.id })]
                : [],
            ),
          ]

        return constructMessageRows(
          turn.user,
          turn.id,
          turn.entries,
          index,
          showReasoning,
          phaseOf(turn),
          shellToolDefaultOpen,
          editToolDefaultOpen,
          visible,
          detail,
          commentary,
          placeOf,
          factOf,
        )
      }),
    ]

    // Like the TUI, a queued compaction waits after the active turn and ahead of every undelivered input:
    // steers, which own turns, and synthetic notices, which ride at the end of the active one.
    const pendingAt = rows.findIndex(
      (row) =>
        pendingInputIDs?.has(row.userMessageID) ||
        (Predicate.isTagged(row, "Notice") && pendingInputIDs?.has(row.messageID)),
    )

    rows.splice(
      pendingAt < 0 ? rows.length : pendingAt,
      0,
      // Live status ends the work the model has seen, so it stays above everything still waiting for delivery.
      ...(status.type !== "idle" && activeMessageID && (pendingAt >= 0 || queuedCompactionIDs.length > 0)
        ? [new TimelineRow.Activity({ userMessageID: activeMessageID })]
        : []),
      ...queuedCompactionIDs.map(
        (inboxID) => new TimelineRow.CompactionQueued({ userMessageID: activeMessageID ?? inboxID, inboxID }),
      ),
    )

    return {
      activeMessageID,
      turnPhaseByID,
      rows: spaceUnderReports(
        new Set(messages.flatMap((message) => (message.type === "synthetic" ? [message.id] : []))),
        detail
          ? groupMessages(
              rows,
              detail,
              new Set(
                messages.flatMap((message) =>
                  message.type === "compaction" ||
                  message.type === "model-switched" ||
                  message.type === "location-switched" ||
                  (message.type === "synthetic" && placeNotice(message, detail, "current") === "separate")
                    ? [message.id]
                    : [],
                ),
              ),
              shellCompletionGrouper(messages, Timeline.resolveContent),
            )
          : rows,
      ),
    }
  }

  export function constructMessageRows(
    userMessage: SessionMessageUser | undefined,
    turnID: string,
    entries: Entry[],
    index: number,
    showReasoning: boolean,
    phase: TurnPhase,
    shellToolDefaultOpen = false,
    editToolDefaultOpen = false,
    isRenderable = renderable,
    detail?: TimelineDetail,
    commentary: ReadonlySet<Content> = new Set(),
    placeOf = detail ? placer(detail, "current") : undefined,
    factOf?: PlaceFactOf,
  ) {
    const rows: TimelineRow.TimelineRow[] = []
    const assistantMessages = entries.flatMap((entry) => (entry.type === "assistant" ? [entry.message] : []))
    const lastAssistant = assistantMessages.at(-1)
    const lastStep = entries.findLast((entry) => entry.type === "assistant" || entry.type === "idle")
    const previousUserMessage = index > 0
    const compaction = entries.some((entry) => entry.type === "notice" && entry.message.type === "compaction")
    const view = viewTurnPhase(phase)
    const thinking = view.separateThinkingRef

    if (previousUserMessage) rows.push(new TimelineRow.TurnGap({ userMessageID: turnID }))

    if (userMessage) rows.push(new TimelineRow.UserMessage({ userMessageID: turnID }))

    let assistantGroupIndex = 0
    let previousAssistantTool = false

    // An assistant message can produce several rows because its content parts are
    // rendered separately. Notices end a segment so none of those rows cross it.
    const appendAssistantSegment = (messages: SessionMessageAssistant[]) => {
      const refs = messages.flatMap((message, messageIndex) =>
        contentEntries(message).flatMap((entry) => [
          ...(isRenderable(entry.content, showReasoning, detail) &&
          !(thinking?.messageID === message.id && thinking.partID === entry.id)
            ? [{ messageID: message.id, messageIndex, partID: entry.id, content: entry.content, script: false }]
            : []),
          // A script's changes follow it, placed by the Edits setting even where the script itself hides.
          ...scriptChangeItems(message.id, messageIndex, entry.content, detail, factOf),
        ]),
      )

      const interruptedAt = messages.findIndex((message) => isInterruptedError(message.error))
      const before = interruptedAt < 0 ? refs : refs.filter((ref) => ref.messageIndex <= interruptedAt)
      const after = interruptedAt < 0 ? [] : refs.filter((ref) => ref.messageIndex > interruptedAt)

      const appendGroups = (items: typeof refs) => {
        let offset = 0
        groupContent(items, shellToolDefaultOpen, editToolDefaultOpen, commentary, detail, placeOf).forEach((group) => {
          const tool = group.type !== "part" || items[offset]?.content.type !== "text"
          offset += group.type === "part" ? 1 : group.refs.length
          rows.push(
            new TimelineRow.AssistantPart({
              userMessageID: turnID,
              group,
              previousAssistantPart: assistantGroupIndex > 0,
              spacing: assistantGroupIndex > 0 ? (previousAssistantTool && tool ? "tool" : "content") : undefined,
            }),
          )
          assistantGroupIndex += 1
          previousAssistantTool = tool
        })
      }

      appendGroups(before)

      if (interruptedAt >= 0) {
        if (!compaction && detail?.notices.placement !== "hidden")
          rows.push(new TimelineRow.TurnDivider({ userMessageID: turnID }))
        appendGroups(after)
      }

      if (messages.at(-1) !== lastAssistant) return

      // The live reasoning row closes its own step, so notices that arrive meanwhile follow it.
      if (thinking) rows.push(new TimelineRow.Thinking({ userMessageID: turnID, ref: thinking }))

      if (lastStep?.type !== "assistant") return

      if (view.retry)
        rows.push(
          new TimelineRow.Retry({
            userMessageID: turnID,
            attempt: view.retry.attempt,
            message: view.retry.message,
            next: view.retry.next,
          }),
        )

      if (view.error) rows.push(new TimelineRow.Error({ userMessageID: turnID, ...view.error }))
    }

    let assistantSegment: SessionMessageAssistant[] = []
    entries.forEach((entry) => {
      switch (entry.type) {
        case "assistant":
          assistantSegment.push(entry.message)

          return
        case "idle":
          appendAssistantSegment(assistantSegment)
          assistantSegment = []

          if (entry === lastStep && view.error)
            rows.push(new TimelineRow.Error({ userMessageID: turnID, ...view.error }))

          return
        case "diff":
          appendAssistantSegment(assistantSegment)
          assistantSegment = []
          rows.push(
            new TimelineRow.TurnDiff({
              userMessageID: turnID,
              messageID: entry.message.id,
              from: entry.from,
              files: entry.files,
            }),
          )

          return
        case "notice":
          if (detail && placeNotice(entry.message, detail, "current") === "hidden") return
          appendAssistantSegment(assistantSegment)
          assistantSegment = []
          rows.push(new TimelineRow.Notice({ userMessageID: turnID, messageID: entry.message.id }))
      }
    })
    appendAssistantSegment(assistantSegment)

    return rows
  }

  export function resolveContent(message: SessionMessageInfo | undefined, partID: string): Content | undefined {
    if (message?.type !== "assistant") return undefined
    const ordinals = { text: 0, reasoning: 0 }

    for (const content of message.content) {
      const id = content.type === "tool" ? content.id : `${message.id}:${content.type}:${ordinals[content.type]++}`

      if (id === partID) return content
    }
  }

  export function contentEntries(message: SessionMessageAssistant) {
    const ordinals = { text: 0, reasoning: 0 }

    return message.content.map((content) => ({
      id: content.type === "tool" ? content.id : `${message.id}:${content.type}:${ordinals[content.type]++}`,
      content,
    }))
  }
}

const MAX_RETRY_AFTER_MS = 45 * 86_400_000

function usageLimit(
  message: Pick<SessionMessageAssistant, "error"> & { time: { created: number; completed?: number } },
) {
  const type = message.error?.type

  if (type !== "provider.free-limit" && type !== "provider.go-limit") return {}

  const kind = type === "provider.go-limit" ? ("go-limit" as const) : ("free-limit" as const)
  const delay = message.error?.retryAfterMs
  const base = message.time.completed ?? message.time.created

  if (
    delay === undefined ||
    !Number.isFinite(delay) ||
    delay < 0 ||
    delay > MAX_RETRY_AFTER_MS ||
    !Number.isFinite(base) ||
    Number.isNaN(new Date(base + delay).getTime())
  )
    return { kind }

  return { kind, resetAt: base + delay }
}

// OpenCode Console says when the budget resets in its refusal's metadata, which every protocol's envelope names `resetsAt`.
function budgetLimit(message: Pick<SessionMessageAssistant, "error">) {
  const type = message.error?.type

  if (type !== "provider.budget-limit" && type !== "provider.model-budget-limit") return {}
  const kind = type === "provider.budget-limit" ? ("budget-limit" as const) : ("model-budget-limit" as const)
  const at = Date.parse(/"resetsAt"\s*:\s*"([^"]+)"/.exec(message.error?.response?.body ?? "")?.[1] ?? "")

  if (Number.isNaN(at)) return { kind }

  return { kind, resetAt: at }
}

// Each step replaces the phase the steps before it left, so the turn ends in the phase of its last step.
function turnPhase(entries: Entry[], active: boolean, status: SessionStatus, placement: TurnThinkingPlacement) {
  return entries.reduce(
    (phase, entry) => {
      if (entry.type === "idle")
        return transitionTurnPhase(phase, { type: "idle.failed", error: errorInfo(entry.message) })

      if (entry.type !== "assistant") return phase

      return transitionTurnPhase(phase, stepEvent(entry.message, active, status, placement))
    },
    transitionTurnPhase(IDLE_TURN_PHASE, { type: "started", live: active && status.type !== "idle" }),
  )
}

function stepEvent(
  message: SessionMessageAssistant,
  active: boolean,
  status: SessionStatus,
  placement: TurnThinkingPlacement,
): TurnPhaseEvent {
  const completed = message.time.completed !== undefined
  const last = !completed && active ? Timeline.contentEntries(message).at(-1) : undefined

  return {
    type: "step",
    active,
    session: status.type,
    completed,
    reasoning:
      last?.content.type === "reasoning" && last.content.time?.completed === undefined
        ? { ref: { messageID: message.id, partID: last.id }, placement }
        : undefined,
    retry: message.retry
      ? { attempt: message.retry.attempt, message: message.retry.error.message, next: message.retry.at }
      : undefined,
    error: !message.error
      ? undefined
      : isInterruptedError(message.error)
        ? { interrupted: true }
        : { interrupted: false, info: errorInfo(message) },
  }
}

function errorInfo(message: Parameters<typeof usageLimit>[0]): TurnErrorInfo {
  return {
    text: unwrapErrorMessage(message.error?.message ?? ""),
    ...usageLimit(message),
    ...budgetLimit(message),
    ...goAccess(message),
  }
}

function isFailedIdle(message: SessionMessageInfo): message is FailedIdle {
  return message.type === "idle" && message.outcome === "failed" && !!message.error
}

function shellFailed(message: SessionMessageShell) {
  return (
    message.status === "timeout" || (message.status === "exited" && message.exit !== undefined && message.exit !== 0)
  )
}

// A row under a report (a synthetic notice, such as a subagent or a background script finishing) stands one step below
// it, as under another row of activity. Dividers and other notices keep their own room. This holds wherever the report
// sits (inside a turn, or above the first turn of a page that starts mid-turn), so the row keeps its gap when older
// history loads above the report.
function spaceUnderReports(reports: ReadonlySet<string>, rows: TimelineRow.TimelineRow[]) {
  return rows.map((row, index) => {
    const above = rows[index - 1]

    return Predicate.isTagged(row, "AssistantPart") &&
      !row.spacing &&
      Predicate.isTagged(above, "Notice") &&
      reports.has(above.messageID)
      ? new TimelineRow.AssistantPart({ ...row, spacing: "content" })
      : row
  })
}

/** A completion joins only the adjacent activity group that started its shell, within one run. */
export function shellCompletionGrouper(
  messages: SessionMessageInfo[],
  resolve: (message: SessionMessageInfo | undefined, partID: string) => Content | undefined,
) {
  let run = 0

  const byID = new Map(
    messages.map((message) => {
      if (message.type === "idle") run++

      return [message.id, { message, run }] as const
    }),
  )

  return (previous: TimelineRow.TimelineRow | undefined, row: TimelineRow.TimelineRow) => {
    if (!Predicate.isTagged(row, "Notice") || !Predicate.isTagged(previous, "AssistantPart")) return

    if (previous.group.type !== "context" || previous.userMessageID !== row.userMessageID) return
    const entry = byID.get(row.messageID)

    if (!entry) return
    const notice = entry.message

    if (notice.type !== "synthetic" || notice.metadata?.source !== "shell" || timelineNoticeRequired(notice)) return
    const shellID = notice.metadata.shellID

    if (!Predicate.isString(shellID) || !shellID) return

    const match = previous.group.refs.some((ref) => {
      const origin = byID.get(ref.messageID)

      if (origin?.run !== entry.run) return false
      const part = resolve(origin.message, ref.partID)

      return part?.type === "tool" && toolName(part.name) === "shell" && currentToolMetadata(part).shellID === shellID
    })

    if (!match) return

    return new TimelineRow.AssistantPart({
      ...previous,
      group: { ...previous.group, refs: [...previous.group.refs, { messageID: row.messageID, partID: row.messageID }] },
    })
  }
}

function groupMessages(
  rows: TimelineRow.TimelineRow[],
  detail: TimelineDetail,
  separate: ReadonlySet<string>,
  groupShellCompletion: ReturnType<typeof shellCompletionGrouper>,
) {
  return rows.reduce<TimelineRow.TimelineRow[]>((result, row) => {
    const previous = result.at(-1)
    const shellGroup = groupShellCompletion(previous, row)

    if (shellGroup) {
      result[result.length - 1] = shellGroup

      return result
    }

    // Live status renders nothing while other feedback shows, so a group below it spaces from the content above it.
    const above = Predicate.isTagged(previous, "Activity") ? result.at(-2) : previous

    const current =
      ((Predicate.isTagged(row, "Notice") && detail.notices.placement === "grouped") ||
        (Predicate.isTagged(row, "Shell") && detail.shell.placement === "grouped")) &&
      !separate.has(row.messageID)
        ? new TimelineRow.AssistantPart({
            userMessageID: row.userMessageID,
            previousAssistantPart: Predicate.isTagged(above, "AssistantPart"),
            spacing:
              Predicate.isTagged(above, "AssistantPart") || Predicate.isTagged(above, "Error") ? "tool" : undefined,
            group: {
              type: "context",
              key: `message:${row.messageID}`,
              refs: [{ messageID: row.messageID, partID: row.messageID }],
            },
          })
        : row

    if (
      Predicate.isTagged(previous, "AssistantPart") &&
      previous.group.type === "context" &&
      Predicate.isTagged(current, "AssistantPart") &&
      current.group.type === "context" &&
      previous.userMessageID === current.userMessageID
    ) {
      result[result.length - 1] = new TimelineRow.AssistantPart({
        ...previous,
        group: { ...previous.group, refs: [...previous.group.refs, ...current.group.refs] },
      })

      return result
    }

    result.push(current)

    return result
  }, [])
}

export function reuseTimelineRows(previous: TimelineRow.TimelineRow[] | undefined, rows: TimelineRow.TimelineRow[]) {
  if (!previous?.length) return rows
  const byKey = new Map(previous.map((row) => [TimelineRow.key(row), row] as const))
  const groupByPart = new Map<string, PriorGroup>()
  previous.forEach((row, index) => {
    if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return
    row.group.refs.forEach((ref) => groupByPart.set(groupPartKey(ref), { index, row }))
  })
  const reserved = new Map<string, number>()
  rows.forEach((row, index) => {
    if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return
    const key = TimelineRow.key(row)

    if (byKey.has(key) && !reserved.has(key)) reserved.set(key, index)
  })
  const claimed = new Set<string>()

  const next = rows.map((input, index) => {
    const row = stabilizeGroupKey(groupByPart, reserved, input, index, claimed)
    const existing = byKey.get(TimelineRow.key(row))

    if (!existing) return row

    return TimelineRow.equals(existing, row) ? existing : row
  })

  if (previous.length === next.length && previous.every((row, index) => row === next[index])) return previous

  return next
}

type UserSelection = { agent: string; model: ModelRef }

/** The agent and model a user message's metadata names, when it names them. */
function localSelection(message: SessionMessageUser): Partial<UserSelection> {
  const localModel = Option.getOrUndefined(decodeLocalModel(message.metadata))?.model
  const localModelID = localModel?.id ?? localModel?.modelID

  return {
    agent: Option.getOrUndefined(decodeLocalAgent(message.metadata))?.agent,
    model:
      localModel && localModelID
        ? { id: localModelID, providerID: localModel.providerID, variant: localModel.variant }
        : undefined,
  }
}

function indexUserContext(messages: SessionMessageInfo[]) {
  const result = new Map<string, UserSelection>()
  let agent = ""
  let model: ModelRef = { id: "", providerID: "" }
  let userID: string | undefined

  messages.forEach((message) => {
    if (message.type === "agent-switched") agent = message.agent

    if (message.type === "model-switched") model = message.model

    if (message.type === "user") {
      userID = message.id
      const local = localSelection(message)
      result.set(message.id, { agent: local.agent ?? agent, model: local.model ?? model })
    }

    if (message.type === "shell") userID = undefined

    if (message.type !== "assistant") return
    agent = message.agent
    model = message.model

    if (userID) result.set(userID, { agent, model })
  })

  return result
}

function indexAssistantMessages(messages: SessionMessageInfo[]) {
  const result = new Map<string, SessionMessageAssistant[]>()
  let userID: string | undefined

  messages.forEach((message) => {
    if (message.type === "user") userID = message.id

    if (message.type === "shell") userID = undefined

    if (message.type !== "assistant") return

    if (!userID) userID = message.id
    const existing = result.get(userID)

    if (existing) {
      existing.push(message)

      return
    }

    result.set(userID, [message])
  })

  return result
}

function stabilizeGroupKey(
  groupByPart: Map<string, PriorGroup>,
  reserved: Map<string, number>,
  row: TimelineRow.TimelineRow,
  rowIndex: number,
  claimed: Set<string>,
) {
  if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return row

  const existing = row.group.refs.reduce<PriorGroup | undefined>((result, ref) => {
    const candidate = groupByPart.get(groupPartKey(ref))

    if (!candidate) return result
    const key = TimelineRow.key(candidate.row)

    if (claimed.has(key)) return result
    const owner = reserved.get(key)

    if (owner !== undefined && owner !== rowIndex) return result

    return !result || candidate.index < result.index ? candidate : result
  }, undefined)

  if (!existing) return row
  const key = TimelineRow.key(existing.row)
  claimed.add(key)

  if (row.group.key === existing.row.group.key) return row

  return new TimelineRow.AssistantPart({
    userMessageID: row.userMessageID,
    previousAssistantPart: row.previousAssistantPart,
    spacing: row.spacing,
    group: { ...row.group, key: existing.row.group.key },
  })
}

// Part refs are globally unique; keying by the turn would break reuse when a
// page-boundary turn regroups under its real user message after a history prepend.
function groupPartKey(ref: PartRef) {
  return `${ref.messageID}:${ref.partID}`
}

function renderable(
  content: Content,
  showReasoning: boolean,
  detail?: TimelineDetail,
  placeOf?: (content: Content) => Place,
) {
  if (content.type === "text") return !!content.text.trim()

  if (content.type === "reasoning")
    return (detail ? detail.thinking.placement !== "hidden" : showReasoning) && !!content.text.trim()

  if (detail) return (placeOf?.(content) ?? placeContent(content, detail, "current")).placement !== "hidden"

  if (content.name === "todowrite") return false

  if (content.name === "request_secret") return true

  if (content.name === "question") return content.state.status !== "streaming" && content.state.status !== "running"

  return true
}

function groupContent(
  items: { messageID: string; partID: string; content: Content; script?: boolean }[],
  shellToolDefaultOpen: boolean,
  editToolDefaultOpen: boolean,
  commentary: ReadonlySet<Content>,
  detail?: TimelineDetail,
  placeOf?: (content: Content, commentary?: boolean) => Place,
): PartGroup[] {
  const groups: PartGroup[] = []
  let adjacent: { type: "context" | "file" | "read"; refs: PartRef[]; tools: boolean } | undefined

  const flush = () => {
    const current = adjacent
    const first = current?.refs[0]

    if (!first) return

    if (!current.tools && !detail) {
      groups.push(
        ...current.refs.map((ref) => ({ type: "part" as const, key: `part:${ref.messageID}:${ref.partID}`, ref })),
      )
      adjacent = undefined

      return
    }

    groups.push({
      type: current.type,
      key:
        current.type !== "context"
          ? `part:${first.messageID}:${first.partID}`
          : `context:${first.messageID}:${first.partID}`,
      refs: current.refs,
    })
    adjacent = undefined
  }

  const placed =
    placeOf && detail
      ? items.map((item) =>
          item.script ? placeScriptChange(detail) : placeOf(item.content, commentary.has(item.content)),
        )
      : undefined

  items.forEach((item, index) => {
    const group = placed?.[index]?.group

    const type = placed
      ? group === "context" || group === "read" || group === "file"
        ? group
        : undefined
      : contentGroupType(
          item.content,
          shellToolDefaultOpen,
          editToolDefaultOpen,
          adjacent?.type === "context" && adjacent.tools,
          commentary,
        )

    if (type) {
      if (adjacent?.type !== type) flush()
      adjacent ??= { type, refs: [], tools: false }
      adjacent.tools ||= item.content.type === "tool"
      adjacent.refs.push({ messageID: item.messageID, partID: item.partID })

      return
    }

    flush()
    groups.push({
      type: "part",
      key: `part:${item.messageID}:${item.partID}`,
      ref: { messageID: item.messageID, partID: item.partID },
    })
  })
  flush()

  return groups
}

// Without a detail setting, as in pages and embeds, groups follow the older shell and edit toggles.
function contentGroupType(
  content: Content,
  shellExpanded: boolean,
  editExpanded: boolean,
  hasContextGroup: boolean,
  commentary: ReadonlySet<Content>,
) {
  if (content.type === "tool") return toolGroupType(content, shellExpanded, editExpanded, hasContextGroup)

  if (content.type === "text") return commentary.has(content) ? "context" : undefined

  return "context"
}

function toolGroupType(
  content: Extract<Content, { type: "tool" }>,
  shellExpanded: boolean,
  editExpanded: boolean,
  hasContextGroup: boolean,
) {
  if (content.name === "request_secret" || content.name === "question" || currentToolHasLoadedFiles(content))
    return undefined

  if (content.state.status === "error") {
    if ((content.name === "shell" || content.name === "execute") && shellExpanded) return undefined

    if ((content.name === "edit" || content.name === "write" || content.name === "patch") && editExpanded)
      return undefined

    return "context"
  }

  if (
    !hasContextGroup &&
    (content.state.status !== "completed" ||
      ("metadata" in content.state && content.state.metadata?.status === "running")) &&
    (content.name === "shell" || content.name === "execute" || content.name === "subagent")
  )
    return undefined

  if (currentContentDefaultOpen(content, shellExpanded, editExpanded) !== true) return "context"

  if (content.name === "patch" || content.name === "edit" || content.name === "write") return "file"

  return undefined
}

export function reasoningHeading(text: string): string | undefined {
  const markdown = text.replace(/\r\n?/g, "\n")
  const html = lastHeading(markdown, /<h[1-6][^>]*>([\s\S]*?)<\/h[1-6]>/gi, (value) => value.replace(/<[^>]+>/g, " "))
  const atx = lastHeading(markdown, /^\s{0,3}#{1,6}[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/gm)
  const setext = lastHeading(markdown, /^([^\n]+)\n(?:=+|-+)\s*$/gm)
  const strong = lastHeading(markdown, /^\s*(?:\*\*((?:(?!\*\*).)+)\*\*|__((?:(?!__).)+)__)\s*$/gm)

  const latest = [html, atx, strong].reduce<HeadingMatch | undefined>(
    (best, current) => (!best || (current && current.index >= best.index) ? current : best),
    undefined,
  )

  return (latest ?? setext)?.value
}

type HeadingMatch = { index: number; value: string }

function lastHeading(
  markdown: string,
  pattern: RegExp,
  transform?: (value: string) => string,
): HeadingMatch | undefined {
  return Array.from(markdown.matchAll(pattern)).reduce<HeadingMatch | undefined>((best, match) => {
    const raw = match[1] ?? match[2] ?? ""
    const value = cleanHeading(transform ? transform(raw) : raw)

    return value ? { index: match.index, value } : best
  }, undefined)
}

function cleanHeading(value: string) {
  return value
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/[*_~]+/g, "")
    .trim()
}

export function unwrapErrorMessage(message: string) {
  const text = message.replace(/^Error:\s*/, "").trim()
  const parse = (value: string) => Option.getOrUndefined(decodeJson(value))

  // A JSON string that itself holds JSON is unwrapped once.
  const read = (value: string) => {
    const first = parse(value)

    return Option.match(decodeString(first), { onNone: () => first, onSome: (inner) => parse(inner.trim()) })
  }

  const whole = read(text)
  const start = text.indexOf("{")
  const end = text.lastIndexOf("}")
  const json = whole === undefined && start !== -1 && end > start ? read(text.slice(start, end + 1)) : whole
  const envelope = Option.getOrUndefined(decodeErrorEnvelope(json))

  if (!envelope) return message
  const error = Option.getOrUndefined(decodeErrorDetails(envelope.error))

  if (error?.type && error.message) return `${error.type}: ${error.message}`

  if (error?.message) return error.message

  if (error?.type) return error.type

  if (error?.code) return error.code

  if (envelope.message) return envelope.message

  return Option.getOrUndefined(decodeString(envelope.error)) || message
}

function isNotice(message: SessionMessageInfo): message is Notice {
  if (message.type === "user" || message.type === "assistant" || message.type === "shell" || message.type === "idle")
    return false

  if (message.type !== "synthetic") return true

  return !!message.description?.trim() || timelineNoticeRequired(message)
}

/**
 * The picked parts of every message, in order. A message is read again only when it changes, so a history page that
 * lands reads its own messages and not the loaded transcript.
 */
function messageParts<Part>(
  messages: Accessor<SessionMessageInfo[]>,
  pick: (message: SessionMessageInfo) => Part[],
): Accessor<Part[]> {
  const each = mapArray(messages, (message) => createMemo(() => pick(message)))

  return createMemo(() => each().flatMap((parts) => parts()))
}

/**
 * Reads what placing each call needs through a signal per call. Streamed input and progress reports change a call many
 * times a second without moving it, and a signal notifies the rows only when what they read of it changes.
 */
export function placeFacts(
  messages: Accessor<SessionMessageInfo[]>,
  /** The server's `full_codemode` flag: without it, a script places no changes. */
  scriptDiffs: Accessor<boolean> = () => true,
): PlaceFactOf {
  const parts = mapArray(
    messageParts(messages, (message) =>
      message.type === "assistant" ? message.content.filter((content): content is Tool => content.type === "tool") : [],
    ),
    (tool) => {
      const [fact, setFact] = createSignal(
        untrack(() => placeFactOf(tool, tool.id, scriptDiffs())),
        { equals: samePlaceFact },
      )

      createComputed(() => setFact(placeFactOf(tool, tool.id, scriptDiffs())))

      // The signal only says when the fact changes, one computation after the write that changed it, so the value
      // comes from the part itself.
      return [tool, () => (fact(), untrack(() => placeFactOf(tool, tool.id, scriptDiffs())))] as const
    },
  )

  const byTool = createMemo(() => new Map<Tool, Accessor<PlaceFact>>(parts()))

  return (tool) => byTool().get(tool)?.() ?? placeFactOf(tool, tool.id, scriptDiffs())
}

const placeFactKeys = [
  "name",
  "tool",
  "mode",
  "status",
  "failed",
  "stopped",
  "called",
  "groupedRead",
  "background",
  "changes",
] as const

function samePlaceFact(previous: PlaceFact, next: PlaceFact) {
  return placeFactKeys.every((key) => previous[key] === next[key])
}
