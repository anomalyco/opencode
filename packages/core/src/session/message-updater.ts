import { castDraft, produce, type WritableDraft } from "immer"
import { absurd, DateTime, Effect, Schema } from "effect"
import { SessionEvent } from "./event.js"
import { availabilityPreferredModelKey, SessionMessage } from "./message.js"

export interface Adapter {
  readonly getAgent: () => Effect.Effect<SessionMessage.AgentSelected["agent"] | undefined>
  readonly getModel: () => Effect.Effect<SessionMessage.ModelSelected["model"] | undefined>
  readonly getLocation: () => Effect.Effect<SessionMessage.LocationSwitched["previous"]>
  readonly getCurrentAssistant: () => Effect.Effect<SessionMessage.Assistant | undefined>
  readonly getLatestAssistant: () => Effect.Effect<SessionMessage.Assistant | undefined>
  readonly getAssistant: (messageID: SessionMessage.ID) => Effect.Effect<SessionMessage.Assistant | undefined>
  readonly getShell: (shellID: SessionMessage.Shell["shellID"]) => Effect.Effect<SessionMessage.Shell | undefined>
  readonly getCompaction: () => Effect.Effect<SessionMessage.Compaction | undefined>
  readonly updateAssistant: (assistant: SessionMessage.Assistant) => Effect.Effect<void>
  readonly appendAssistantPart: (
    messageID: SessionMessage.ID,
    part: SessionMessage.AssistantContent,
  ) => Effect.Effect<void>
  readonly updateAssistantPart: <T extends SessionMessage.AssistantContent["type"]>(
    messageID: SessionMessage.ID,
    match: {
      readonly type: T
      readonly callID?: string
      readonly incompleteReasoning?: boolean
    },
    recipe: (draft: WritableDraft<Extract<SessionMessage.AssistantContent, { readonly type: T }>>) => void,
  ) => Effect.Effect<void>
  readonly replaceAssistantParts: (
    messageID: SessionMessage.ID,
    parts: ReadonlyArray<SessionMessage.AssistantContent>,
  ) => Effect.Effect<void>
  readonly updateShell: (shell: SessionMessage.Shell) => Effect.Effect<void>
  readonly updateCompaction: (compaction: SessionMessage.Compaction) => Effect.Effect<void>
  readonly appendMessage: (message: SessionMessage.Info) => Effect.Effect<void>
}

type DraftAssistant = WritableDraft<SessionMessage.Assistant>

const decodeAssistantContent = Schema.decodeUnknownSync(Schema.Array(SessionMessage.AssistantContent))

const settleAssistant = (draft: DraftAssistant, completed: DateTime.Utc, error?: SessionMessage.Idle["error"]) => {
  if (draft.time.completed !== undefined) return
  draft.retry = undefined
  draft.time.completed = completed
  draft.finish ??= "error"
  draft.error ??= error ?? { type: "aborted", message: "Step interrupted" }
}

const projectTerminalSnapshot = (draft: DraftAssistant, event: SessionEvent.Step.Ended | SessionEvent.Step.Failed) => {
  if (event.data.snapshot || event.data.files)
    draft.snapshot = {
      ...draft.snapshot,
      end: event.data.snapshot,
      files: event.data.files ? Array.from(event.data.files) : undefined,
    }
}

export function update(adapter: Adapter, event: SessionEvent.DurableEvent): Effect.Effect<void> {
  const created = DateTime.makeUnsafe(event.created)

  const updateOwnedAssistant = (messageID: SessionMessage.ID, recipe: (draft: DraftAssistant) => void) =>
    Effect.gen(function* () {
      const assistant = yield* adapter.getAssistant(messageID)
      if (!assistant) return
      yield* adapter.updateAssistant(produce(assistant, recipe))
    })

  const clearCurrentRetry = Effect.gen(function* () {
    const assistant = yield* adapter.getLatestAssistant()
    if (!assistant?.retry) return
    yield* adapter.updateAssistant(
      produce(assistant, (draft) => {
        draft.retry = undefined
      }),
    )
  })

  const idle = (outcome: SessionMessage.Idle["outcome"], error?: SessionMessage.Idle["error"]) =>
    Effect.gen(function* () {
      const assistant = yield* adapter.getCurrentAssistant()
      if (assistant)
        yield* adapter.updateAssistant(produce(assistant, (draft) => settleAssistant(draft, created, error)))
      // A failed stream can project retry state onto an assistant that already completed.
      yield* clearCurrentRetry
      yield* adapter.appendMessage(
        SessionMessage.Idle.make({
          id: SessionMessage.ID.fromEvent(event.id),
          type: "idle",
          outcome,
          error,
          metadata: event.metadata,
          time: { created },
        }),
      )
    })

  switch (event.type) {
    case "session.message.content.updated":
      return adapter.replaceAssistantParts(event.data.messageID, decodeAssistantContent(event.data.content))
    case "session.agent.selected":
      return Effect.gen(function* () {
        const previous = event.data.previous ?? (yield* adapter.getAgent())
        yield* adapter.appendMessage(
          SessionMessage.AgentSelected.make({
            id: SessionMessage.ID.fromEvent(event.id),
            type: "agent-switched",
            metadata: event.metadata,
            agent: event.data.agent,
            previous,
            time: { created },
          }),
        )
      })
    case "session.model.selected":
      return Effect.gen(function* () {
        const previous = event.data.previous ?? (yield* adapter.getModel())
        yield* adapter.appendMessage(
          SessionMessage.ModelSelected.make({
            id: SessionMessage.ID.fromEvent(event.id),
            type: "model-switched",
            metadata: event.metadata,
            model: event.data.model,
            previous,
            time: { created },
          }),
        )
      })
    case "session.moved":
      return Effect.gen(function* () {
        yield* adapter.appendMessage(
          SessionMessage.LocationSwitched.make({
            id: SessionMessage.ID.fromEvent(event.id),
            type: "location-switched",
            metadata: event.metadata,
            location: event.data.location,
            projectID: event.data.projectID,
            subpath: event.data.subpath,
            previous: yield* adapter.getLocation(),
            time: { created },
          }),
        )
      })
    case "session.execution.succeeded":
      return idle("succeeded")
    case "session.execution.failed":
      return idle("failed", event.data.error)
    // Shutdown keeps the execution claim and the resumed drain continues the turn.
    case "session.execution.interrupted":
      return event.data.reason === "shutdown" ? clearCurrentRetry : idle("interrupted")
    case "session.instructions.updated": {
      if (event.data.text === undefined) return Effect.void
      const sources = Object.keys(event.data.delta)
      return adapter.appendMessage(
        SessionMessage.System.make({
          id: SessionMessage.ID.fromEvent(event.id),
          type: "system",
          text: event.data.text,
          description: `Instructions updated: ${sources.join(", ")}`,
          // What the notice changed, so the state at any message can be rebuilt for forks and reverts.
          metadata: {
            ...event.metadata,
            notice: "instructions",
            instructionSources: sources,
            instructionDelta: event.data.delta,
          },
          time: { created },
        }),
      )
    }
    case "session.synthetic":
      return adapter.appendMessage(
        SessionMessage.Synthetic.make({
          text: event.data.text,
          description: event.data.description,
          metadata: event.data.metadata,
          id: SessionMessage.ID.fromEvent(event.id),
          type: "synthetic",
          time: { created },
        }),
      )
    case "session.skill.activated":
      return adapter.appendMessage(
        SessionMessage.Skill.make({
          id: SessionMessage.ID.fromEvent(event.id),
          type: "skill",
          skill: event.data.id,
          name: event.data.name,
          text: event.data.text,
          metadata: event.metadata,
          time: { created },
        }),
      )
    case "session.shell.started":
      return adapter.appendMessage(
        SessionMessage.Shell.make({
          id: SessionMessage.ID.fromEvent(event.id),
          type: "shell",
          metadata:
            event.data.shell.metadata.background === true ? { ...event.metadata, background: true } : event.metadata,
          shellID: event.data.shell.id,
          command: event.data.shell.command,
          status: event.data.shell.status,
          time: { created },
        }),
      )
    case "session.shell.ended":
      return Effect.gen(function* () {
        const currentShell = yield* adapter.getShell(event.data.shell.id)
        if (!currentShell) return
        yield* adapter.updateShell(
          produce(currentShell, (draft) => {
            draft.status = event.data.shell.status
            draft.exit = event.data.shell.exit
            draft.output = event.data.output
            draft.time.completed = created
          }),
        )
      })
    case "session.step.started":
      return Effect.gen(function* () {
        const existing = yield* adapter.getAssistant(event.data.assistantMessageID)
        if (existing) {
          yield* adapter.updateAssistant(
            produce(existing, (draft) => {
              draft.agent = event.data.agent
              draft.model = castDraft(event.data.model)
              // A retry can cross the availability boundary while reusing this assistant.
              if (draft.metadata) delete draft.metadata[availabilityPreferredModelKey]
              const preferred = event.data.availabilityPreferredModel
              if (preferred !== undefined) (draft.metadata ??= {})[availabilityPreferredModelKey] = preferred
              draft.credentialID = event.data.credentialID
              draft.retry = undefined
              draft.error = undefined
              draft.finish = undefined
              draft.rawFinish = undefined
              draft.native = undefined
              draft.time.created = DateTime.makeUnsafe(event.data.started)
              draft.time.firstToken = undefined
              draft.time.streamed = undefined
              draft.time.completed = undefined
              if (event.data.snapshot) draft.snapshot = { ...draft.snapshot, start: event.data.snapshot }
            }),
          )
          return
        }
        const currentAssistant = yield* adapter.getCurrentAssistant()
        if (currentAssistant) {
          yield* adapter.updateAssistant(
            produce(currentAssistant, (draft) => {
              draft.retry = undefined
              draft.time.completed = created
            }),
          )
        }
        if (!currentAssistant) {
          // The retried attempt can start a fresh assistant after the previous one already failed.
          yield* clearCurrentRetry
        }
        yield* adapter.appendMessage(
          SessionMessage.Assistant.make({
            id: event.data.assistantMessageID,
            type: "assistant",
            agent: event.data.agent,
            model: event.data.model,
            credentialID: event.data.credentialID,
            metadata: event.data.availabilityPreferredModel
              ? { ...event.metadata, [availabilityPreferredModelKey]: event.data.availabilityPreferredModel }
              : event.metadata,
            time: { created: DateTime.makeUnsafe(event.data.started) },
            content: [],
            snapshot: event.data.snapshot ? { start: event.data.snapshot } : undefined,
          }),
        )
      })
    case "session.step.first-token":
      return updateOwnedAssistant(event.data.assistantMessageID, (draft) => {
        draft.time.firstToken = created
      })
    case "session.step.streamed":
      return updateOwnedAssistant(event.data.assistantMessageID, (draft) => {
        draft.time.streamed = created
      })
    case "session.step.ended":
      return updateOwnedAssistant(event.data.assistantMessageID, (draft) => {
        draft.time.completed = created
        draft.finish = event.data.finish
        draft.rawFinish = event.data.rawFinish
        draft.native = castDraft(event.data.native)
        draft.cost = event.data.cost
        draft.tokens = event.data.tokens
        projectTerminalSnapshot(draft, event)
      })
    case "session.step.failed":
      return Effect.gen(function* () {
        const assistant = yield* adapter.getAssistant(event.data.assistantMessageID)
        // A late failure must not overwrite a step that already published its terminal.
        if (!assistant || assistant.time.completed !== undefined) return
        yield* adapter.updateAssistant(
          produce(assistant, (draft) => {
            draft.time.completed = created
            draft.finish = event.data.finish ?? "error"
            draft.rawFinish = event.data.rawFinish
            draft.native = castDraft(event.data.native)
            draft.error = castDraft(event.data.error)
            draft.retry = undefined
            if (event.data.cost !== undefined && event.data.tokens !== undefined) {
              draft.cost = event.data.cost
              draft.tokens = castDraft(event.data.tokens)
            }
            projectTerminalSnapshot(draft, event)
          }),
        )
      })
    case "session.text.started":
      return adapter.appendAssistantPart(
        event.data.assistantMessageID,
        SessionMessage.AssistantText.make({ type: "text", text: "" }),
      )
    case "session.text.ended":
      return adapter.updateAssistantPart(event.data.assistantMessageID, { type: "text" }, (match) => {
        match.text = event.data.text
        match.native = castDraft(event.data.native)
      })
    case "session.tool.input.started":
      return adapter.appendAssistantPart(
        event.data.assistantMessageID,
        SessionMessage.AssistantTool.make({
          type: "tool",
          id: event.data.id,
          name: event.data.name,
          time: { created },
          state: SessionMessage.ToolStateStreaming.make({ status: "streaming", input: "" }),
        }),
      )
    case "session.tool.input.ended":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "tool", callID: event.data.id },
        (match) => {
          if (match.state.status === "streaming") match.state.input = event.data.text
        },
      )
    case "session.tool.durable":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "tool", callID: event.data.id },
        (match) => {
          if (match.state.status === "running") match.state.data = castDraft(event.data.data)
        },
      )
    case "session.tool.called":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "tool", callID: event.data.id },
        (match) => {
          match.executed = event.data.executed
          match.native = event.data.native
          match.time.ran = created
          match.state = castDraft(
            SessionMessage.ToolStateRunning.make({
              status: "running",
              input: event.data.input,
              metadata: {},
            }),
          )
        },
      )
    // Terminal tool events are self-contained; projection is a direct copy and
    // never reaches into ephemeral progress history.
    case "session.tool.success":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "tool", callID: event.data.id },
        (match) => {
          if (match.state.status !== "running") return
          match.executed = event.data.executed || match.executed === true
          if (event.data.native) match.native = { ...match.native, ...event.data.native }
          match.time.completed = created
          match.state = castDraft(
            SessionMessage.ToolStateCompleted.make({
              status: "completed",
              input: match.state.input,
              content: event.data.content,
              ...(event.data.metadata === undefined ? {} : { metadata: event.data.metadata }),
            }),
          )
        },
      )
    case "session.tool.failed":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "tool", callID: event.data.id },
        (match) => {
          if (match.state.status !== "streaming" && match.state.status !== "running") return
          match.executed = event.data.executed || match.executed === true
          if (event.data.native) match.native = { ...match.native, ...event.data.native }
          match.time.completed = created
          match.state = castDraft(
            SessionMessage.ToolStateError.make({
              status: "error",
              error: event.data.error,
              input: typeof match.state.input === "string" ? {} : match.state.input,
              ...(event.data.content === undefined ? {} : { content: event.data.content }),
              ...(event.data.metadata === undefined ? {} : { metadata: event.data.metadata }),
            }),
          )
        },
      )
    case "session.reasoning.started":
      return adapter.appendAssistantPart(
        event.data.assistantMessageID,
        SessionMessage.AssistantReasoning.make({
          type: "reasoning",
          text: "",
          native: event.data.native,
          time: { created },
        }),
      )
    case "session.reasoning.ended":
      return adapter.updateAssistantPart(
        event.data.assistantMessageID,
        { type: "reasoning", incompleteReasoning: true },
        (match) => {
          match.text = event.data.text
          match.time = { created: match.time?.created ?? created, completed: created }
          if (event.data.native !== undefined) match.native = event.data.native
        },
      )
    case "session.retry.scheduled":
      return updateOwnedAssistant(event.data.assistantMessageID, (draft) => {
        draft.retry = {
          attempt: event.data.attempt,
          at: DateTime.makeUnsafe(event.data.at),
          error: castDraft(event.data.error),
        }
      })
    case "session.compaction.started":
      return adapter.appendMessage(
        SessionMessage.CompactionRunning.make({
          id: event.data.inputID ?? SessionMessage.ID.fromEvent(event.id),
          type: "compaction",
          status: "running",
          metadata: event.metadata,
          reason: event.data.reason,
          summary: "",
          time: { created },
        }),
      )
    case "session.compaction.ended":
      return Effect.gen(function* () {
        const current = yield* adapter.getCompaction()
        const running = current?.status === "running" ? current : undefined
        const completed = SessionMessage.Compaction.make({
          id: running?.id ?? SessionMessage.ID.fromEvent(event.id),
          type: "compaction",
          status: "completed",
          metadata: running
            ? event.metadata
              ? { ...running.metadata, ...event.metadata }
              : running.metadata
            : event.metadata,
          reason: event.data.reason,
          model: event.data.model,
          credentialID: event.data.credentialID,
          native: event.data.native,
          summary: event.data.text,
          cost: event.data.cost,
          tokens: event.data.tokens,
          time: running?.time ?? { created },
        })
        if (running) return yield* adapter.updateCompaction(completed)
        yield* adapter.appendMessage(completed)
      })
    case "session.compaction.failed":
      return Effect.gen(function* () {
        const current = yield* adapter.getCompaction()
        const failed = SessionMessage.CompactionFailed.make({
          id: current?.id ?? event.data.inputID ?? SessionMessage.ID.fromEvent(event.id),
          type: "compaction",
          status: "failed",
          metadata: current?.metadata ?? event.metadata,
          reason: event.data.reason,
          error: event.data.error,
          cost: event.data.cost,
          tokens: event.data.tokens,
          time: current?.time ?? { created },
        })
        if (current?.status === "running") return yield* adapter.updateCompaction(failed)
        yield* adapter.appendMessage(failed)
      })
    case "session.created":
    case "session.viewed":
    case "session.archived":
    case "session.unarchived":
    case "session.usage.recorded":
    case "session.renamed":
    case "session.metadata.updated":
    case "session.permissions":
    case "session.deleted":
    case "session.forked":
    case "session.inbox.delivered":
    case "session.inbox.enqueued":
    case "session.inbox.cancelled":
    case "session.inbox.delivery.changed":
    case "session.execution.started":
    case "session.revert.staged":
    case "session.revert.cleared":
    case "session.revert.committed":
      return Effect.void
    default:
      return absurd(event)
  }
}

export * as SessionMessageUpdater from "./message-updater.js"
